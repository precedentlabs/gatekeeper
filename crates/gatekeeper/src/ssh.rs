//! The SSH server and the trust boundary: an [`Identity`] is created in [`login`] and nowhere else.
//!
//! A connection carries HTTP in `direct-tcpip` channels to the tunnel hosts it is allowed to
//! reach. The server never opens a connection on a client's behalf.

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

use anyhow::anyhow;
use axum::{Extension, Router};
use foldhash::HashMap;
use gk_proto::{ChannelMode, JOIN_USER, TUNNEL_PORT, compress::ZstdStream, crypto};
use http::Extensions;
use hyper_util::{rt::TokioIo, service::TowerToHyperService};
use russh::{
    Channel, ChannelId, ChannelOpenFailure, MethodKind, MethodSet, SshId,
    keys::PrivateKey,
    server::{Auth, ChannelOpenHandle, Msg, PublicKeyOffer, Session, VerifiedPublicKey},
};
use serde_json::{Map, Value, json};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::oneshot,
    task::AbortHandle,
    time::Instant,
};
use tokio_util::{
    io::{InspectReader, InspectWriter},
    sync::CancellationToken,
    task::TaskTracker,
};
use tracing::{Instrument as _, Span};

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
    tenants::{Served, Tenants},
};

/// Channels at once on a logged-in connection. A join-only connection needs one.
const MAX_CHANNELS: usize = 256;

/// How much a join-only connection may send on its channels in all: anyone can open one, and what
/// the server has not read stays in memory. A join takes a few KiB.
const MAX_JOIN_DATA: usize = 64 << 10;

/// Maximum HTTP/1.1 read buffer and write-buffer flush threshold per channel (2x the 16 KiB zstd
/// output buffer in `gk-proto`).
const MAX_HTTP1_BUF_SIZE: usize = 32 << 10;

/// Maximum HTTP/1.1 request line and headers size (fits 8 KiB tokens plus headers; also applies
/// hyper's `< 16 KiB` cap to chunked trailers).
const MAX_HEADER_SIZE: usize = 16 << 10;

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

/// What all SSH connections share.
pub struct Server {
    /// The service's log holds what happens before a connection has a realm.
    tenants: Arc<Tenants>,
    /// What a join-only connection reaches; its requests carry a [`JoinPeer`].
    join: Router,
    config: Arc<russh::server::Config>,
    timing: Timing,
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
        tenants: Arc<Tenants>,
        join: Router,
        host_key: PrivateKey,
        timing: Timing,
        stop: CancellationToken,
    ) -> Self {
        Self {
            config: Arc::new(config(host_key)),
            timing,
            tenants,
            join,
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
    state: Arc<AppState>,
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
    /// waits for it. It runs in `span`.
    fn serve(
        &self,
        channel: Channel<Msg>,
        mode: ChannelMode,
        router: Router,
        span: Span,
    ) -> AbortHandle {
        let (bytes_in, bytes_out) = (Arc::clone(&self.bytes_in), Arc::clone(&self.bytes_out));
        let count = |total: Arc<AtomicU64>| {
            move |bytes: &[u8]| {
                total.fetch_add(bytes.len() as u64, Relaxed);
            }
        };
        let stream = InspectReader::new(channel.into_stream(), count(bytes_in));
        let stream = InspectWriter::new(stream, count(bytes_out));
        let served = async move {
            match mode {
                ChannelMode::Plain => serve_http(stream, router).await,
                ChannelMode::Zstd => match ZstdStream::new(stream) {
                    Ok(stream) => serve_http(stream, router).await,
                    Err(error) => tracing::debug!(%error, "a zstd channel failed to initialise"),
                },
            }
        };
        let ended = self.ended.clone();
        self.tasks
            .spawn(ended.run_until_cancelled_owned(served.instrument(span)))
            .abort_handle()
    }

    /// Ends every request and waits until all are gone.
    async fn close(&self) {
        self.ended.cancel();
        self.tasks.close();
        self.tasks.wait().await;
    }
}

async fn serve_http<S: AsyncRead + AsyncWrite + Unpin>(stream: S, router: Router) {
    // Leave `max_headers` unset so hyper keeps stack `smallvec_inline!` storage.
    let served = hyper::server::conn::http1::Builder::new()
        .max_buf_size(MAX_HTTP1_BUF_SIZE)
        .max_header_size(MAX_HEADER_SIZE)
        .serve_connection(TokioIo::new(stream), TowerToHyperService::new(router))
        .await;
    if let Err(error) = served {
        tracing::debug!(%error, "a channel failed");
    }
}

/// What a connection may reach after its login.
struct Access {
    modes: &'static [(&'static str, ChannelMode)],
    max_channels: usize,
    /// Adds the [`Identity`] or [`JoinPeer`] to every request.
    router: Router,
    /// The same one, for [`actor`].
    peer: Extensions,
}

impl Access {
    fn new<P: Clone + Send + Sync + 'static>(
        modes: &'static [(&'static str, ChannelMode)],
        max_channels: usize,
        router: &Router,
        peer: P,
    ) -> Self {
        let mut extensions = Extensions::new();
        extensions.insert(peer.clone());
        Self {
            modes,
            max_channels,
            router: router.clone().layer(Extension(peer)),
            peer: extensions,
        }
    }

    fn mode(&self, host: &str) -> Option<ChannelMode> {
        self.modes
            .iter()
            .find_map(|&(target, mode)| (target == host).then_some(mode))
    }
}

/// A key that may log in.
struct Verified {
    realm: Arc<Served>,
    owner: KeyOwner,
    fingerprint: Arc<str>,
}

/// Decides for one connection.
struct Handler {
    server: Arc<Server>,
    ip: IpAddr,
    /// Whom a login was accepted for. `None` for `join`.
    verified: Option<Verified>,
    /// Whose log the connection is in: the service's until it is logged in.
    state: Arc<AppState>,
    access: Option<Access>,
    channels: Channels,
    /// The tasks of the channels. russh counts open channels only, but a task can outlive its
    /// channel and holds what the client sent.
    running: HashMap<ChannelId, AbortHandle>,
    /// Tells the connection's task about the login; never used by a join-only connection.
    login: Option<oneshot::Sender<Login>>,
    /// What a join-only connection has sent on its channels.
    join_data: usize,
}

impl Handler {
    fn new(
        server: Arc<Server>,
        ip: IpAddr,
        channels: Channels,
        login: oneshot::Sender<Login>,
    ) -> Self {
        Self {
            state: Arc::clone(&server.tenants.service.state),
            server,
            ip,
            verified: None,
            access: None,
            channels,
            running: HashMap::default(),
            login: Some(login),
            join_data: 0,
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
        self.state.note(&Event {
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
                self.refuse_without_realm(user, "unknown_key", &fingerprint);
            }
            is_strong
        } else {
            self.may_log_in(user, fingerprint).await?.is_some()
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
        self.verified = self.may_log_in(user, fingerprint).await?;
        Ok(if self.verified.is_some() {
            Auth::Accept
        } else {
            Auth::reject()
        })
    }

    async fn auth_succeeded(&mut self, session: &mut Session) -> anyhow::Result<()> {
        match self.verified.take() {
            Some(verified) => {
                let span = verified.realm.state.span();
                let login = self.log_in(verified, session.remote_sshid());
                login.instrument(span).await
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
        let target = self
            .access
            .as_ref()
            .filter(|_| port == TUNNEL_PORT)
            .and_then(|access| access.mode(host).map(|mode| (access, mode)));
        let failure = if let Some((access, mode)) = target {
            self.running.retain(|_, task| !task.is_finished());
            if self.running.len() < access.max_channels {
                let id = channel.id();
                reply.accept().await;
                let router = access.router.clone();
                let task = self
                    .channels
                    .serve(channel, mode, router, self.state.span());
                self.running.insert(id, task);
                return Ok(());
            }
            ChannelOpenFailure::ResourceShortage
        } else {
            self.refuse_tunnel("direct-tcpip", Some((host, port)));
            ChannelOpenFailure::AdministrativelyProhibited
        };
        reply.reject(failure).await;
        Ok(())
    }

    fn data(
        &mut self,
        _channel: ChannelId,
        data: &[u8],
        _session: &mut Session,
    ) -> impl Future<Output = anyhow::Result<()>> {
        let is_join_only = self.login.is_some();
        if is_join_only {
            self.join_data += data.len();
        }
        ready(if self.join_data > MAX_JOIN_DATA {
            Err(anyhow!("a join-only connection sent too much"))
        } else {
            Ok(())
        })
    }

    /// Clients have no use for it, and russh keeps a record for each change between it and data,
    /// which is many times larger than a short packet.
    fn extended_data(
        &mut self,
        _channel: ChannelId,
        _code: u32,
        _data: &[u8],
        _session: &mut Session,
    ) -> impl Future<Output = anyhow::Result<()>> {
        let is_join_only = self.login.is_some();
        ready(if is_join_only {
            Err(anyhow!("a join-only connection sent extended data"))
        } else {
            Ok(())
        })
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
