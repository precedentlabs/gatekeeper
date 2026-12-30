//! The local listener and the connection behind it.

use std::{
    future,
    io::{self, ErrorKind},
    net::{SocketAddr, TcpListener as StdListener},
    pin::pin,
    sync::Arc,
    time::Duration,
};

use gk_proto::TUNNEL_HOST;
use russh::{Channel, ChannelMsg, client::Msg, keys::PrivateKey};
use serde::Serialize;
use tokio::{
    io::{AsyncWriteExt as _, copy, sink},
    net::{TcpListener, TcpStream},
    sync::watch,
    task::JoinSet,
    time::{Instant, sleep, timeout, timeout_at},
};
use tokio_util::task::AbortOnDropHandle;

use crate::{
    ClientError,
    backoff::Backoff,
    profile::Profile,
    session::{Algorithms, Server, Session},
};

/// How long a local connection waits for the tunnel before it gets [`UNAVAILABLE`].
const TUNNEL_WAIT: Duration = Duration::from_secs(30);
const ACCEPT_RETRY: Duration = Duration::from_millis(100);
/// One less than the server allows channels: that one is for the client's own request. More wait
/// in the listen backlog, so that they do not use up the file descriptors that a reconnect needs.
const MAX_CONNECTIONS: usize = 255;
/// How long to read the rest of a request that has its reply; closing earlier could discard it.
const LINGER: Duration = Duration::from_secs(5);
/// A session that ends sooner does not start the backoff over.
const LASTING_SESSION: Duration = Duration::from_secs(30);
const UNAVAILABLE: &[u8] = b"HTTP/1.1 503 Service Unavailable\r\n\
    content-type: text/plain\r\n\
    content-length: 36\r\n\
    connection: close\r\n\
    \r\n\
    The GateKeeper tunnel is not ready.\n";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum TunnelState {
    Disconnected,
    Connecting,
    Connected,
    /// Stays until the attempt has succeeded or failed.
    Reconnecting {
        attempt: u32,
        next_in_ms: u64,
    },
    /// Final: the tunnel has given up and its listener is closed.
    Failed {
        cause: Failure,
        reason: String,
    },
}

/// What a user has to act on differently.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Failure {
    /// Someone may be impersonating the server.
    HostKeyChanged,
    LoginRejected,
    WrongServer,
    PortInUse,
    Other,
}

impl TunnelState {
    pub fn failed(error: &ClientError) -> Self {
        let cause = match error {
            ClientError::HostKeyMismatch => Failure::HostKeyChanged,
            ClientError::LoginRejected => Failure::LoginRejected,
            ClientError::NoCommonAlgorithm => Failure::WrongServer,
            ClientError::PortInUse(_) => Failure::PortInUse,
            _ => Failure::Other,
        };
        Self::Failed {
            cause,
            reason: error.to_string(),
        }
    }
}

/// The current connection, while there is one.
pub(super) type Current = Option<Arc<Session>>;

/// Tells who follows the connection about it. Dropped with the tunnel, it takes back the last one:
/// a receiver would keep that open.
struct Publisher(watch::Sender<Current>);

impl Drop for Publisher {
    fn drop(&mut self) {
        self.0.send_replace(None);
    }
}

/// A running tunnel. Dropping it ends it; [`Tunnel::stop`] also waits for that.
pub struct Tunnel {
    state: watch::Sender<TunnelState>,
    pub(super) session: watch::Receiver<Current>,
    pub(super) is_service: bool,
    local_addr: Option<SocketAddr>,
    task: Option<AbortOnDropHandle<()>>,
}

impl Tunnel {
    /// Binds the local listener, then connects in the background. Problems show up in
    /// [`Tunnel::state`]. Must be called in a Tokio runtime.
    pub fn start(profile: Profile, key: Arc<PrivateKey>) -> Self {
        let (current, session) = watch::channel(None);
        let current = Publisher(current);
        let is_service = profile.is_service();
        let addr = SocketAddr::new(profile.bind_addr, profile.bind_port);
        match bind(addr) {
            Ok((listener, local_addr)) => {
                let state = watch::Sender::new(TunnelState::Connecting);
                let task = tokio::spawn(run(listener, profile, key, current, state.clone()));
                Self {
                    state,
                    session,
                    is_service,
                    local_addr: Some(local_addr),
                    task: Some(AbortOnDropHandle::new(task)),
                }
            }
            Err(error) => {
                let error = if error.kind() == ErrorKind::AddrInUse {
                    ClientError::PortInUse(addr.port())
                } else {
                    ClientError::Listen { addr, error }
                };
                Self {
                    state: watch::Sender::new(TunnelState::failed(&error)),
                    session,
                    is_service,
                    local_addr: None,
                    task: None,
                }
            }
        }
    }

    pub fn state(&self) -> watch::Receiver<TunnelState> {
        self.state.subscribe()
    }

    /// Where the listener was bound; `None` when that failed.
    pub const fn local_addr(&self) -> Option<SocketAddr> {
        self.local_addr
    }

    /// What the current connection negotiated; `None` while there is none.
    pub fn algorithms(&self) -> Option<Algorithms> {
        self.session.borrow().as_ref()?.algorithms()
    }

    /// Closes the connection and frees the port. The last state is `Disconnected`.
    pub async fn stop(self) {
        if let Some(task) = self.task {
            task.abort();
            // Only says that the task was aborted.
            let _ = task.await;
        }
        self.state.send_replace(TunnelState::Disconnected);
    }
}

#[expect(
    clippy::disallowed_types,
    reason = "bind and listen on a local address return at once; the socket is then non-blocking"
)]
fn bind(addr: SocketAddr) -> io::Result<(TcpListener, SocketAddr)> {
    #[cfg(any(windows, target_os = "macos"))]
    if is_held_on_all_addresses(addr) {
        return Err(ErrorKind::AddrInUse.into());
    }
    let listener = StdListener::bind(addr)?;
    listener.set_nonblocking(true)?;
    let local_addr = listener.local_addr()?;
    Ok((TcpListener::from_std(listener)?, local_addr))
}

/// Whether another listener has the port on all addresses. Windows and macOS would let us bind `addr`
/// and so take its connections. On Windows only a bind of the same kind, IPv6 only or both families,
/// fails; on macOS the one of `addr`'s family also finds a listener of both.
#[cfg(any(windows, target_os = "macos"))]
fn is_held_on_all_addresses(addr: SocketAddr) -> bool {
    use std::net::{Ipv4Addr, Ipv6Addr};

    use socket2::{Domain, Socket, Type};

    let own_family = if addr.is_ipv4() {
        Ipv4Addr::UNSPECIFIED.into()
    } else {
        Ipv6Addr::UNSPECIFIED.into()
    };
    let probes = [
        (own_family, true),
        // On macOS this one would also fail next to an IPv6-only listener, which leaves IPv4 free.
        #[cfg(windows)]
        (Ipv6Addr::UNSPECIFIED.into(), false),
    ];
    probes.into_iter().any(|(all, is_one_family)| {
        let all = SocketAddr::new(all, addr.port());
        let bound = Socket::new(Domain::for_address(all), Type::STREAM, None).and_then(|socket| {
            if all.is_ipv6() {
                socket.set_only_v6(is_one_family)?;
            }
            // Without it, connections that were just closed count as well.
            #[cfg(target_os = "macos")]
            socket.set_reuse_address(true)?;
            socket.bind(&all.into())
        });
        // Any other error, for example without IPv6, says nothing about the port.
        bound.is_err_and(|error| error.kind() == ErrorKind::AddrInUse)
    })
}

/// Serves local connections until the tunnel fails for good. Owns every task of the tunnel.
async fn run(
    listener: TcpListener,
    profile: Profile,
    key: Arc<PrivateKey>,
    current: Publisher,
    state: watch::Sender<TunnelState>,
) {
    let mut connections = JoinSet::new();
    let failure = {
        let mut connected = pin!(stay_connected(&profile, &key, &current.0, &state));
        loop {
            tokio::select! {
                failure = &mut connected => break failure,
                accepted = listener.accept(), if connections.len() < MAX_CONNECTIONS => match accepted {
                    Ok((local, peer)) => {
                        connections.spawn(serve(local, peer, current.0.subscribe()));
                    }
                    Err(error) => {
                        tracing::warn!(%error, "accepting a local connection failed");
                        sleep(ACCEPT_RETRY).await;
                    }
                },
                Some(_) = connections.join_next() => {}
            }
        }
    };
    drop(listener);
    tracing::warn!(error = %failure, "the tunnel has failed");
    state.send_replace(TunnelState::failed(&failure));
    // Connections that still wait for a session get their 503 now.
    drop(current);
    while connections.join_next().await.is_some() {}
}

/// Connects and reconnects; returns only when trying again is pointless.
async fn stay_connected(
    profile: &Profile,
    key: &Arc<PrivateKey>,
    current: &watch::Sender<Current>,
    state: &watch::Sender<TunnelState>,
) -> ClientError {
    let server = Server {
        host: &profile.server_host,
        port: profile.server_port,
        fingerprint: profile.host_fingerprint,
    };
    let mut backoff = Backoff::default();
    loop {
        match Session::connect(server, &profile.username, Arc::clone(key)).await {
            Ok(session) => {
                let connected_at = Instant::now();
                let ended = session.ended().clone();
                current.send_replace(Some(Arc::new(session)));
                state.send_replace(TunnelState::Connected);
                ended.cancelled().await;
                current.send_replace(None);
                if connected_at.elapsed() >= LASTING_SESSION {
                    backoff = Backoff::default();
                }
                tracing::warn!("the connection to the server was lost");
            }
            Err(
                error @ (ClientError::HostKeyMismatch
                | ClientError::NoCommonAlgorithm
                | ClientError::LoginRejected),
            ) => return error,
            Err(error) => tracing::warn!(%error, "connecting to the server failed"),
        }
        let (attempt, next_in_ms) = backoff.advance();
        state.send_replace(TunnelState::Reconnecting {
            attempt,
            next_in_ms,
        });
        sleep(Duration::from_millis(next_in_ms)).await;
    }
}

/// Carries one local connection over a channel of its own.
async fn serve(mut local: TcpStream, peer: SocketAddr, mut current: watch::Receiver<Current>) {
    let deadline = Instant::now() + TUNNEL_WAIT;
    while let Ok(Some(session)) = timeout_at(deadline, next_session(&mut current)).await {
        let mut opening = pin!(session.open(TUNNEL_HOST, peer));
        match timeout_at(deadline, &mut opening).await {
            Ok(Ok(mut channel)) => {
                let carried = carry(&mut local, &mut channel).await;
                // Fails when the session is over, which closes the channel as well.
                let _ = channel.close().await;
                return finish(local, carried).await;
            }
            Ok(Err(error)) => match *error {
                russh::Error::ChannelOpenFailure(reason) => {
                    tracing::warn!(?reason, "the server refused a channel");
                    break;
                }
                // The connection broke; the next one can still serve this.
                _ => session.ended().cancelled().await,
            },
            Err(_) => {
                let refused = local.write_all(UNAVAILABLE).await;
                finish(local, refused).await;
                // The server may still open the channel. Until then this counts as a connection,
                // so that a server that answers nothing does not collect more and more of them.
                if let Ok(channel) = opening.await {
                    let _ = channel.close().await;
                }
                return;
            }
        }
    }
    let refused = local.write_all(UNAVAILABLE).await;
    finish(local, refused).await;
}

/// Waits for a usable session. `None` when the tunnel has failed.
pub(super) async fn next_session(current: &mut watch::Receiver<Current>) -> Current {
    current
        .wait_for(|current| {
            current
                .as_ref()
                .is_some_and(|session| !session.ended().is_cancelled())
        })
        .await
        .ok()?
        .clone()
}

/// Copies both ways until the server closes the channel, which it may do in the middle of an
/// upload. russh does not tell the writer of the channel, so only the reading side ends this.
async fn carry(local: &mut TcpStream, channel: &mut Channel<Msg>) -> io::Result<()> {
    local.set_nodelay(true)?;
    let mut to_server = channel.make_writer();
    let (mut requests, mut replies) = local.split();
    let upload = async {
        copy(&mut requests, &mut to_server).await?;
        to_server.shutdown().await?;
        future::pending().await
    };
    let download = async {
        loop {
            match channel.wait().await {
                Some(ChannelMsg::Data { data }) => replies.write_all(&data).await?,
                Some(ChannelMsg::Eof) => replies.shutdown().await?,
                Some(ChannelMsg::Close) | None => return Ok(()),
                Some(_) => {}
            }
        }
    };
    tokio::select! {
        ended = upload => ended,
        ended = download => ended,
    }
}

/// Ends a local connection that has got its last byte, unless that failed.
async fn finish(mut local: TcpStream, written: io::Result<()>) {
    let finished = async {
        written?;
        local.shutdown().await?;
        // Running into the limit is fine: the reply had its time to arrive.
        let _ = timeout(LINGER, copy(&mut local, &mut sink())).await;
        Ok::<_, io::Error>(())
    };
    if let Err(error) = finished.await {
        tracing::debug!(%error, "a local connection was cut off");
    }
}
