//! One authenticated SSH connection.

use std::{
    borrow::Cow,
    future,
    io::{self, ErrorKind},
    net::SocketAddr,
    pin::Pin,
    sync::{Arc, OnceLock},
    task::{Context, Poll, ready},
    time::Duration,
};

use bytes::BytesMut;
use gk_proto::{TUNNEL_PORT, crypto};
use russh::{
    Channel, Names, SshId,
    client::{self, AuthResult, Msg},
    keys::{PrivateKey, PrivateKeyWithHashAlg, PublicKeyOrCertificate, ssh_key::Fingerprint},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::TcpStream,
    time::{Sleep, sleep, timeout},
};
use tokio_util::sync::{CancellationToken, DropGuard, WaitForCancellationFutureOwned};

use crate::ClientError;

/// From connecting to logged in; the server allows as long.
const LOGIN_TIMEOUT: Duration = Duration::from_secs(20);
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);
const KEEPALIVE_MAX: usize = 2;
/// How long the network may take no data at all. No keepalive is sent or missed in that time, so
/// this ends the session instead.
const WRITE_TIMEOUT: Duration = Duration::from_secs(60);
/// The most to give the network at once. Windows takes a write of any size, then takes nothing
/// until nearly all of it is sent, which looks like no progress for minutes on a slow network.
const WRITE_STEP: usize = 64 * 1024;

const READ_AHEAD_STEP: usize = 16 * 1024;
/// Less than the windows of all channels together allow, so a server that sends more than this
/// while it takes nothing costs a reconnect, not the memory.
const READ_AHEAD_MAX: usize = 64 * 1024 * 1024;

/// The negotiated algorithm names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Algorithms {
    pub kex: String,
    pub host_key: String,
    pub cipher: String,
}

/// Whom to connect to and what its host key must be.
#[derive(Clone, Copy)]
pub(super) struct Server<'a> {
    pub(super) host: &'a str,
    pub(super) port: u16,
    pub(super) fingerprint: Fingerprint,
}

/// Dropping it closes the connection.
pub(super) struct Session {
    handle: Arc<client::Handle<Handler>>,
    algorithms: Arc<OnceLock<Algorithms>>,
    ended: CancellationToken,
    _close: DropGuard,
}

impl Session {
    /// Connects, checks the host key and logs in.
    pub(super) async fn connect(
        server: Server<'_>,
        user: &str,
        key: Arc<PrivateKey>,
    ) -> Result<Self, ClientError> {
        timeout(LOGIN_TIMEOUT, Self::login(server, user, key))
            .await
            .map_err(|_| ClientError::Timeout)?
    }

    async fn login(
        server: Server<'_>,
        user: &str,
        key: Arc<PrivateKey>,
    ) -> Result<Self, ClientError> {
        let stream = TcpStream::connect((server.host, server.port))
            .await
            .map_err(russh::Error::from)?;
        stream.set_nodelay(true).map_err(russh::Error::from)?;

        let ended = CancellationToken::new();
        let close = ended.clone().drop_guard();
        let algorithms = Arc::new(OnceLock::new());
        let handler = Handler {
            fingerprint: server.fingerprint,
            algorithms: Arc::clone(&algorithms),
            _ended: ended.clone().drop_guard(),
        };
        let socket = Socket::new(stream, &ended);
        let mut handle = Box::pin(client::connect_stream(Arc::new(config()), socket, handler))
            .await
            .map_err(|error| match error {
                russh::Error::UnknownKey => ClientError::HostKeyMismatch,
                russh::Error::NoCommonAlgo { .. } => ClientError::NoCommonAlgorithm,
                error => error.into(),
            })?;

        match handle
            .authenticate_publickey(user, PrivateKeyWithHashAlg::new(key, None))
            .await?
        {
            AuthResult::Success => Ok(Self {
                handle: Arc::new(handle),
                algorithms,
                ended,
                _close: close,
            }),
            // What russh reports when the connection is lost; a real rejection names `publickey`.
            AuthResult::Failure {
                remaining_methods, ..
            } if remaining_methods.is_empty() => Err(russh::Error::Disconnect.into()),
            AuthResult::Failure { .. } => Err(ClientError::LoginRejected),
        }
    }

    pub(super) fn algorithms(&self) -> Option<Algorithms> {
        self.algorithms.get().cloned()
    }

    /// Cancelled when the connection is over.
    pub(super) const fn ended(&self) -> &CancellationToken {
        &self.ended
    }

    /// Opens a channel to `host` in the server; `originator` is who asked for it. A channel stays
    /// open until it is closed; dropping it does not do that. When this future is dropped, the
    /// channel is closed as soon as the server opens it.
    pub(super) async fn open(
        &self,
        host: &str,
        originator: SocketAddr,
    ) -> Result<Channel<Msg>, Box<russh::Error>> {
        let handle = Arc::clone(&self.handle);
        let (host, address) = (host.to_owned(), originator.ip().to_string());
        let port = originator.port().into();
        let opening = async move {
            handle
                .channel_open_direct_tcpip(host, TUNNEL_PORT, address, port)
                .await
        };
        Opening(Some(Box::pin(opening))).await.map_err(Box::new)
    }
}

type Opened = Result<Channel<Msg>, russh::Error>;

/// A channel that the server is asked to open, which cannot be taken back. Dropped before the
/// answer, it leaves behind a task that closes the channel once it is open.
struct Opening(Option<Pin<Box<dyn Future<Output = Opened> + Send>>>);

impl Future for Opening {
    type Output = Opened;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Opened> {
        let Some(opening) = &mut self.0 else {
            return Poll::Pending;
        };
        let opened = ready!(opening.as_mut().poll(cx));
        self.0 = None;
        Poll::Ready(opened)
    }
}

impl Drop for Opening {
    fn drop(&mut self) {
        let Some(opening) = self.0.take() else {
            return;
        };
        // Detached: it ends with the connection, which it does not keep open.
        tokio::spawn(async {
            if let Ok(channel) = opening.await {
                let _ = channel.close().await;
            }
        });
    }
}

fn config() -> client::Config {
    let mut config = client::Config::default();
    config.client_id = SshId::Standard(Cow::Borrowed(concat!(
        "SSH-2.0-GateKeeper_",
        env!("CARGO_PKG_VERSION")
    )));
    config.preferred = crypto::preferred();
    config.keepalive_interval = Some(KEEPALIVE_INTERVAL);
    config.keepalive_max = KEEPALIVE_MAX;
    config
}

/// Owned by russh's session task, so it is dropped when the connection is over.
struct Handler {
    fingerprint: Fingerprint,
    algorithms: Arc<OnceLock<Algorithms>>,
    _ended: DropGuard,
}

impl client::Handler for Handler {
    type Error = russh::Error;

    fn check_server_key(
        &mut self,
        presented: &PublicKeyOrCertificate,
    ) -> impl Future<Output = Result<bool, russh::Error>> {
        future::ready(Ok(match presented {
            PublicKeyOrCertificate::PublicKey { key, .. } => {
                crypto::fingerprint(key) == self.fingerprint
            }
            PublicKeyOrCertificate::Certificate(_) => false,
        }))
    }

    fn kex_done(
        &mut self,
        _shared_secret: Option<&[u8]>,
        names: &Names,
        _session: &mut client::Session,
    ) -> impl Future<Output = Result<(), russh::Error>> {
        // Both ends offer one choice only, so a later exchange negotiates the same names.
        self.algorithms.get_or_init(|| Algorithms {
            kex: names.kex.as_ref().to_owned(),
            host_key: names.key.to_string(),
            cipher: names.client_cipher.as_ref().to_owned(),
        });
        future::ready(Ok(()))
    }
}

/// The connection to the server. It makes up for two traits of russh's session task:
///
/// - It is detached, and ignores a dropped handle while a key exchange runs or the network takes
///   no data. So the socket ends it, by failing once `closed` is cancelled.
/// - It does not read while it writes. Two such ends that both send a lot wait for each other for
///   ever. So a write that has to wait takes in what the server sends, up to [`READ_AHEAD_MAX`].
///
/// It also ends a connection that takes no data for [`WRITE_TIMEOUT`]. russh's own inactivity
/// limit runs on while a large write makes progress, so it would end slow uploads.
struct Socket {
    stream: TcpStream,
    closed: Pin<Box<WaitForCancellationFutureOwned>>,
    read_ahead: BytesMut,
    /// Runs while a write waits.
    write_limit: Option<Pin<Box<Sleep>>>,
}

impl Socket {
    fn new(stream: TcpStream, closed: &CancellationToken) -> Self {
        Self {
            stream,
            closed: Box::pin(closed.clone().cancelled_owned()),
            read_ahead: BytesMut::new(),
            write_limit: None,
        }
    }

    fn is_closed(&mut self, cx: &mut Context<'_>) -> bool {
        self.closed.as_mut().poll(cx).is_ready()
    }

    /// Reads until there is nothing more, and wakes the task when there is.
    fn poll_read_ahead(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        loop {
            ready!(self.stream.poll_read_ready(cx))?;
            self.read_ahead.reserve(READ_AHEAD_STEP);
            match self.stream.try_read_buf(&mut self.read_ahead) {
                Ok(0) => return Poll::Ready(Ok(())),
                Ok(_) if self.read_ahead.len() > READ_AHEAD_MAX => {
                    return Poll::Ready(Err(io::Error::other("the server sends too much")));
                }
                Ok(_) => {}
                Err(error) if error.kind() == ErrorKind::WouldBlock => {}
                Err(error) => return Poll::Ready(Err(error)),
            }
        }
    }
}

impl AsyncRead for Socket {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.is_closed(cx) {
            return Poll::Ready(Ok(())); // end of file
        }
        if self.read_ahead.is_empty() {
            return Pin::new(&mut self.stream).poll_read(cx, buf);
        }
        let len = self.read_ahead.len().min(buf.remaining());
        buf.put_slice(&self.read_ahead.split_to(len));
        if self.read_ahead.is_empty() {
            self.read_ahead = BytesMut::new(); // gives the memory back
        }
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for Socket {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if self.is_closed(cx) {
            return Poll::Ready(Err(ErrorKind::BrokenPipe.into()));
        }
        let step = &buf[..buf.len().min(WRITE_STEP)];
        let written = Pin::new(&mut self.stream).poll_write(cx, step);
        if written.is_ready() {
            self.write_limit = None;
            return written;
        }
        let limit = self
            .write_limit
            .get_or_insert_with(|| Box::pin(sleep(WRITE_TIMEOUT)));
        if limit.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Err(ErrorKind::TimedOut.into()));
        }
        if let Poll::Ready(Err(error)) = self.poll_read_ahead(cx) {
            return Poll::Ready(Err(error));
        }
        Poll::Pending
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    /// Never fails: russh would report that error instead of why the session ended.
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let _ = ready!(Pin::new(&mut self.stream).poll_shutdown(cx));
        Poll::Ready(Ok(()))
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use tokio::{
        io::AsyncWriteExt as _,
        net::TcpListener,
        task::yield_now,
        time::{advance, pause},
    };

    use super::*;

    async fn socket_and_server() -> (Socket, TcpStream) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .expect("a free port");
        let addr = listener.local_addr().expect("bound");
        let (client, server) = tokio::join!(TcpStream::connect(addr), listener.accept());
        let socket = Socket::new(client.expect("connected"), &CancellationToken::new());
        (socket, server.expect("accepted").0)
    }

    /// As much as russh sends at once when several uploads fill their windows.
    static BATCH: [u8; 16 << 20] = [1; 16 << 20];

    /// Whether the network takes more data now.
    async fn write(socket: &mut Socket) -> io::Result<bool> {
        yield_now().await; // lets the network move without letting a paused clock run
        future::poll_fn(|cx| {
            Poll::Ready(match Pin::new(&mut *socket).poll_write(cx, &BATCH) {
                Poll::Ready(written) => written.map(|_| true),
                Poll::Pending => Ok(false),
            })
        })
        .await
    }

    async fn write_until_it_waits(socket: &mut Socket) {
        while write(socket).await.expect("the server is there") {}
    }

    /// How many bytes `server` had to read before `socket` took more.
    async fn read_until_it_writes(socket: &mut Socket, server: &TcpStream) -> usize {
        let mut buffer = vec![0; 65536];
        let mut taken = 0;
        while !write(socket).await.expect("progress was made") {
            taken += server.try_read(&mut buffer).unwrap_or(0); // empty for a moment is fine
        }
        taken
    }

    /// Why writing ends, with `pause` between the attempts. Needs a paused clock.
    async fn write_error(socket: &mut Socket, pause: Duration) -> io::Error {
        for _ in 0..100_000 {
            match write(socket).await {
                Ok(_) => advance(pause).await,
                Err(error) => return error,
            }
        }
        panic!("writing goes on");
    }

    #[tokio::test]
    async fn only_a_write_without_any_progress_times_out() {
        let (mut socket, server) = socket_and_server().await;
        pause();
        for round in 1..=3 {
            write_until_it_waits(&mut socket).await;
            advance(WRITE_TIMEOUT * 9 / 10).await;
            let taken = read_until_it_writes(&mut socket, &server).await;
            assert!(
                taken < 8 << 20,
                "round {round}: noticed after {taken} bytes"
            );
        }
        let error = write_error(&mut socket, WRITE_TIMEOUT * 11 / 10).await;
        assert_eq!(error.kind(), ErrorKind::TimedOut);
    }

    #[tokio::test]
    async fn a_waiting_write_reads_ahead_up_to_the_limit() {
        let (mut socket, mut server) = socket_and_server().await;
        write_until_it_waits(&mut socket).await;
        let sending = tokio::spawn(async move {
            server
                .write_all(&vec![2; READ_AHEAD_MAX])
                .await
                .expect("taken in");
            server
        });
        while socket.read_ahead.len() < READ_AHEAD_MAX {
            write(&mut socket).await.expect("below the limit");
        }
        let mut server = sending.await.expect("sent");
        server.write_all(&[2]).await.expect("sent");
        pause();
        let error = write_error(&mut socket, Duration::ZERO).await;
        assert_eq!(error.to_string(), "the server sends too much");
        assert!(socket.read_ahead.len() < READ_AHEAD_MAX + READ_AHEAD_STEP);
    }
}
