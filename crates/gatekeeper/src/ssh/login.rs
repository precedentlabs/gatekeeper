//! The login of a connection: its key is checked, a refused login is recorded, and refusals that
//! come too often are counted by IP and by username.

use std::{net::IpAddr, sync::Arc, time::Duration};

use anyhow::Context as _;
use gk_proto::{JOIN_HOST, TUNNEL_HOST, username};
use jiff::{SignedDuration, Timestamp};
use russh::keys::PublicKey;
use serde_json::Map;
use tokio::time::Instant;

use super::{Access, Handler, Identity, JoinPeer, Login, MAX_CHANNELS, Server};
use crate::{
    attempts::network,
    audit::{Actor, Event, Kind, REASON, Severity},
    store::keys::{self, KeyOwner},
};

/// Refused logins from one IP or for one username within [`BURST_WINDOW`] that make a burst.
pub(super) const BURST: usize = 10;
pub(super) const BURST_WINDOW: Duration = Duration::from_mins(10);

/// How long an IP that a key was used from stays known.
const KNOWN_IP: SignedDuration = SignedDuration::from_hours(90 * 24);

/// What refused logins are counted by.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) enum Source {
    /// An IP by its [`network`].
    Network(IpAddr),
    Username(Box<str>),
}

/// Why `owner`'s key may not log in as `username`.
fn refusal(owner: Option<&KeyOwner>, username: &str) -> Option<&'static str> {
    match owner {
        None => Some("unknown_key"),
        Some(owner) if owner.username != username => Some("wrong_user"),
        Some(owner) if !owner.enabled => Some("user_disabled"),
        Some(_) => None,
    }
}

impl Server {
    /// Records a refused login. `username` is only what the client claims.
    fn refuse_login(&self, username: &str, reason: &'static str, actor: Actor<'_>) {
        self.state.audit.note(&Event {
            kind: Kind::LoginRefused,
            severity: Severity::Warning,
            actor,
            target: Some(username.into()),
            detail: Map::from_iter([(REASON.to_owned(), reason.into())]),
        });
        // An IP that is over the limit could otherwise add a burst for every name it makes up.
        let is_burst = actor
            .ip
            .is_some_and(|ip| self.is_burst(&Source::Network(network(ip)), Some(ip)));
        // No user can have an invalid name, and it could be long.
        if !is_burst && username::is_valid(username) {
            self.is_burst(&Source::Username(username.into()), None);
        }
    }

    /// Counts a refused login. Whether it is over the limit; the first one that is gets recorded.
    fn is_burst(&self, source: &Source, ip: Option<IpAddr>) -> bool {
        let now = Instant::now();
        if self.refused.allow(source, now) {
            return false;
        }
        if !self.bursts.allow(source, now) {
            return true;
        }
        let (by, target) = match source {
            Source::Network(_) => ("ip", None),
            Source::Username(username) => ("username", Some((**username).into())),
        };
        self.state.audit.note(&Event {
            kind: Kind::LoginBurst,
            severity: Severity::Warning,
            actor: Actor {
                ip,
                ..Actor::default()
            },
            target,
            detail: Map::from_iter([
                ("by".to_owned(), by.into()),
                ("attempts".to_owned(), BURST.into()),
            ]),
        });
        true
    }
}

impl Handler {
    /// The owner of the key if it may log in as `username`; a refusal is recorded.
    pub(super) async fn may_log_in(
        &self,
        username: &str,
        fingerprint: &Arc<str>,
    ) -> anyhow::Result<Option<KeyOwner>> {
        let owner = self.server.state.db.read({
            let fingerprint = Arc::clone(fingerprint);
            move |conn| keys::owner(conn, &fingerprint)
        });
        let owner = owner.await.context("looking up a key")?;
        if let Some(reason) = refusal(owner.as_ref(), username) {
            self.refuse_login(username, reason, fingerprint, owner.as_ref());
            return Ok(None);
        }
        Ok(owner)
    }

    pub(super) fn refuse_login(
        &self,
        username: &str,
        reason: &'static str,
        fingerprint: &str,
        owner: Option<&KeyOwner>,
    ) {
        // Whoever holds another user's key is not known to be that user.
        let owner = owner.filter(|owner| owner.username == username);
        let actor = Actor {
            user_id: owner.map(|owner| owner.user_id),
            username: owner.map(|owner| owner.username.as_str()),
            key_fingerprint: Some(fingerprint),
            ip: Some(self.ip),
            ..Actor::default()
        };
        self.server.refuse_login(username, reason, actor);
    }

    pub(super) fn join_only(&mut self, key: PublicKey) {
        let peer = JoinPeer::new(key, self.ip);
        self.access = Some(Access::new(JOIN_HOST, 1, &self.server.routers.join, peer));
    }

    pub(super) async fn log_in(
        &mut self,
        verified: KeyOwner,
        fingerprint: Arc<str>,
        client: &[u8],
    ) -> anyhow::Result<()> {
        let state = &self.server.state;
        let Some(conn) = state.conns.register(verified.user_id, verified.key_id) else {
            let reason = "too_many_connections";
            self.refuse_login(&verified.username, reason, &fingerprint, Some(&verified));
            // Ends the connection before the client hears of the login, so it tries again later.
            anyhow::bail!("the key has too many connections");
        };

        // From here on a change closes `conn`; one made before shows in this second look.
        let now = Timestamp::now();
        let (owner, is_known_ip) = state
            .db
            .read({
                let (fingerprint, ip) = (Arc::clone(&fingerprint), self.ip);
                move |conn| -> rusqlite::Result<_> {
                    Ok((
                        keys::owner(conn, &fingerprint)?,
                        keys::was_used_from(conn, &fingerprint, ip, now - KNOWN_IP)?,
                    ))
                }
            })
            .await
            .context("looking up a key again")?;
        // A key that was deleted and added again is not the one that `conn` is registered for.
        let owner = owner.filter(|owner| owner.key_id == verified.key_id);
        if let Some(reason) = refusal(owner.as_ref(), &verified.username) {
            self.refuse_login(&verified.username, reason, &fingerprint, owner.as_ref());
            anyhow::bail!("the key was changed during its login");
        }
        let owner = owner.context("the key is gone")?;

        let identity = Identity {
            user_id: owner.user_id,
            username: owner.username.into(),
            key_id: owner.key_id,
            key_fingerprint: fingerprint,
            is_admin_key: owner.is_admin,
            conn_id: conn.conn_id,
            ip: self.ip,
        };
        state.db.write_detached("last use of a key", move |t| {
            keys::set_last_used(t, owner.key_id, now)
        });
        let client = String::from_utf8_lossy(client);
        let version = client.strip_prefix("SSH-2.0-").unwrap_or(&client);
        state.audit.note(&Event {
            kind: Kind::LoginAccepted,
            severity: if is_known_ip {
                Severity::Info
            } else {
                Severity::Warning
            },
            actor: (&identity).into(),
            target: None,
            detail: Map::from_iter([
                ("client_version".to_owned(), version.into()),
                ("is_admin".to_owned(), owner.is_admin.into()),
                ("new_ip".to_owned(), (!is_known_ip).into()),
            ]),
        });
        let router = &self.server.routers.user;
        self.access = Some(Access::new(
            TUNNEL_HOST,
            MAX_CHANNELS,
            router,
            identity.clone(),
        ));
        if let Some(login) = self.login.take() {
            // The task that waits for it also runs this handler.
            let _ = login.send(Login {
                identity,
                conn,
                since: Instant::now(),
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use axum::Router;
    use gk_proto::crypto;
    use tokio::sync::oneshot;
    use tokio_util::sync::CancellationToken;

    use super::*;
    use crate::{
        server,
        ssh::{Channels, Routers, Timing},
        store::testing::{ADMIN, NOW, add_key, add_user, key, write},
    };

    /// A server without a listener.
    fn server(dir: &tempfile::TempDir) -> Arc<Server> {
        let host_key = crypto::generate_key().expect("the key type is compiled in");
        let routers = Routers {
            user: Router::new(),
            join: Router::new(),
        };
        Arc::new(Server::new(
            server::testing::state(dir),
            host_key,
            Timing::default(),
            routers,
            CancellationToken::new(),
        ))
    }

    #[tokio::test]
    async fn a_key_added_again_during_its_login_is_refused() {
        let dir = tempfile::tempdir().expect("temp dir");
        let server = server(&dir);
        let db = &server.state.db;
        let bob = add_user(db, "bob").await;
        let key = key();
        let fingerprint: Arc<str> = crypto::fingerprint(&key).to_string().into();
        let register = || add_key(db, bob, "laptop", (key.clone(), false));
        let owner = async || {
            let fingerprint = Arc::clone(&fingerprint);
            let owner = db.read(move |conn| keys::owner(conn, &fingerprint)).await;
            owner.expect("a valid query").expect("a known key")
        };
        let first = register().await.expect("a new key");
        let deleted = owner().await;
        write(db, move |t| keys::delete(t, NOW, ADMIN, first))
            .await
            .expect("deletes");
        register().await.expect("a new key");

        for (case, verified, expected) in [
            ("deleted key", deleted, false),
            ("current key", owner().await, true),
        ] {
            let (sender, mut login) = oneshot::channel();
            let ip = [192, 0, 2, 1].into();
            let mut handler = Handler::new(Arc::clone(&server), ip, Channels::new(), sender);
            let result = handler
                .log_in(verified, Arc::clone(&fingerprint), b"SSH-2.0-test")
                .await;
            assert_eq!(result.is_ok(), expected, "{case}");
            assert_eq!(login.try_recv().is_ok(), expected, "{case}");
        }
    }

    #[tokio::test]
    async fn a_burst_is_recorded_once_by_ip_or_by_username() {
        let dir = tempfile::tempdir().expect("temp dir");
        let server = server(&dir);
        let refuse = |ip: String, username: &str| {
            let actor = Actor {
                ip: Some(ip.parse().expect("an IP")),
                ..Actor::default()
            };
            server.refuse_login(username, "unknown_key", actor);
        };
        for n in 0..200 {
            refuse("192.0.2.1".to_owned(), &format!("ghost{}", n % 20));
        }
        for last in 2..32 {
            refuse(format!("192.0.2.{last}"), "alice");
        }
        for n in 1..32 {
            refuse(format!("2001:db8::{n}"), &format!("guest{n}"));
        }
        let bursts = write(&server.state.db, |t| {
            let mut bursts = t.prepare(
                "SELECT concat_ws(' ', detail ->> 'by', ip, target, detail ->> 'attempts') \
                 FROM audit_event WHERE kind = 'login.burst' ORDER BY id",
            )?;
            let bursts = bursts.query_map([], |row| row.get(0))?;
            Ok(bursts.collect::<rusqlite::Result<Vec<String>>>()?)
        });
        assert_eq!(
            bursts.await.expect("a valid query"),
            ["ip 192.0.2.1 10", "username alice 10", "ip 2001:db8::10 10"]
        );
    }
}
