//! The login of a connection: its key is checked, a refused login is recorded, and refusals that
//! come too often are counted by IP and by username.

use std::{net::IpAddr, sync::Arc, time::Duration};

use anyhow::Context as _;
use gk_proto::{ChannelMode, JOIN_HOST, TUNNEL_HOST, TUNNEL_ZSTD_HOST, login};
use jiff::{SignedDuration, Timestamp};
use russh::keys::PublicKey;
use serde_json::Map;
use tokio::{sync::Semaphore, time::Instant};

use super::{Access, Handler, Identity, JoinPeer, Login, MAX_CHANNELS, Server, Verified};
use crate::{
    attempts::network,
    audit::{Actor, Event, Kind, REASON, Severity},
    conns::{Full, Holder},
    end_date,
    realm::{Realm, Refusal},
    state::AppState,
    store::{
        keys::{self, KeyOwner},
        users::Barred,
    },
};

/// Refused logins from one IP or for one username within [`BURST_WINDOW`] that make a burst.
pub(super) const BURST: usize = 10;
pub(super) const BURST_WINDOW: Duration = Duration::from_mins(10);

/// How long an IP that a key was used from stays known.
const KNOWN_IP: SignedDuration = SignedDuration::from_hours(90 * 24);

/// What refused logins are counted by.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) enum Source {
    /// An IP by its [`network`], in one tenant or, for the service, in all realms together.
    Network(Realm, IpAddr),
    Username(Realm, Box<str>),
}

/// Why `owner`'s key may not log in to the realm of `state` as `username` at `now`.
fn refusal(
    state: &AppState,
    owner: Option<&KeyOwner>,
    username: &str,
    now: Timestamp,
) -> Option<&'static str> {
    let Some(owner) = owner else {
        return Some("unknown_key");
    };
    if owner.username != username {
        return Some("wrong_user");
    }
    match owner.barred(now) {
        Some(Barred::Disabled) => Some("user_disabled"),
        Some(Barred::AccessEnded) => Some("access_ended"),
        // Service admins have no everyday keys: there is nothing that one could be used for.
        None if state.realm == Realm::Service && !owner.is_admin => Some("not_an_admin_key"),
        None => state.refusal(now).map(Refusal::reason),
    }
}

/// Whom a refused login claims to be.
#[derive(Clone, Copy)]
enum Claimed<'a> {
    /// A username of the realm.
    User(&'a str),
    /// The login as sent, when it leads to no realm.
    Login(&'a str),
}

impl Server {
    /// Records a refused login in the log of `state`. Who is `claimed` is only what the client
    /// says.
    fn refuse_login(
        &self,
        state: &AppState,
        claimed: Claimed<'_>,
        reason: &'static str,
        actor: Actor<'_>,
    ) {
        state.note(&Event {
            kind: Kind::LoginRefused,
            severity: Severity::Warning,
            actor,
            target: Some(match claimed {
                Claimed::User(username) => state.realm.username(username),
                Claimed::Login(login) => login.into(),
            }),
            detail: Map::from_iter([(REASON.to_owned(), reason.into())]),
        });
        let service = &self.tenants.service.state;
        // An IP that is over the limit could otherwise add a burst for every name it makes up. Each
        // log counts on its own, so that no tenant learns of attempts elsewhere.
        let is_burst = actor.ip.is_some_and(|ip| {
            let by_ip = |state: &AppState| {
                let source = Source::Network(state.realm, network(ip));
                self.is_burst(state, &source, Some(ip))
            };
            let is_burst = by_ip(service);
            if state.realm == Realm::Service {
                is_burst
            } else {
                by_ip(state)
            }
        });
        if let Claimed::User(username) = claimed
            && !is_burst
        {
            self.is_burst(state, &Source::Username(state.realm, username.into()), None);
        }
    }

    /// Counts a refused login. Whether it is over the limit; the first one that is gets recorded.
    fn is_burst(&self, state: &AppState, source: &Source, ip: Option<IpAddr>) -> bool {
        let now = Instant::now();
        if self.refused.allow(source, now) {
            return false;
        }
        if !self.bursts.allow(source, now) {
            return true;
        }
        let (by, target) = match source {
            Source::Network(..) => ("ip", None),
            Source::Username(realm, username) => ("username", Some(realm.username(username))),
        };
        state.note(&Event {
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
    /// Whom the key belongs to if it may log in as `login`; a refusal is recorded.
    pub(super) async fn may_log_in(
        &self,
        login: &str,
        fingerprint: Arc<str>,
    ) -> anyhow::Result<Option<Verified>> {
        let found = login::parse(login)
            .and_then(|(realm, name)| Some((self.server.tenants.realm(realm)?, name)));
        let Some((realm, username)) = found else {
            self.refuse_without_realm(login, "unknown_tenant", &fingerprint);
            return Ok(None);
        };
        let owner = realm.state.db.read({
            let fingerprint = Arc::clone(&fingerprint);
            move |conn| keys::owner(conn, &fingerprint)
        });
        let owner = owner.await.context("looking up a key")?;
        let now = Timestamp::now();
        if let Some(reason) = refusal(&realm.state, owner.as_ref(), username, now) {
            let of = (&*fingerprint, owner.as_ref());
            self.refuse_login(&realm.state, username, reason, of);
            return Ok(None);
        }
        Ok(owner.map(|owner| Verified {
            realm,
            owner,
            fingerprint,
        }))
    }

    /// For a login that leads to no realm: it is in the service's log.
    pub(super) fn refuse_without_realm(
        &self,
        login: &str,
        reason: &'static str,
        fingerprint: &str,
    ) {
        let actor = Actor {
            key_fingerprint: Some(fingerprint),
            ip: Some(self.ip),
            ..Actor::default()
        };
        let service = &self.server.tenants.service.state;
        self.server
            .refuse_login(service, Claimed::Login(login), reason, actor);
    }

    fn refuse_login(
        &self,
        state: &AppState,
        username: &str,
        reason: &'static str,
        (fingerprint, owner): (&str, Option<&KeyOwner>),
    ) {
        // Whoever holds another user's key is not known to be that user.
        let owner = owner.filter(|owner| owner.username == username);
        let known = owner.map(|_| state.realm.username(username));
        let actor = Actor {
            user_id: owner.and_then(|owner| state.realm.user_id(owner.user_id)),
            username: known.as_deref(),
            key_fingerprint: Some(fingerprint),
            ip: Some(self.ip),
            ..Actor::default()
        };
        self.server
            .refuse_login(state, Claimed::User(username), reason, actor);
    }

    pub(super) fn join_only(&mut self, key: PublicKey) {
        let peer = JoinPeer::new(key, self.ip);
        self.access = Some(Access::new(
            &[(JOIN_HOST, ChannelMode::Plain)],
            1,
            Arc::new(Semaphore::new(0)),
            &self.server.join,
            peer,
        ));
    }

    pub(super) async fn log_in(&mut self, verified: Verified, client: &[u8]) -> anyhow::Result<()> {
        let Verified {
            realm,
            owner: verified,
            fingerprint,
        } = verified;
        let state = &realm.state;
        let holder = Holder {
            user_id: verified.user_id,
            key_id: verified.key_id,
            ends_at: end_date::parse(verified.ends_at)?,
        };
        let max = state.standing.load().max_connections;
        let conn = state.conns.register(holder, max).map_err(|full| {
            let reason = match full {
                Full::Key => "too_many_connections",
                Full::Tenant => "tenant_connections",
            };
            let of = (&*fingerprint, Some(&verified));
            self.refuse_login(state, &verified.username, reason, of);
            // Ends the connection before the client hears of the login, so it tries again later.
            anyhow::anyhow!("too many connections: {full:?}")
        })?;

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
        if let Some(reason) = refusal(state, owner.as_ref(), &verified.username, now) {
            let of = (&*fingerprint, owner.as_ref());
            self.refuse_login(state, &verified.username, reason, of);
            anyhow::bail!("the key or its tenant was changed during the login");
        }
        let owner = owner.context("the key is gone")?;
        // `conn` is closed at the date that it was registered with, unless a change after this
        // second look sets another one.
        anyhow::ensure!(
            owner.ends_at == verified.ends_at,
            "the end date was changed during the login"
        );

        let identity = Identity {
            realm: state.realm,
            user_id: owner.user_id,
            username: state.realm.username(&owner.username).into(),
            key_id: owner.key_id,
            key_fingerprint: fingerprint,
            is_admin_key: owner.is_admin,
            conn_id: conn.conn_id,
            ip: self.ip,
            ip_str: self.ip.to_string().into(),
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
        self.access = Some(Access::new(
            &[
                (TUNNEL_HOST, ChannelMode::Plain),
                (TUNNEL_ZSTD_HOST, ChannelMode::Zstd),
            ],
            MAX_CHANNELS,
            Arc::clone(&conn.zstd_channels),
            &realm.router,
            identity.clone(),
        ));
        self.state = Arc::clone(state);
        if let Some(login) = self.login.take() {
            // The task that waits for it also runs this handler.
            let _ = login.send(Login {
                state: Arc::clone(state),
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
        realm::Standing,
        server,
        ssh::{Channels, Timing},
        store::testing::{ADMIN, NOW, add_key, add_user, key, set_access, write},
    };

    /// A server without a listener.
    fn server(dir: &tempfile::TempDir) -> Arc<Server> {
        let host_key = crypto::generate_key().expect("the key type is compiled in");
        Arc::new(Server::new(
            server::testing::tenants(dir),
            Router::new(),
            host_key,
            Timing::default(),
            CancellationToken::new(),
        ))
    }

    #[tokio::test]
    async fn a_change_during_a_login_refuses_it() {
        let dir = tempfile::tempdir().expect("temp dir");
        let server = server(&dir);
        let acme = server.tenants.get("acme").expect("a tenant");
        let db = &acme.state.db;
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

        let undated = owner().await;
        let later = Timestamp::now() + SignedDuration::from_hours(1);
        set_access(db, bob, (true, Some(later.as_millisecond())))
            .await
            .expect("allowed");

        for (case, verified, suspended, expected) in [
            ("deleted key", deleted, false, false),
            ("end date set meanwhile", undated, false, false),
            ("current key", owner().await, false, true),
            ("suspended tenant", owner().await, true, false),
        ] {
            acme.state.standing.store(Arc::new(Standing {
                suspended,
                ..Standing::service()
            }));
            let (sender, mut login) = oneshot::channel();
            let ip = [192, 0, 2, 1].into();
            let mut handler = Handler::new(
                Arc::clone(&server),
                ip,
                Channels::new(Timing::default().http_idle),
                sender,
            );
            let verified = Verified {
                realm: Arc::clone(&acme),
                owner: verified,
                fingerprint: Arc::clone(&fingerprint),
            };
            let result = handler.log_in(verified, b"SSH-2.0-test").await;
            assert_eq!(result.is_ok(), expected, "{case}");
            assert_eq!(login.try_recv().is_ok(), expected, "{case}");
        }
    }

    #[tokio::test]
    async fn a_login_is_refused_from_the_end_date_of_the_user_on() {
        let dir = tempfile::tempdir().expect("temp dir");
        let server = server(&dir);
        let acme = server.tenants.get("acme").expect("a tenant");
        let owner = KeyOwner {
            key_id: 1,
            is_admin: false,
            user_id: 1,
            username: "bob".to_owned(),
            enabled: true,
            ends_at: Some(NOW.as_millisecond()),
        };
        for (case, after, expected) in [
            ("before", -1, None),
            ("at", 0, Some("access_ended")),
            ("after", 1, Some("access_ended")),
        ] {
            let now = NOW + SignedDuration::from_millis(after);
            let refused = refusal(&acme.state, Some(&owner), "bob", now);
            assert_eq!(refused, expected, "{case} the date");
        }
    }

    /// `<by> <IP> <target> <attempts>` of the bursts in the log.
    async fn bursts(state: &AppState) -> Vec<String> {
        let bursts = write(&state.db, |t| {
            let mut bursts = t.prepare(
                "SELECT concat_ws(' ', detail ->> 'by', ip, target, detail ->> 'attempts') \
                 FROM audit_event WHERE kind = 'login.burst' ORDER BY id",
            )?;
            let bursts = bursts.query_map([], |row| row.get(0))?;
            Ok(bursts.collect::<rusqlite::Result<_>>()?)
        });
        bursts.await.expect("a valid query")
    }

    #[tokio::test]
    async fn a_burst_is_recorded_once_by_ip_or_by_username_and_each_log_counts_its_own() {
        let dir = tempfile::tempdir().expect("temp dir");
        let server = server(&dir);
        let service = &server.tenants.service.state;
        let acme = &server.tenants.get("acme").expect("a tenant").state;
        let refuse = |state: &AppState, ip: String, claimed: Claimed<'_>| {
            let actor = Actor {
                ip: Some(ip.parse().expect("an IP")),
                ..Actor::default()
            };
            server.refuse_login(state, claimed, "unknown_key", actor);
        };
        for n in 0..200 {
            let name = format!("ghost{}", n % 20);
            refuse(acme, "192.0.2.1".to_owned(), Claimed::User(&name));
        }
        for last in 2..32 {
            refuse(acme, format!("192.0.2.{last}"), Claimed::User("alice"));
        }
        for n in 1..32 {
            let name = format!("guest{n}");
            refuse(acme, format!("2001:db8::{n}"), Claimed::User(&name));
        }
        // Half of them at the tenant, which makes no burst there.
        for _ in 0..5 {
            let ip = "192.0.2.99".to_owned();
            refuse(acme, ip.clone(), Claimed::User("carol"));
            refuse(service, ip, Claimed::Login("ghost/alice"));
        }
        // A login without a realm names no user.
        for last in 100..120 {
            let ip = format!("192.0.2.{last}");
            refuse(service, ip.clone(), Claimed::Login("ghost/alice"));
            refuse(service, ip, Claimed::User("anna"));
        }
        assert_eq!(
            bursts(acme).await,
            ["ip 192.0.2.1 10", "username alice 10", "ip 2001:db8::10 10"]
        );
        assert_eq!(
            bursts(service).await,
            [
                "ip 192.0.2.1 10",
                "ip 2001:db8::10 10",
                "ip 192.0.2.99 10",
                "username service/anna 10"
            ]
        );
    }
}
