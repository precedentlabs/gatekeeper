//! The SSH server and the trust boundary: an [`Identity`] is created here and nowhere else.
//!
//! A connection carries HTTP in `direct-tcpip` channels to one made-up host. The server never opens
//! a connection on a client's behalf.

mod accept;

use std::{
    future::ready,
    net::IpAddr,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    time::Duration,
};

use anyhow::Context as _;
use axum::{Extension, Router};
use foldhash::HashMap;
use gk_proto::{JOIN_HOST, JOIN_USER, TUNNEL_HOST, TUNNEL_PORT, crypto, username};
use http::Extensions;
use hyper_util::{rt::TokioIo, service::TowerToHyperService};
use jiff::{SignedDuration, Timestamp};
use russh::{
    Channel, ChannelId, ChannelOpenFailure, MethodKind, MethodSet, SshId,
    keys::{PrivateKey, PublicKey},
    server::{Auth, ChannelOpenHandle, Msg, PublicKeyOffer, Session, VerifiedPublicKey},
};
use serde_json::{Map, Value, json};
use tokio::{sync::oneshot, task::AbortHandle, time::Instant};
use tokio_util::{
    io::{InspectReader, InspectWriter},
    sync::CancellationToken,
    task::TaskTracker,
};

use self::accept::Preauth;
pub use self::accept::run;
use crate::{
    attempts::{Attempts, network},
    audit::{Actor, Event, Kind, REASON, Severity},
    conns::ConnGuard,
    state::AppState,
    store::keys::{self, KeyOwner},
};

/// Refused logins from one IP or for one username within [`BURST_WINDOW`] that make a burst.
const BURST: usize = 10;
const BURST_WINDOW: Duration = Duration::from_mins(10);

/// Channels at once on a logged-in connection. A join-only connection needs one.
const MAX_CHANNELS: usize = 256;

/// How long an IP that a key was used from stays known.
const KNOWN_IP: SignedDuration = SignedDuration::from_hours(90 * 24);

/// Who sent a request: the key that authenticated its connection.
#[derive(Clone)]
pub struct Identity {
    pub user_id: i64,
    pub username: Arc<str>,
    pub key_id: i64,
    pub key_fingerprint: Arc<str>,
    pub is_admin_key: bool,
    pub conn_id: u64,
    pub ip: IpAddr,
}

/// The unregistered key behind a join-only connection. Never an [`Identity`].
#[derive(Clone)]
pub struct JoinPeer {
    pub key: Arc<PublicKey>,
    pub key_fingerprint: Arc<str>,
    pub ip: IpAddr,
}

impl JoinPeer {
    pub fn new(key: PublicKey, ip: IpAddr) -> Self {
        Self {
            key_fingerprint: crypto::fingerprint(&key).to_string().into(),
            key: Arc::new(key),
            ip,
        }
    }
}

impl<'a> From<&'a Identity> for Actor<'a> {
    fn from(identity: &'a Identity) -> Self {
        Self {
            user_id: Some(identity.user_id),
            username: Some(&identity.username),
            key_fingerprint: Some(&identity.key_fingerprint),
            conn_id: Some(identity.conn_id),
            ip: Some(identity.ip),
        }
    }
}

impl<'a> From<&'a JoinPeer> for Actor<'a> {
    fn from(peer: &'a JoinPeer) -> Self {
        Self {
            key_fingerprint: Some(&peer.key_fingerprint),
            ip: Some(peer.ip),
            ..Self::default()
        }
    }
}

/// Who sent the request with these extensions.
pub fn actor(extensions: &Extensions) -> Actor<'_> {
    if let Some(identity) = extensions.get::<Identity>() {
        return identity.into();
    }
    extensions
        .get::<JoinPeer>()
        .map(Actor::from)
        .unwrap_or_default()
}

/// Time limits. Not configurable; tests replace them.
#[derive(Clone, Copy)]
pub struct Timing {
    /// From accepting a connection to its login; the whole life of a join-only connection.
    pub login_deadline: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            login_deadline: Duration::from_secs(20),
        }
    }
}

/// What the channels of a connection serve.
pub struct Routers {
    /// After a login; its requests carry an [`Identity`].
    pub user: Router,
    /// On a join-only connection; its requests carry a [`JoinPeer`].
    pub join: Router,
}

/// What all SSH connections share.
pub struct Server {
    state: Arc<AppState>,
    config: Arc<russh::server::Config>,
    timing: Timing,
    routers: Routers,
    preauth: Arc<Preauth>,
    /// Refused logins that do not make a burst yet.
    refused: Attempts<Source>,
    /// Bursts already in the audit log.
    bursts: Attempts<Source>,
    /// Ends every connection.
    stop: CancellationToken,
}

/// What refused logins are counted by.
#[derive(Clone, PartialEq, Eq, Hash)]
enum Source {
    /// An IP by its [`network`].
    Network(IpAddr),
    Username(Box<str>),
}

impl Server {
    pub fn new(
        state: Arc<AppState>,
        host_key: PrivateKey,
        timing: Timing,
        routers: Routers,
        stop: CancellationToken,
    ) -> Self {
        Self {
            config: Arc::new(config(host_key)),
            timing,
            routers,
            state,
            preauth: Arc::default(),
            refused: Attempts::new(BURST - 1, BURST_WINDOW),
            bursts: Attempts::new(1, BURST_WINDOW),
            stop,
        }
    }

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

fn config(host_key: PrivateKey) -> russh::server::Config {
    let mut config = russh::server::Config::default();
    config.server_id = SshId::Standard("SSH-2.0-GateKeeper".into());
    config.methods = MethodSet::from(&[MethodKind::PublicKey][..]);
    config.keys = vec![host_key];
    config.preferred = crypto::preferred();
    config.max_auth_attempts = 3;
    config.max_channels = MAX_CHANNELS;
    config.inactivity_timeout = None;
    config.keepalive_interval = Some(Duration::from_secs(30));
    config.keepalive_max = 3;
    config.nodelay = true;
    config
}

/// A finished login, handed from the [`Handler`] to the connection's task.
struct Login {
    identity: Identity,
    conn: ConnGuard,
    since: Instant,
}

/// The channels of one connection.
#[derive(Clone)]
struct Channels {
    tasks: TaskTracker,
    /// Cancelled when the connection is over; drops the requests that still run.
    ended: CancellationToken,
    bytes_in: Arc<AtomicU64>,
    bytes_out: Arc<AtomicU64>,
}

impl Channels {
    fn new() -> Self {
        Self {
            tasks: TaskTracker::new(),
            ended: CancellationToken::new(),
            bytes_in: Arc::default(),
            bytes_out: Arc::default(),
        }
    }

    /// Serves HTTP on a channel. The task ends with the channel or with the connection, whose task
    /// waits for it.
    fn serve(&self, channel: Channel<Msg>, router: Router) -> AbortHandle {
        let (bytes_in, bytes_out) = (Arc::clone(&self.bytes_in), Arc::clone(&self.bytes_out));
        let count = |total: Arc<AtomicU64>| {
            move |bytes: &[u8]| {
                total.fetch_add(bytes.len() as u64, Relaxed);
            }
        };
        let stream = InspectReader::new(channel.into_stream(), count(bytes_in));
        let stream = InspectWriter::new(stream, count(bytes_out));
        let served = async move {
            let served = hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(stream), TowerToHyperService::new(router))
                .await;
            if let Err(error) = served {
                tracing::debug!(%error, "a channel failed");
            }
        };
        self.tasks
            .spawn(self.ended.clone().run_until_cancelled_owned(served))
            .abort_handle()
    }

    /// Ends every request and waits until all are gone.
    async fn close(&self) {
        self.ended.cancel();
        self.tasks.close();
        self.tasks.wait().await;
    }
}

/// What a connection may reach after its login.
struct Access {
    host: &'static str,
    max_channels: usize,
    /// Adds the [`Identity`] or [`JoinPeer`] to every request.
    router: Router,
    /// The same one, for [`actor`].
    peer: Extensions,
}

impl Access {
    fn new<P: Clone + Send + Sync + 'static>(
        host: &'static str,
        max_channels: usize,
        router: &Router,
        peer: P,
    ) -> Self {
        let mut extensions = Extensions::new();
        extensions.insert(peer.clone());
        Self {
            host,
            max_channels,
            router: router.clone().layer(Extension(peer)),
            peer: extensions,
        }
    }
}

/// Decides for one connection.
struct Handler {
    server: Arc<Server>,
    ip: IpAddr,
    /// Whom a login was accepted for, and the fingerprint of the key. `None` for `join`.
    verified: Option<(KeyOwner, Arc<str>)>,
    access: Option<Access>,
    channels: Channels,
    /// The tasks of the channels. russh counts open channels only, but a task can outlive its
    /// channel and holds what the client sent.
    running: HashMap<ChannelId, AbortHandle>,
    /// Tells the connection's task about the login; never used by a join-only connection.
    login: Option<oneshot::Sender<Login>>,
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

impl Handler {
    fn new(
        server: Arc<Server>,
        ip: IpAddr,
        channels: Channels,
        login: oneshot::Sender<Login>,
    ) -> Self {
        Self {
            server,
            ip,
            verified: None,
            access: None,
            channels,
            running: HashMap::default(),
            login: Some(login),
        }
    }

    /// The owner of the key if it may log in as `username`; a refusal is recorded.
    async fn may_log_in(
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

    fn refuse_login(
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

    fn join_only(&mut self, key: PublicKey) {
        let peer = JoinPeer::new(key, self.ip);
        self.access = Some(Access::new(JOIN_HOST, 1, &self.server.routers.join, peer));
    }

    async fn log_in(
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

    /// Records a request for something that is not served.
    fn refuse_tunnel(&self, channel: &'static str, destination: Option<(&str, u32)>) {
        let mut detail = Map::from_iter([("channel".to_owned(), Value::from(channel))]);
        if let Some((host, port)) = destination {
            detail.insert("host".to_owned(), host.into());
            detail.insert("port".to_owned(), json!(port));
        }
        let peer = self.access.as_ref().map(|access| actor(&access.peer));
        self.server.state.audit.note(&Event {
            kind: Kind::TunnelRefused,
            severity: Severity::Warning,
            actor: peer.unwrap_or_default(),
            target: None,
            detail,
        });
    }
}

/// Everything not overridden is refused by russh: other login methods and certificates. A dropped
/// [`ChannelOpenHandle`] refuses the channel as administratively prohibited.
impl russh::server::Handler for Handler {
    type Error = anyhow::Error;

    async fn auth_publickey_offered(
        &mut self,
        user: &str,
        offer: PublicKeyOffer<'_>,
    ) -> anyhow::Result<Auth> {
        let fingerprint: Arc<str> = crypto::fingerprint(offer.public_key).to_string().into();
        let is_accepted = if user == JOIN_USER {
            let is_strong = offer.public_key.algorithm() == crypto::KEY_ALGORITHM;
            if !is_strong {
                self.refuse_login(user, "unknown_key", &fingerprint, None);
            }
            is_strong
        } else {
            self.may_log_in(user, &fingerprint).await?.is_some()
        };
        Ok(if is_accepted {
            Auth::Accept
        } else {
            Auth::reject()
        })
    }

    async fn auth_publickey(
        &mut self,
        user: &str,
        key: VerifiedPublicKey<'_>,
    ) -> anyhow::Result<Auth> {
        // russh asks `auth_publickey_offered` first, also for a signature without a prior offer.
        if user == JOIN_USER {
            self.join_only(key.public_key.clone());
            return Ok(Auth::Accept);
        }
        let fingerprint: Arc<str> = crypto::fingerprint(key.public_key).to_string().into();
        let Some(owner) = self.may_log_in(user, &fingerprint).await? else {
            return Ok(Auth::reject());
        };
        self.verified = Some((owner, fingerprint));
        Ok(Auth::Accept)
    }

    async fn auth_succeeded(&mut self, session: &mut Session) -> anyhow::Result<()> {
        match self.verified.take() {
            Some((owner, fingerprint)) => {
                self.log_in(owner, fingerprint, session.remote_sshid())
                    .await
            }
            None => Ok(()), // join-only
        }
    }

    async fn channel_open_direct_tcpip(
        &mut self,
        channel: Channel<Msg>,
        host: &str,
        port: u32,
        _originator: &str,
        _originator_port: u32,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> anyhow::Result<()> {
        let failure = match &self.access {
            Some(access) if host == access.host && port == TUNNEL_PORT => {
                self.running.retain(|_, task| !task.is_finished());
                if self.running.len() < access.max_channels {
                    let id = channel.id();
                    reply.accept().await;
                    let task = self.channels.serve(channel, access.router.clone());
                    self.running.insert(id, task);
                    return Ok(());
                }
                ChannelOpenFailure::ResourceShortage
            }
            _ => {
                self.refuse_tunnel("direct-tcpip", Some((host, port)));
                ChannelOpenFailure::AdministrativelyProhibited
            }
        };
        reply.reject(failure).await;
        Ok(())
    }

    /// The client reads no more answers. A task that waits to write one would never notice.
    fn channel_close(
        &mut self,
        channel: ChannelId,
        _session: &mut Session,
    ) -> impl Future<Output = anyhow::Result<()>> {
        if let Some(task) = self.running.get(&channel) {
            task.abort();
        }
        ready(Ok(()))
    }

    fn channel_open_session(
        &mut self,
        _channel: Channel<Msg>,
        _reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> impl Future<Output = anyhow::Result<()>> {
        self.refuse_tunnel("session", None);
        ready(Ok(()))
    }

    fn channel_open_x11(
        &mut self,
        _channel: Channel<Msg>,
        _originator: &str,
        _originator_port: u32,
        _reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> impl Future<Output = anyhow::Result<()>> {
        self.refuse_tunnel("x11", None);
        ready(Ok(()))
    }

    fn channel_open_forwarded_tcpip(
        &mut self,
        _channel: Channel<Msg>,
        host: &str,
        port: u32,
        _originator: &str,
        _originator_port: u32,
        _reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> impl Future<Output = anyhow::Result<()>> {
        self.refuse_tunnel("forwarded-tcpip", Some((host, port)));
        ready(Ok(()))
    }

    fn channel_open_direct_streamlocal(
        &mut self,
        _channel: Channel<Msg>,
        _path: &str,
        _reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> impl Future<Output = anyhow::Result<()>> {
        self.refuse_tunnel("direct-streamlocal", None);
        ready(Ok(()))
    }

    fn tcpip_forward(
        &mut self,
        host: &str,
        port: &mut u32,
        _session: &mut Session,
    ) -> impl Future<Output = anyhow::Result<bool>> {
        self.refuse_tunnel("tcpip-forward", Some((host, *port)));
        ready(Ok(false))
    }

    fn streamlocal_forward(
        &mut self,
        _path: &str,
        _session: &mut Session,
    ) -> impl Future<Output = anyhow::Result<bool>> {
        self.refuse_tunnel("streamlocal-forward", None);
        ready(Ok(false))
    }
}

#[cfg(test)]
mod tests {
    use russh::{
        client::{self, AuthResult},
        keys::{PrivateKeyWithHashAlg, PublicKeyOrCertificate},
    };
    use tokio::time::{sleep, timeout};

    use super::*;
    use crate::{
        conns,
        server::{self, Running},
        store::testing::{ADMIN, NOW, add_key, add_user, audit, write},
    };

    struct Client;

    impl client::Handler for Client {
        type Error = russh::Error;

        fn check_server_key(
            &mut self,
            _key: &PublicKeyOrCertificate,
        ) -> impl Future<Output = Result<bool, russh::Error>> {
            ready(Ok(true))
        }
    }

    /// Logs in as a client that never has room for an answer.
    async fn log_in(
        running: &Running,
        username: &str,
        key: &Arc<PrivateKey>,
    ) -> (client::Handle<Client>, AuthResult) {
        let mut config = client::Config::default();
        config.preferred = crypto::preferred();
        config.window_size = 0;
        let mut handle = Box::pin(client::connect(Arc::new(config), running.address(), Client))
            .await
            .expect("connects");
        let key = PrivateKeyWithHashAlg::new(Arc::clone(key), None);
        let result = handle.authenticate_publickey(username, key).await;
        (handle, result.expect("an answer"))
    }

    fn new_key() -> Arc<PrivateKey> {
        Arc::new(crypto::generate_key().expect("the key type is compiled in"))
    }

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

    async fn check_channel_limit(client: &client::Handle<Client>, host: &str, limit: usize) {
        let open = || client.channel_open_direct_tcpip(host, 80, "127.0.0.1", 1);
        let mut channels = Vec::with_capacity(limit);
        for _ in 0..limit {
            channels.push(open().await.expect("below the limit"));
        }
        let refused = open().await.err();
        assert!(
            matches!(
                refused,
                Some(russh::Error::ChannelOpenFailure(
                    ChannelOpenFailure::ResourceShortage
                ))
            ),
            "{host}: {refused:?}"
        );

        // Every task now waits for room to answer, with more input behind the request.
        for channel in channels {
            let mut request = b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n".to_vec();
            request.resize(256 * 1024, 0);
            channel.data_bytes(request).await.expect("sends");
            channel.close().await.expect("closes");
        }
        let open_again = async {
            while open().await.is_err() {
                sleep(Duration::from_millis(10)).await;
            }
        };
        timeout(Duration::from_secs(10), open_again)
            .await
            .unwrap_or_else(|_| panic!("{host}: closed channels still count"));
    }

    #[tokio::test]
    async fn channels_are_limited_until_their_tasks_have_ended() {
        let dir = tempfile::tempdir().expect("temp dir");
        let running = server::start(server::testing::config(&dir)).await;
        let running = running.expect("starts");
        let db = &running.state().db;
        let bob = add_user(db, "bob").await;
        let key = new_key();
        add_key(db, bob, "laptop", (key.public_key().clone(), false))
            .await
            .expect("a new key");

        for (username, host, limit) in [("join", "join", 1), ("bob", "gatekeeper", 256)] {
            let (client, result) = log_in(&running, username, &key).await;
            assert!(result.success(), "{username}");
            check_channel_limit(&client, host, limit).await;
        }
        running.shutdown().await.expect("stops");
    }

    #[tokio::test]
    async fn one_connection_too_many_looks_like_a_lost_one() {
        let dir = tempfile::tempdir().expect("temp dir");
        let running = server::start(server::testing::config(&dir)).await;
        let running = running.expect("starts");
        let state = running.state();
        let bob = add_user(&state.db, "bob").await;
        let key = new_key();
        let id = add_key(&state.db, bob, "laptop", (key.public_key().clone(), false))
            .await
            .expect("a new key");
        let others: Vec<_> = (0..conns::MAX_PER_KEY)
            .map(|_| state.conns.register(bob, id).expect("below the limit"))
            .collect();

        let (_client, result) = log_in(&running, "bob", &key).await;
        let AuthResult::Failure {
            remaining_methods, ..
        } = result
        else {
            panic!("over the limit")
        };
        assert!(
            remaining_methods.is_empty(),
            "gk-client gives up after a rejected key: {remaining_methods:?}"
        );
        let entries = audit(&state.db).await;
        assert_eq!(
            entries.last().map(String::as_str),
            Some(r#"warning login.refused bob bob {"reason":"too_many_connections"}"#)
        );

        drop(others);
        let (_client, result) = log_in(&running, "bob", &key).await;
        assert!(result.success(), "places are free again");
        running.shutdown().await.expect("stops");
    }

    #[tokio::test]
    async fn a_key_added_again_during_its_login_is_refused() {
        let dir = tempfile::tempdir().expect("temp dir");
        let server = server(&dir);
        let db = &server.state.db;
        let bob = add_user(db, "bob").await;
        let key = new_key();
        let fingerprint: Arc<str> = crypto::fingerprint(key.public_key()).to_string().into();
        let register = || add_key(db, bob, "laptop", (key.public_key().clone(), false));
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
