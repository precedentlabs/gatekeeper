//! The SSH server and the trust boundary: an [`Identity`] is created in [`login`] and nowhere else.
//!
//! A connection carries HTTP in `direct-tcpip` channels to one made-up host. The server never opens
//! a connection on a client's behalf.

mod accept;
mod identity;
mod login;

use std::{
    future::ready,
    net::IpAddr,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    time::Duration,
};

use axum::{Extension, Router};
use foldhash::HashMap;
use gk_proto::{JOIN_USER, TUNNEL_PORT, crypto};
use http::Extensions;
use hyper_util::{rt::TokioIo, service::TowerToHyperService};
use russh::{
    Channel, ChannelId, ChannelOpenFailure, MethodKind, MethodSet, SshId,
    keys::PrivateKey,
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
pub use self::identity::{Identity, JoinPeer, actor};
use self::login::{BURST, BURST_WINDOW, Source};
use crate::{
    attempts::Attempts,
    audit::{Event, Kind, Severity},
    conns::ConnGuard,
    state::AppState,
    store::keys::KeyOwner,
};

/// Channels at once on a logged-in connection. A join-only connection needs one.
const MAX_CHANNELS: usize = 256;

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
