//! Accepting connections, and the life of each from its first byte to its audit entry.

use std::{
    collections::HashMap,
    net::IpAddr,
    pin::pin,
    sync::{Arc, atomic::Ordering::Relaxed},
    time::Duration,
};

use jiff::Timestamp;
use parking_lot::Mutex;
use russh::{Disconnect, server::start_stream};
use serde_json::Map;
use tokio::{
    net::{TcpListener, TcpStream},
    sync::oneshot,
    time::{Instant, sleep, sleep_until, timeout},
};
use tokio_util::task::TaskTracker;
use tracing::Instrument as _;

use super::{Channels, Handler, Login, Server};
use crate::{
    attempts::network,
    audit::{Actor, Event, Kind, REASON, Severity},
    store::{keys, users::Barred},
};

/// The clients of a class all join at the same moment, from one address.
const MAX_UNAUTHENTICATED: usize = 256;
const MAX_UNAUTHENTICATED_PER_IP: usize = 32;

/// How long a connection that has to end may take to say goodbye.
const DISCONNECT_GRACE: Duration = Duration::from_millis(500);

/// Accepts connections until the server stops. Each runs as one of `tasks`.
pub async fn run(server: Arc<Server>, listener: TcpListener, tasks: TaskTracker) {
    let stop = server.stop.clone();
    while let Some(accepted) = stop.run_until_cancelled(listener.accept()).await {
        let (socket, peer) = match accepted {
            Ok(accepted) => accepted,
            Err(error) => {
                tracing::warn!(%error, "accepting a connection failed");
                sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let ip = peer.ip().to_canonical();
        match Permit::take(&server.preauth, ip) {
            Ok(permit) => {
                let connection = Connection {
                    server: Arc::clone(&server),
                    ip,
                    channels: Channels::new(server.timing.http_idle),
                };
                tasks.spawn(connection.run(socket, permit));
            }
            Err(reason) => server.dropped_before_login(ip, reason),
        }
    }
}

/// Connections without a login, by [`network`]. A join-only connection stays one until it closes.
#[derive(Default)]
#[expect(
    clippy::disallowed_types,
    reason = "clients choose the keys; SipHash resists collision attacks"
)]
pub(super) struct Preauth(Mutex<HashMap<IpAddr, usize>>);

/// A place among the unauthenticated connections; dropping it frees the place.
struct Permit {
    preauth: Arc<Preauth>,
    network: IpAddr,
}

impl Permit {
    /// Fails with the limit that was hit.
    fn take(preauth: &Arc<Preauth>, ip: IpAddr) -> Result<Self, &'static str> {
        let network = network(ip);
        let mut open = preauth.0.lock();
        if open
            .get(&network)
            .is_some_and(|&n| n >= MAX_UNAUTHENTICATED_PER_IP)
        {
            return Err("ip_limit");
        }
        if open.values().sum::<usize>() >= MAX_UNAUTHENTICATED {
            return Err("total_limit");
        }
        *open.entry(network).or_default() += 1;
        drop(open);
        Ok(Self {
            preauth: Arc::clone(preauth),
            network,
        })
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        let mut open = self.preauth.0.lock();
        if let Some(count) = open.get_mut(&self.network) {
            *count -= 1;
            if *count == 0 {
                open.remove(&self.network);
            }
        }
    }
}

impl Server {
    fn dropped_before_login(&self, ip: IpAddr, reason: &'static str) {
        self.tenants.service.state.note(&Event {
            kind: Kind::LoginPreauthDropped,
            severity: Severity::Info,
            actor: Actor {
                ip: Some(ip),
                ..Actor::default()
            },
            target: None,
            detail: Map::from_iter([(REASON.to_owned(), reason.into())]),
        });
    }
}

/// Why a logged-in connection is over.
enum End {
    Client,
    Keepalive,
    /// The tenant was suspended or is over, the user was disabled or is past the end date, or the
    /// key was deleted or changed.
    Revoked,
    Shutdown,
}

impl End {
    fn of(result: &anyhow::Result<()>) -> Self {
        let error = result.as_ref().err().and_then(|error| error.downcast_ref());
        match error {
            Some(russh::Error::KeepaliveTimeout) => Self::Keepalive,
            _ => Self::Client,
        }
    }
}

struct Connection {
    server: Arc<Server>,
    ip: IpAddr,
    channels: Channels,
}

impl Connection {
    async fn run(self, socket: TcpStream, permit: Permit) {
        if let Err(error) = socket.set_nodelay(self.server.config.nodelay) {
            tracing::debug!(%error, "setting TCP_NODELAY failed");
        }
        let login = Box::pin(self.session(socket, permit)).await;
        // The session is dropped, so nothing can open another channel.
        self.channels.close().await;
        if let Some((login, end)) = login {
            let span = login.state.span();
            self.closed(&login, end).instrument(span).await;
        }
    }

    /// Runs the SSH session to its end. Returns the login, if there was one.
    async fn session(&self, socket: TcpStream, permit: Permit) -> Option<(Login, End)> {
        let Server {
            config,
            timing,
            stop,
            ..
        } = &*self.server;
        let mut deadline = pin!(sleep_until(Instant::now() + timing.login_deadline));
        let (logged_in, mut login) = oneshot::channel();
        let handler = Handler::new(
            Arc::clone(&self.server),
            self.ip,
            self.channels.clone(),
            logged_in,
        );
        let started = tokio::select! {
            started = start_stream(Arc::clone(config), socket, handler) => started,
            () = &mut deadline => {
                self.server.dropped_before_login(self.ip, "timeout");
                return None;
            }
            () = stop.cancelled() => return None,
        };
        let (handle, session) = started
            .inspect_err(|error| tracing::debug!(%error, ip = %self.ip, "no SSH handshake"))
            .ok()?;
        let mut session = pin!(session);

        // A join-only connection never gets past this. No `biased`: a client that never pauses uses
        // up the task's budget in `session`, and a deadline polled after that never fires. The
        // session may have sent a login that another branch overtakes.
        let login = tokio::select! {
            result = &mut session => {
                if let Err(error) = &result {
                    tracing::debug!(%error, ip = %self.ip, "a connection failed");
                }
                return Some((login.try_recv().ok()?, End::of(&result)));
            }
            Ok(login) = &mut login => login,
            () = &mut deadline => {
                let Ok(login) = login.try_recv() else {
                    self.server.dropped_before_login(self.ip, "timeout");
                    return None;
                };
                login
            }
            () = stop.cancelled() => return Some((login.try_recv().ok()?, End::Shutdown)),
        };
        drop(permit);

        let end = tokio::select! {
            result = &mut session => return Some((login, End::of(&result))),
            () = login.conn.close.cancelled() => End::Revoked,
            () = stop.cancelled() => End::Shutdown,
        };
        // The goodbye waits behind unsent data, and then for the client to hang up.
        let goodbye = async {
            let queued = handle.disconnect(Disconnect::ByApplication, String::new(), String::new());
            tokio::join!(queued, session)
        };
        let _ = timeout(DISCONNECT_GRACE, goodbye).await;
        Some((login, end))
    }

    async fn closed(&self, login: &Login, end: End) {
        let state = &login.state;
        let reason = match end {
            End::Client => "client",
            End::Keepalive => "keepalive",
            End::Shutdown => "shutdown",
            End::Revoked => {
                let fingerprint = Arc::clone(&login.identity.key_fingerprint);
                let owner = state.db.read(move |conn| keys::owner(conn, &fingerprint));
                let now = Timestamp::now();
                let owner = owner.await.ok().flatten();
                match (
                    state.refusal(now),
                    owner.and_then(|owner| owner.barred(now)),
                ) {
                    (Some(refusal), _) => refusal.reason(),
                    (None, Some(Barred::Disabled)) => "disabled",
                    (None, Some(Barred::AccessEnded)) => "access_ended",
                    (None, None) => "key_removed",
                }
            }
        };
        let duration = u64::try_from(login.since.elapsed().as_millis()).unwrap_or(u64::MAX);
        let (bytes_in, bytes_out) = (&self.channels.bytes_in, &self.channels.bytes_out);
        state.audit.note(&Event {
            kind: Kind::ConnectionClosed,
            severity: Severity::Info,
            actor: (&login.identity).into(),
            target: None,
            detail: Map::from_iter([
                (REASON.to_owned(), reason.into()),
                ("duration_ms".to_owned(), duration.into()),
                ("bytes_in".to_owned(), bytes_in.load(Relaxed).into()),
                ("bytes_out".to_owned(), bytes_out.load(Relaxed).into()),
            ]),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unauthenticated_connections_are_limited_by_ip_and_in_total() {
        let preauth = Arc::default();
        let take = |last| Permit::take(&preauth, IpAddr::from([192, 0, 2, last]));
        let mut permits: Vec<_> = (0..32).map(|_| take(1).expect("below the limit")).collect();
        assert_eq!(take(1).err(), Some("ip_limit"));
        permits.pop();
        permits.push(take(1).expect("a place is free again"));

        permits.extend((32..=255).map(|n| take(n / 32 + 1).expect("below the limit")));
        assert_eq!(take(1).err(), Some("ip_limit"));
        assert_eq!(take(9).err(), Some("total_limit"));
        drop(permits);
        assert!(preauth.0.lock().is_empty());

        // The interface half of an IPv6 address is the client's to choose.
        let take = |ip: &str| Permit::take(&preauth, ip.parse().expect("an IP"));
        let permits: Vec<_> = (0..32)
            .map(|n| take(&format!("2001:db8::{n}:1")).expect("below the limit"))
            .collect();
        assert_eq!(take("2001:db8::ffff:0:0:1").err(), Some("ip_limit"));
        take("2001:db8:0:1::1").expect("another network");
        drop(permits);
        assert!(preauth.0.lock().is_empty());
    }
}
