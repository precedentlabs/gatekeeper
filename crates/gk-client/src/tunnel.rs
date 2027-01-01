//! The local listener and the connection behind it.

use std::{
    future,
    io::{self, ErrorKind},
    net::{SocketAddr, TcpListener as StdListener},
    pin::{Pin, pin},
    sync::Arc,
    task::{Context, Poll, ready},
    time::Duration,
};

use gk_proto::{
    TUNNEL_ZSTD_HOST,
    compress::{CLIENT_WINDOW_LOG, ZstdStream},
};
use russh::{Channel, client::Msg, keys::PrivateKey};
use serde::Serialize;
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt as _, ReadBuf, copy, sink},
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
/// One less than the server allows channels: that one is for the stream of monthly limits. More
/// wait in the listen backlog, so that they do not use up the file descriptors that a reconnect needs.
const MAX_CONNECTIONS: usize = 255;
/// How long to read the rest of a request that has its reply; closing earlier could discard it.
const LINGER: Duration = Duration::from_secs(5);
const PIPE_BUF_SIZE: usize = 16 * 1024;
/// Bounds steps per direction per poll so neither side can starve the other.
const MAX_PIPE_ITERS: usize = 16;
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
        let mut opening = pin!(session.open(TUNNEL_ZSTD_HOST, peer));
        match timeout_at(deadline, &mut opening).await {
            Ok(Ok(channel)) => {
                let carried = carry(&mut local, channel).await;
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
async fn next_session(current: &mut watch::Receiver<Current>) -> Current {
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

/// Copies both ways over a per-channel zstd stream until the server closes it, which may happen
/// in the middle of an upload. Dropping `ZstdStream` closes the channel via `ChannelCloseOnDrop`.
async fn carry(local: &mut TcpStream, channel: Channel<Msg>) -> io::Result<()> {
    let stream = channel.into_stream();
    local.set_nodelay(true)?;
    let mut zstd = ZstdStream::new(stream, CLIENT_WINDOW_LOG)?;
    let mut pipe = Pipe::new();
    future::poll_fn(|cx| pipe.poll(cx, local, &mut zstd)).await
}

struct Buf {
    data: Box<[u8]>,
    pos: usize,
    len: usize,
}

impl Buf {
    fn new() -> Self {
        Self {
            data: vec![0; PIPE_BUF_SIZE].into_boxed_slice(),
            pos: 0,
            len: 0,
        }
    }

    const fn is_empty(&self) -> bool {
        self.pos == self.len
    }

    const fn clear(&mut self) {
        self.pos = 0;
        self.len = 0;
    }

    /// Writes one chunk of buffered bytes to `dst`, clearing the buffer once fully drained.
    fn drain_step<W: AsyncWrite + Unpin>(
        &mut self,
        cx: &mut Context<'_>,
        dst: &mut W,
    ) -> Poll<io::Result<()>> {
        let n = ready!(Pin::new(dst).poll_write(cx, &self.data[self.pos..self.len]))?;
        if n == 0 {
            return Poll::Ready(Err(ErrorKind::WriteZero.into()));
        }
        self.pos += n;
        if self.is_empty() {
            self.clear();
        }
        Poll::Ready(Ok(()))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum UploadState {
    Active { dirty: bool },
    Flushing,
    ShuttingDown,
    Done,
}

/// Lock-free bidirectional relay between a local socket and the tunnel's zstd stream.
struct Pipe {
    upload_buf: Buf,
    download_buf: Buf,
    upload: UploadState,
}

impl Pipe {
    fn new() -> Self {
        Self {
            upload_buf: Buf::new(),
            download_buf: Buf::new(),
            upload: UploadState::Active { dirty: false },
        }
    }

    fn poll<L, R>(
        &mut self,
        cx: &mut Context<'_>,
        local: &mut L,
        remote: &mut R,
    ) -> Poll<io::Result<()>>
    where
        L: AsyncRead + AsyncWrite + Unpin,
        R: AsyncRead + AsyncWrite + Unpin,
    {
        // Download runs first so server replies and closes preempt local uploads, while both
        // directions share the per-poll step cap so a fast download cannot starve uploads.
        let download_yielded = match self.poll_download(cx, local, remote) {
            Poll::Ready(Ok(true)) => return Poll::Ready(Ok(())),
            Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
            Poll::Ready(Ok(false)) => true,
            Poll::Pending => false,
        };
        let upload_yielded = self.poll_upload(cx, local, remote)?;
        if download_yielded || upload_yielded {
            cx.waker().wake_by_ref();
        }
        Poll::Pending
    }

    /// Returns `Ok(true)` on download EOF (with `download_buf` drained) or `Ok(false)` when the
    /// per-poll step cap was reached.
    fn poll_download<L, R>(
        &mut self,
        cx: &mut Context<'_>,
        local: &mut L,
        remote: &mut R,
    ) -> Poll<io::Result<bool>>
    where
        L: AsyncWrite + Unpin,
        R: AsyncRead + Unpin,
    {
        for _ in 0..MAX_PIPE_ITERS {
            if !self.download_buf.is_empty() {
                ready!(self.download_buf.drain_step(cx, local))?;
                continue;
            }
            let mut read_buf = ReadBuf::new(&mut self.download_buf.data);
            ready!(Pin::new(&mut *remote).poll_read(cx, &mut read_buf))?;
            let n = read_buf.filled().len();
            if n == 0 {
                return Poll::Ready(Ok(true));
            }
            self.download_buf.len = n;
        }
        Poll::Ready(Ok(false))
    }

    fn poll_upload<L, R>(
        &mut self,
        cx: &mut Context<'_>,
        local: &mut L,
        remote: &mut R,
    ) -> io::Result<bool>
    where
        L: AsyncRead + Unpin,
        R: AsyncWrite + Unpin,
    {
        for _ in 0..MAX_PIPE_ITERS {
            let keep_going = if self.upload_buf.is_empty() {
                self.step_upload(cx, local, remote)?
            } else {
                self.drain_upload_step(cx, remote)
            };
            if !keep_going {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn drain_upload_step<R: AsyncWrite + Unpin>(
        &mut self,
        cx: &mut Context<'_>,
        remote: &mut R,
    ) -> bool {
        match self.upload_buf.drain_step(cx, remote) {
            Poll::Ready(Ok(())) => {
                self.upload = UploadState::Active { dirty: true };
                true
            }
            Poll::Ready(Err(error)) => {
                self.stop_upload(&error);
                false
            }
            Poll::Pending => false,
        }
    }

    fn step_upload<L, R>(
        &mut self,
        cx: &mut Context<'_>,
        local: &mut L,
        remote: &mut R,
    ) -> io::Result<bool>
    where
        L: AsyncRead + Unpin,
        R: AsyncWrite + Unpin,
    {
        match self.upload {
            UploadState::Done => Ok(false),
            UploadState::ShuttingDown => {
                let result = Pin::new(remote).poll_shutdown(cx);
                self.finish_remote_op(result, UploadState::Done);
                Ok(false)
            }
            UploadState::Flushing => {
                let result = Pin::new(remote).poll_flush(cx);
                Ok(self.finish_remote_op(result, UploadState::Active { dirty: false }))
            }
            UploadState::Active { dirty } => self.poll_upload_read(cx, local, remote, dirty),
        }
    }

    fn poll_upload_read<L, R>(
        &mut self,
        cx: &mut Context<'_>,
        local: &mut L,
        remote: &mut R,
        dirty: bool,
    ) -> io::Result<bool>
    where
        L: AsyncRead + Unpin,
        R: AsyncWrite + Unpin,
    {
        let mut read_buf = ReadBuf::new(&mut self.upload_buf.data);
        match Pin::new(local).poll_read(cx, &mut read_buf) {
            Poll::Ready(Ok(())) => {
                let n = read_buf.filled().len();
                if n == 0 {
                    self.upload = UploadState::ShuttingDown;
                } else {
                    self.upload_buf.len = n;
                }
                Ok(true)
            }
            Poll::Ready(Err(error)) => Err(error),
            Poll::Pending if dirty => {
                self.upload = UploadState::Flushing;
                let result = Pin::new(remote).poll_flush(cx);
                self.finish_remote_op(result, UploadState::Active { dirty: false });
                Ok(false)
            }
            Poll::Pending => Ok(false),
        }
    }

    fn finish_remote_op(&mut self, poll: Poll<io::Result<()>>, next: UploadState) -> bool {
        match poll {
            Poll::Ready(Ok(())) => {
                self.upload = next;
                true
            }
            Poll::Ready(Err(error)) => {
                self.stop_upload(&error);
                false
            }
            Poll::Pending => false,
        }
    }

    fn stop_upload(&mut self, error: &io::Error) {
        tracing::debug!(%error, "upload to the server stopped");
        self.upload_buf.clear();
        self.upload = UploadState::Done;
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

#[cfg(test)]
mod tests {
    use std::{
        collections::VecDeque,
        sync::atomic::{AtomicUsize, Ordering},
        task::{Wake, Waker},
    };

    use super::*;

    struct MockStream {
        reads: VecDeque<Poll<io::Result<Vec<u8>>>>,
        written: Vec<u8>,
        flushes: usize,
        flush_pending: bool,
        flush_results: VecDeque<Poll<io::Result<()>>>,
        shutdowns: usize,
        shutdown_results: VecDeque<Poll<io::Result<()>>>,
        write_results: VecDeque<Poll<io::Result<usize>>>,
        writes_while_flushing: usize,
    }

    impl MockStream {
        fn new() -> Self {
            Self {
                reads: VecDeque::new(),
                written: Vec::new(),
                flushes: 0,
                flush_pending: false,
                flush_results: VecDeque::new(),
                shutdowns: 0,
                shutdown_results: VecDeque::new(),
                write_results: VecDeque::new(),
                writes_while_flushing: 0,
            }
        }
    }

    impl AsyncRead for MockStream {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            match self.reads.pop_front().unwrap_or(Poll::Pending) {
                Poll::Ready(Ok(chunk)) => {
                    buf.put_slice(&chunk);
                    Poll::Ready(Ok(()))
                }
                Poll::Ready(Err(error)) => Poll::Ready(Err(error)),
                Poll::Pending => Poll::Pending,
            }
        }
    }

    impl AsyncWrite for MockStream {
        fn poll_write(
            mut self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            if self.flush_pending {
                self.writes_while_flushing += 1;
            }
            let result = self
                .write_results
                .pop_front()
                .unwrap_or(Poll::Ready(Ok(buf.len())));
            if let Poll::Ready(Ok(n)) = result {
                self.written.extend_from_slice(&buf[..n]);
            }
            result
        }

        fn poll_flush(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            self.flushes += 1;
            let result = self
                .flush_results
                .pop_front()
                .unwrap_or(Poll::Ready(Ok(())));
            self.flush_pending = result.is_pending();
            result
        }

        fn poll_shutdown(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            self.shutdowns += 1;
            self.shutdown_results
                .pop_front()
                .unwrap_or(Poll::Ready(Ok(())))
        }
    }

    #[derive(Default)]
    struct CountingWaker(AtomicUsize);

    impl Wake for CountingWaker {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[test]
    fn pipe_handles_pending_flush_shutdown_and_download_eof() {
        let counter = Arc::new(CountingWaker::default());
        let waker = Waker::from(Arc::clone(&counter));
        let mut cx = Context::from_waker(&waker);

        // Pending read while clean does not flush.
        let mut pipe = Pipe::new();
        let mut local = MockStream::new();
        let mut remote = MockStream::new();
        assert!(pipe.poll(&mut cx, &mut local, &mut remote).is_pending());
        assert_eq!(remote.flushes, 0);

        // Partial upload write followed by Pending drains the remainder on the next poll.
        local.reads.push_back(Poll::Ready(Ok(b"req1".to_vec())));
        local.reads.push_back(Poll::Pending);
        remote.write_results.push_back(Poll::Ready(Ok(2)));
        remote.write_results.push_back(Poll::Pending);
        remote.write_results.push_back(Poll::Ready(Ok(2)));
        assert!(pipe.poll(&mut cx, &mut local, &mut remote).is_pending());
        assert_eq!(remote.written, b"re");
        assert!(!pipe.upload_buf.is_empty());

        // Flush returning Pending blocks further reads/writes until complete; then reads resume.
        local.reads.push_back(Poll::Ready(Ok(b"req2".to_vec())));
        local.reads.push_back(Poll::Pending);
        remote.flush_results.push_back(Poll::Pending);
        remote.flush_results.push_back(Poll::Pending);
        remote.flush_results.push_back(Poll::Ready(Ok(())));
        assert!(pipe.poll(&mut cx, &mut local, &mut remote).is_pending());
        assert!(pipe.upload == UploadState::Flushing);
        assert_eq!(remote.flushes, 1);
        assert_eq!(remote.written, b"req1");
        assert!(pipe.poll(&mut cx, &mut local, &mut remote).is_pending());
        assert!(pipe.upload == UploadState::Flushing);
        assert_eq!(remote.flushes, 2);
        assert_eq!(remote.writes_while_flushing, 0);
        assert_eq!(remote.written, b"req1");
        assert!(pipe.poll(&mut cx, &mut local, &mut remote).is_pending());
        assert!(pipe.upload == UploadState::Active { dirty: false });
        assert_eq!(remote.flushes, 4);
        assert_eq!(remote.writes_while_flushing, 0);
        assert_eq!(remote.written, b"req1req2");

        // Local EOF with Pending shutdown finishes on the next poll; download keeps running.
        local.reads.push_back(Poll::Ready(Ok(Vec::new())));
        remote.shutdown_results.push_back(Poll::Pending);
        remote.shutdown_results.push_back(Poll::Ready(Ok(())));
        assert!(pipe.poll(&mut cx, &mut local, &mut remote).is_pending());
        assert!(pipe.upload == UploadState::ShuttingDown);
        assert_eq!(remote.shutdowns, 1);
        assert!(pipe.poll(&mut cx, &mut local, &mut remote).is_pending());
        assert!(pipe.upload == UploadState::Done);
        assert_eq!(remote.shutdowns, 2);

        // Partial download write finishes flushing before download EOF returns Ok(()) even while
        // upload is Pending.
        let mut pipe = Pipe::new();
        let mut local = MockStream::new();
        let mut remote = MockStream::new();
        remote.reads.push_back(Poll::Ready(Ok(b"hello".to_vec())));
        remote.reads.push_back(Poll::Ready(Ok(Vec::new())));
        local.write_results.push_back(Poll::Ready(Ok(2)));
        local.write_results.push_back(Poll::Pending);
        assert!(pipe.poll(&mut cx, &mut local, &mut remote).is_pending());
        assert_eq!(local.written, b"he");
        assert!(matches!(
            pipe.poll(&mut cx, &mut local, &mut remote),
            Poll::Ready(Ok(()))
        ));
        assert_eq!(local.written, b"hello");
    }

    #[test]
    fn pipe_handles_errors() {
        enum Fault {
            WriteErr,
            WriteZero,
            FlushErr,
            ShutdownErr,
        }

        let counter = Arc::new(CountingWaker::default());
        let waker = Waker::from(Arc::clone(&counter));
        let mut cx = Context::from_waker(&waker);

        // Upload write error, WriteZero, flush error, and shutdown error clear any buffered upload
        // bytes, stop upload without retrying, and still drain the download reply.
        for (case, fault) in [
            ("write err", Fault::WriteErr),
            ("write zero", Fault::WriteZero),
            ("flush err", Fault::FlushErr),
            ("shutdown err", Fault::ShutdownErr),
        ] {
            let mut pipe = Pipe::new();
            let mut local = MockStream::new();
            let mut remote = MockStream::new();
            match fault {
                Fault::WriteErr => {
                    local.reads.push_back(Poll::Ready(Ok(b"body".to_vec())));
                    remote
                        .write_results
                        .push_back(Poll::Ready(Err(io::Error::from(ErrorKind::BrokenPipe))));
                }
                Fault::WriteZero => {
                    local.reads.push_back(Poll::Ready(Ok(b"body".to_vec())));
                    remote.write_results.push_back(Poll::Ready(Ok(0)));
                }
                Fault::FlushErr => {
                    local.reads.push_back(Poll::Ready(Ok(b"body".to_vec())));
                    remote
                        .flush_results
                        .push_back(Poll::Ready(Err(io::Error::from(ErrorKind::BrokenPipe))));
                }
                Fault::ShutdownErr => {
                    local.reads.push_back(Poll::Ready(Ok(Vec::new())));
                    remote
                        .shutdown_results
                        .push_back(Poll::Ready(Err(io::Error::from(ErrorKind::BrokenPipe))));
                }
            }
            assert!(
                pipe.poll(&mut cx, &mut local, &mut remote).is_pending(),
                "{case}"
            );
            assert!(pipe.upload == UploadState::Done, "{case}");
            assert!(pipe.upload_buf.is_empty(), "{case}");
            let written_before = remote.written.len();
            assert!(
                pipe.poll(&mut cx, &mut local, &mut remote).is_pending(),
                "{case}"
            );
            assert_eq!(remote.written.len(), written_before, "{case}");
            remote.reads.push_back(Poll::Ready(Ok(b"413".to_vec())));
            remote.reads.push_back(Poll::Ready(Ok(Vec::new())));
            assert!(
                matches!(
                    pipe.poll(&mut cx, &mut local, &mut remote),
                    Poll::Ready(Ok(()))
                ),
                "{case}"
            );
            assert_eq!(local.written, b"413", "{case}");
        }

        // Local read error and download WriteZero propagate immediately.
        let mut pipe = Pipe::new();
        let mut local = MockStream::new();
        let mut remote = MockStream::new();
        local.reads.push_back(Poll::Ready(Err(io::Error::from(
            ErrorKind::ConnectionReset,
        ))));
        assert!(matches!(
            pipe.poll(&mut cx, &mut local, &mut remote),
            Poll::Ready(Err(error)) if error.kind() == ErrorKind::ConnectionReset
        ));
        let mut pipe = Pipe::new();
        let mut local = MockStream::new();
        let mut remote = MockStream::new();
        remote.reads.push_back(Poll::Ready(Ok(b"hi".to_vec())));
        local.write_results.push_back(Poll::Ready(Ok(0)));
        assert!(matches!(
            pipe.poll(&mut cx, &mut local, &mut remote),
            Poll::Ready(Err(error)) if error.kind() == ErrorKind::WriteZero
        ));
    }

    #[test]
    fn pipe_caps_both_directions_and_resumes() {
        let counter = Arc::new(CountingWaker::default());
        let waker = Waker::from(Arc::clone(&counter));
        let mut cx = Context::from_waker(&waker);

        // Upload iteration cap bounds work per poll, wakes the task, and resumes on the next poll.
        let mut pipe = Pipe::new();
        let mut local = MockStream::new();
        let mut remote = MockStream::new();
        for _ in 0..MAX_PIPE_ITERS {
            local.reads.push_back(Poll::Ready(Ok(vec![1; 16])));
        }
        let before = counter.0.load(Ordering::Relaxed);
        assert!(pipe.poll(&mut cx, &mut local, &mut remote).is_pending());
        assert_eq!(counter.0.load(Ordering::Relaxed), before + 1);
        assert_eq!(remote.written.len(), (MAX_PIPE_ITERS / 2) * 16);
        assert!(!local.reads.is_empty());
        assert!(pipe.poll(&mut cx, &mut local, &mut remote).is_pending());
        assert_eq!(remote.written.len(), MAX_PIPE_ITERS * 16);
        assert!(local.reads.is_empty());

        // Download iteration cap yields so concurrent uploads are not starved (R1core-1).
        let mut pipe = Pipe::new();
        let mut local = MockStream::new();
        let mut remote = MockStream::new();
        for _ in 0..MAX_PIPE_ITERS {
            remote.reads.push_back(Poll::Ready(Ok(vec![2; 16])));
        }
        remote.reads.push_back(Poll::Ready(Ok(Vec::new())));
        local.reads.push_back(Poll::Ready(Ok(b"hi".to_vec())));
        let before = counter.0.load(Ordering::Relaxed);
        assert!(pipe.poll(&mut cx, &mut local, &mut remote).is_pending());
        assert_eq!(counter.0.load(Ordering::Relaxed), before + 1);
        assert_eq!(local.written.len(), (MAX_PIPE_ITERS / 2) * 16);
        assert_eq!(remote.written, b"hi");
        assert!(pipe.poll(&mut cx, &mut local, &mut remote).is_pending());
        assert_eq!(counter.0.load(Ordering::Relaxed), before + 2);
        assert_eq!(local.written.len(), MAX_PIPE_ITERS * 16);
        assert!(matches!(
            pipe.poll(&mut cx, &mut local, &mut remote),
            Poll::Ready(Ok(()))
        ));
    }
}
