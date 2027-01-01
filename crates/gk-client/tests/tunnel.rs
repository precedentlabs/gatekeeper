//! The client against a small SSH server that offers the `gk-proto` profile only.

use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    time::Duration,
};

use gk_client::{
    ClientError,
    join::{NewProfile, join, look_up},
    keys::load_key,
    profile::{Profile, Profiles},
    session::Algorithms,
    tunnel::{Failure, Tunnel, TunnelState},
};
use gk_proto::{
    TUNNEL_HOST, TUNNEL_ZSTD_HOST, crypto,
    invite::{Invite, InviteFor},
    join::Person,
};
use harness::{
    LONGEST, Mode, OTHER, TestServer, channels_ended, connect, in_time, is_connected, is_failed,
    is_reconnecting, key_files, reached, read_all, request_other, send_more, skip, start,
    used_after_failure, used_at_once, used_while,
};
use socket2::{Domain, Socket, Type};
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::{TcpListener, TcpStream},
    time::{Instant, pause, resume, sleep, timeout},
};

const UNAVAILABLE: &str = "HTTP/1.1 503 Service Unavailable\r\n";

#[cfg(test)]
pub mod harness {
    use std::{
        fs, future, io,
        net::{Ipv4Addr, SocketAddr},
        pin::pin,
        sync::Arc,
        time::Duration,
    };

    use gk_client::{
        limits::LimitsWatch,
        profile::Profile,
        tunnel::{Tunnel, TunnelState},
    };
    use gk_proto::{
        JOIN_HOST, TUNNEL_HOST, TUNNEL_PORT, TUNNEL_ZSTD_HOST,
        compress::{SERVER_WINDOW_LOG, ZstdStream},
        crypto,
    };
    use parking_lot::Mutex;
    use russh::{
        Channel, ChannelStream, MethodKind, MethodSet, kex,
        keys::{PrivateKey, ssh_key::Fingerprint},
        server::{self, Auth, ChannelOpenHandle, Msg, Session, VerifiedPublicKey},
    };
    use tokio::{
        io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, WriteHalf, split},
        net::{TcpListener, TcpStream},
        sync::{Notify, watch},
        time::{advance, pause, resume, timeout},
    };

    /// What the server does. A change ends every open connection.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(super) enum Mode {
        /// Echoes on `gatekeeper-zstd:80` (and plain `gatekeeper:80`); answers on `join:80` with
        /// [`TestServer::answer`].
        Serve,
        /// Reads a little on `gatekeeper-zstd:80` (or plain `gatekeeper:80`), then answers with
        /// [`EARLY_ANSWER`] and closes.
        AnswerEarly,
        /// Answers each request on plain `gatekeeper:80` (or `gatekeeper-zstd:80`) with
        /// [`TestServer::answer`]; never if that is empty. Each [`TestServer::release`] sends what
        /// it is then on the same channel; if it is empty, the answer ends.
        Answer,
        /// Logs in, then refuses every channel.
        RefuseChannels,
        /// Logs in, then does nothing more from the first channel open until
        /// [`TestServer::release`]. Refuses the later ones.
        HoldChannelOpen,
        /// Set at the start only: offers a key exchange that the client does not.
        ForeignKeyExchange,
        RejectLogin,
        /// The connection breaks when the login arrives.
        BreakLogin,
        /// Closes new connections at once.
        Down,
        /// Never finishes the key exchange.
        Stall,
    }

    pub(super) const EARLY_ANSWER: &str = "HTTP/1.1 413 Payload Too Large\r\n\r\n";

    #[derive(Default)]
    pub(super) struct Seen {
        pub(super) connections: usize,
        /// SSH user names of the logins.
        pub(super) logins: Vec<String>,
        pub(super) join_request: String,
        /// The first lines of the requests to `gatekeeper:80` or `gatekeeper-zstd:80` in
        /// [`Mode::Answer`].
        pub(super) requests: Vec<String>,
        /// Target hosts of accepted `direct-tcpip` channels.
        pub(super) hosts: Vec<String>,
    }

    pub(super) struct TestServer {
        pub(super) addr: SocketAddr,
        pub(super) fingerprint: Fingerprint,
        pub(super) mode: watch::Sender<Mode>,
        pub(super) seen: Arc<Mutex<Seen>>,
        pub(super) answer: Arc<Mutex<String>>,
        /// How many connections `Stall`, `HoldChannelOpen` and `Answer` without one hold now.
        pub(super) stalled: watch::Receiver<usize>,
        pub(super) release: Arc<Notify>,
        /// Changes when the server has sent what a `release` in [`Mode::Answer`] asked for.
        pub(super) released: watch::Receiver<()>,
        /// How many channels to `gatekeeper:80` or `gatekeeper-zstd:80` have ended.
        pub(super) ended_channels: watch::Receiver<usize>,
        pub(super) open_connections: watch::Receiver<usize>,
    }

    impl TestServer {
        pub(super) async fn start(mode: Mode) -> Self {
            let host_key = crypto::generate_key().expect("a host key");
            let fingerprint = crypto::fingerprint(host_key.public_key());
            let mut config = server::Config::default();
            config.preferred = crypto::preferred();
            if mode == Mode::ForeignKeyExchange {
                config.preferred.kex = vec![kex::CURVE25519].into();
            }
            config.methods = MethodSet::from(&[MethodKind::PublicKey][..]);
            config.auth_rejection_time = Duration::ZERO;
            config.keys = vec![host_key];

            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
                .await
                .expect("a free port");
            let addr = listener.local_addr().expect("bound");
            let (mode, mode_changes) = watch::channel(mode);
            let (stalling, stalled) = watch::channel(0);
            let (releases, released) = watch::channel(());
            let (channel_ends, ended_channels) = watch::channel(0);
            let (open, open_connections) = watch::channel(0);
            let seen = Arc::default();
            let answer = Arc::default();
            let release = Arc::default();
            let handler = Handler {
                seen: Arc::clone(&seen),
                answer: Arc::clone(&answer),
                mode: mode_changes,
                stalling,
                release: Arc::clone(&release),
                releases,
                has_held: false,
                channel_ends,
            };
            // Ends with the runtime of the test.
            tokio::spawn(accept_all(listener, Arc::new(config), handler, open));
            Self {
                addr,
                fingerprint,
                mode,
                seen,
                answer,
                stalled,
                release,
                released,
                ended_channels,
                open_connections,
            }
        }

        pub(super) fn profile(&self) -> Profile {
            Profile {
                id: "test".to_owned(),
                name: "Test".to_owned(),
                server_host: self.addr.ip().to_string(),
                server_port: self.addr.port(),
                host_fingerprint: self.fingerprint,
                username: "alice".to_owned(),
                key_path: "unused".into(),
                bind_addr: Ipv4Addr::LOCALHOST.into(),
                bind_port: 0,
                is_admin: false,
                connect_on_start: false,
            }
        }
    }

    async fn accept_all(
        listener: TcpListener,
        config: Arc<server::Config>,
        handler: Handler,
        open: watch::Sender<usize>,
    ) {
        loop {
            let (stream, _) = listener.accept().await.expect("accepted");
            handler.seen.lock().connections += 1;
            let mut mode = handler.mode.clone();
            mode.mark_unchanged();
            let serving = serve(Arc::clone(&config), stream, handler.clone());
            let open = open.clone();
            open.send_modify(|count| *count += 1);
            tokio::spawn(async move {
                tokio::select! {
                    () = serving => {}
                    _ = mode.changed() => {}
                }
                open.send_modify(|count| *count -= 1);
            });
        }
    }

    async fn serve(config: Arc<server::Config>, mut stream: TcpStream, handler: Handler) {
        let mode = *handler.mode.borrow();
        match mode {
            Mode::Down => {}
            Mode::Stall => {
                stream.write_all(b"SSH-2.0-Stall\r\n").await.expect("sent");
                // The client's version line is far shorter than its first key exchange packet.
                let mut start = [0; 200];
                stream.read_exact(&mut start).await.expect("a KEXINIT");
                handler.stalling.send_modify(|count| *count += 1);
                // Any end of the connection counts.
                let _ = stream.read_to_end(&mut Vec::new()).await;
                handler.stalling.send_modify(|count| *count -= 1);
            }
            _ => {
                if let Ok((_handle, session)) = server::start_stream(config, stream, handler).await
                {
                    // A client that leaves is no error here.
                    let _ = Box::pin(session).await;
                }
            }
        }
    }

    #[derive(Clone)]
    struct Handler {
        mode: watch::Receiver<Mode>,
        seen: Arc<Mutex<Seen>>,
        answer: Arc<Mutex<String>>,
        stalling: watch::Sender<usize>,
        release: Arc<Notify>,
        releases: watch::Sender<()>,
        has_held: bool,
        channel_ends: watch::Sender<usize>,
    }

    impl server::Handler for Handler {
        type Error = russh::Error;

        fn auth_publickey(
            &mut self,
            user: &str,
            _key: VerifiedPublicKey<'_>,
        ) -> impl Future<Output = Result<Auth, russh::Error>> {
            self.seen.lock().logins.push(user.to_owned());
            let mode = *self.mode.borrow();
            future::ready(match mode {
                Mode::BreakLogin => Err(russh::Error::Disconnect),
                Mode::RejectLogin => Ok(Auth::reject()),
                _ => Ok(Auth::Accept),
            })
        }

        async fn channel_open_direct_tcpip(
            &mut self,
            channel: Channel<Msg>,
            host: &str,
            port: u32,
            _originator_address: &str,
            _originator_port: u32,
            reply: ChannelOpenHandle,
            _session: &mut Session,
        ) -> Result<(), russh::Error> {
            let mode = *self.mode.borrow();
            if mode == Mode::RefuseChannels || self.has_held {
                return Ok(());
            }
            if mode == Mode::HoldChannelOpen {
                self.has_held = true;
                self.stalling.send_modify(|count| *count += 1);
                self.release.notified().await;
                self.stalling.send_modify(|count| *count -= 1);
            }
            match (host, port) {
                (TUNNEL_HOST, TUNNEL_PORT) => {
                    self.seen.lock().hosts.push(host.to_owned());
                    reply.accept().await;
                    tokio::spawn(self.clone().serve_channel(channel.into_stream(), mode));
                }
                (TUNNEL_ZSTD_HOST, TUNNEL_PORT) => {
                    self.seen.lock().hosts.push(host.to_owned());
                    reply.accept().await;
                    let stream = ZstdStream::new(channel.into_stream(), SERVER_WINDOW_LOG)
                        .expect("zstd stream");
                    tokio::spawn(self.clone().serve_channel(stream, mode));
                }
                (JOIN_HOST, TUNNEL_PORT) => {
                    self.seen.lock().hosts.push(host.to_owned());
                    reply.accept().await;
                    let answer = self.answer.lock().clone();
                    let seen = Arc::clone(&self.seen);
                    tokio::spawn(answer_join(channel.into_stream(), answer, seen));
                }
                _ => {} // refused by dropping `reply`
            }
            Ok(())
        }
    }

    impl Handler {
        async fn serve_channel<S: AsyncRead + AsyncWrite + Unpin>(self, channel: S, mode: Mode) {
            match mode {
                Mode::AnswerEarly => Box::pin(answer_early(channel)).await,
                Mode::Answer => self.answer_request(channel).await,
                _ => echo(channel).await,
            }
            self.channel_ends.send_modify(|count| *count += 1);
        }

        /// Returns once the client has closed the channel.
        async fn answer_request<S: AsyncRead + AsyncWrite + Unpin>(&self, mut channel: S) {
            let mut request = String::new();
            while !request.ends_with("\r\n\r\n") {
                let next = channel.read_u8().await.expect("a whole head");
                request.push(next.into());
            }
            let line = request.lines().next().unwrap_or_default().to_owned();
            self.seen.lock().requests.push(line);
            let answer = self.answer.lock().clone();
            let is_held = usize::from(answer.is_empty());
            if is_held == 0 {
                channel.write_all(answer.as_bytes()).await.expect("sent");
                channel.flush().await.expect("flushed");
            }
            self.stalling.send_modify(|count| *count += is_held);
            let (mut requests, answers) = split(channel);
            let mut rest = Vec::new();
            // An end of the connection counts too.
            let mut closed = pin!(requests.read_to_end(&mut rest));
            tokio::select! {
                _ = &mut closed => {}
                () = answer_more(answers, self), if is_held == 0 => {
                    let _ = closed.await;
                }
            }
            self.stalling.send_modify(|count| *count -= is_held);
        }
    }

    /// Sends the answer as it is at each `release`, up to an empty one, which ends it.
    async fn answer_more<S: AsyncRead + AsyncWrite + Unpin>(
        mut channel: WriteHalf<S>,
        handler: &Handler,
    ) {
        loop {
            handler.release.notified().await;
            let more = handler.answer.lock().clone();
            if more.is_empty() {
                break;
            }
            channel.write_all(more.as_bytes()).await.expect("sent");
            channel.flush().await.expect("flushed");
            handler.releases.send_replace(());
        }
        channel.shutdown().await.expect("sent");
        handler.releases.send_replace(());
    }

    /// Echoes until the end of the input, then still says goodbye.
    async fn echo<S: AsyncRead + AsyncWrite + Unpin>(mut channel: S) {
        let mut buffer = vec![0; 8192];
        loop {
            let read = channel.read(&mut buffer).await.expect("readable");
            if read == 0 {
                break;
            }
            channel.write_all(&buffer[..read]).await.expect("sent");
            channel.flush().await.expect("flushed");
        }
        channel.write_all(b"goodbye").await.expect("sent");
        channel.shutdown().await.expect("sent");
    }

    async fn answer_early<S: AsyncRead + AsyncWrite + Unpin>(mut channel: S) {
        let read = channel.read(&mut [0; 8192]).await.expect("readable");
        assert_ne!(read, 0);
        let answer = EARLY_ANSWER.as_bytes();
        channel.write_all(answer).await.expect("sent");
        channel.shutdown().await.expect("sent");
    }

    async fn answer_join(mut channel: ChannelStream<Msg>, answer: String, seen: Arc<Mutex<Seen>>) {
        let mut request = String::new();
        while !request.ends_with('}') {
            let mut buffer = [0; 1024];
            let read = channel.read(&mut buffer).await.expect("readable");
            assert_ne!(read, 0, "the request is incomplete: {request}");
            request.push_str(std::str::from_utf8(&buffer[..read]).expect("UTF-8"));
        }
        seen.lock().join_request = request;
        channel.write_all(answer.as_bytes()).await.expect("sent");
        channel.shutdown().await.expect("sent");
    }

    pub(super) fn start(profile: Profile) -> Tunnel {
        Tunnel::start(profile, new_key())
    }

    fn new_key() -> Arc<PrivateKey> {
        Arc::new(crypto::generate_key().expect("a key"))
    }

    pub(super) async fn in_time<F: Future>(what: &str, future: F) -> F::Output {
        timeout(Duration::from_secs(20), future)
            .await
            .unwrap_or_else(|_| panic!("too late: {what}"))
    }

    /// Lets `time` pass at once.
    pub(super) async fn skip(time: Duration) {
        pause();
        advance(time).await;
        resume();
    }

    /// Waits until the tunnel is in a state that `is_expected`.
    pub(super) async fn reached(
        tunnel: &Tunnel,
        what: &str,
        is_expected: fn(&TunnelState) -> bool,
    ) -> TunnelState {
        in_time(what, tunnel.state().wait_for(is_expected))
            .await
            .expect("the tunnel is alive")
            .clone()
    }

    pub(super) async fn connect(tunnel: &Tunnel) -> TcpStream {
        TcpStream::connect(tunnel.local_addr().expect("bound"))
            .await
            .expect("the listener is open")
    }

    pub(super) async fn read_all(stream: &mut TcpStream) -> String {
        let mut text = String::new();
        in_time("the end of the stream", stream.read_to_string(&mut text))
            .await
            .expect("readable");
        text
    }

    /// Waits until the client has closed `count` channels in all.
    pub(super) async fn channels_ended(server: &mut TestServer, count: usize) {
        let ended = server.ended_channels.wait_for(|ended| *ended == count);
        let ended = in_time(&format!("the end of channel {count}"), ended).await;
        ended.expect("the server runs");
    }

    /// Sends more on the open stream, in a message of its own; an empty text ends it.
    pub(super) async fn send_more(server: &mut TestServer, text: String) {
        server.released.mark_unchanged();
        *server.answer.lock() = text;
        server.release.notify_one();
        let sent = in_time("more of the answer", server.released.changed()).await;
        sent.expect("the server runs");
    }

    pub(super) const OTHER: &str = "GET /other HTTP/1.1";

    /// The longest pause of [`LimitsWatch`].
    pub(super) const LONGEST: Duration = Duration::from_secs(30);

    /// What `limits` says within a time that none of the long pauses fits in.
    pub(super) async fn used_at_once(limits: &mut LimitsWatch) -> u64 {
        let next = timeout(Duration::from_secs(10), limits.next()).await;
        next.expect("at once").expect("the tunnel runs")[0].used
    }

    /// What `limits` says while `meanwhile` lets time pass.
    pub(super) async fn used_while(
        limits: &mut LimitsWatch,
        meanwhile: impl Future<Output = ()>,
    ) -> u64 {
        // The time that is skipped counts too.
        let next = timeout(4 * LONGEST, limits.next());
        let (next, ()) = tokio::join!(next, meanwhile);
        next.expect("in time").expect("the tunnel runs")[0].used
    }

    /// What `limits` says when the channels after number `ended` of the stream that is open now get
    /// `answers`, one after the other. Each pause passes at once.
    pub(super) async fn used_after_failure(
        server: &mut TestServer,
        limits: &mut LimitsWatch,
        ended: usize,
        answers: Vec<String>,
    ) -> u64 {
        let retries = async {
            for (ended, answer) in (ended..).zip(answers) {
                channels_ended(server, ended).await;
                *server.answer.lock() = answer;
                skip(LONGEST).await;
            }
        };
        used_while(limits, retries).await
    }

    /// Sends [`OTHER`] on a local connection and reads the start of its answer.
    pub(super) async fn request_other(tunnel: &Tunnel) {
        let mut local = connect(tunnel).await;
        let request = format!("{OTHER}\r\n\r\n");
        local.write_all(request.as_bytes()).await.expect("sent");
        in_time("an answer", local.read_u8())
            .await
            .expect("an answer");
    }

    pub(super) const fn is_connected(state: &TunnelState) -> bool {
        matches!(state, TunnelState::Connected)
    }

    pub(super) const fn is_reconnecting(state: &TunnelState) -> bool {
        matches!(state, TunnelState::Reconnecting { .. })
    }

    pub(super) const fn is_failed(state: &TunnelState) -> bool {
        matches!(state, TunnelState::Failed { .. })
    }

    /// How many keys a join left in `dir`.
    #[expect(
        clippy::disallowed_methods,
        reason = "a test helper: lists a small folder on the test's own runtime"
    )]
    pub(super) fn key_files(dir: &tempfile::TempDir) -> usize {
        match fs::read_dir(dir.path().join("keys")) {
            Ok(entries) => entries.count(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => 0,
            Err(error) => panic!("{error}"),
        }
    }
}

#[tokio::test]
async fn carries_bytes_both_ways_and_frees_the_port_on_stop() {
    let server = TestServer::start(Mode::Serve).await;
    let tunnel = start(server.profile());
    reached(&tunnel, "connected", is_connected).await;
    assert_eq!(
        tunnel.algorithms(),
        Some(Algorithms {
            kex: "mlkem1024nistp384-sha384".to_owned(),
            host_key: "ssh-mldsa87-p384".to_owned(),
            cipher: "aes256-gcm@openssh.com".to_owned(),
        })
    );
    assert_eq!(server.seen.lock().logins, ["alice"]);

    // More than a channel window and the network buffers hold, with both ends sending at once.
    let sent: Vec<u8> = (0..5_000_000_u32).map(|n| n.to_le_bytes()[0]).collect();
    let (mut from_tunnel, mut to_tunnel) = connect(&tunnel).await.into_split();
    let mut echoed = vec![0; sent.len()];
    let (written, read) = in_time("the echo", async {
        tokio::join!(
            to_tunnel.write_all(&sent),
            from_tunnel.read_exact(&mut echoed)
        )
    })
    .await;
    written.expect("sent");
    read.expect("echoed");
    assert!(echoed == sent, "the bytes came back changed");
    to_tunnel.shutdown().await.expect("half closed");
    let mut rest = Vec::new();
    in_time("the goodbye", from_tunnel.read_to_end(&mut rest))
        .await
        .expect("readable");
    assert_eq!(rest, b"goodbye", "sent after our half was closed");

    let addr = tunnel.local_addr().expect("bound");
    let state = tunnel.state();
    tunnel.stop().await;
    assert_eq!(*state.borrow(), TunnelState::Disconnected);
    TcpListener::bind(addr).await.expect("the port is free");
}

#[tokio::test]
async fn keeps_a_connection_open_across_multiple_turns() {
    let server = TestServer::start(Mode::Serve).await;
    let tunnel = start(server.profile());
    let mut local = connect(&tunnel).await;

    let turn1 = b"POST /first HTTP/1.1\r\ncontent-length: 5\r\n\r\nturn1";
    let body2 = "x".repeat(20_000);
    let turn2 = format!(
        "POST /second HTTP/1.1\r\ncontent-length: {}\r\n\r\n{body2}",
        body2.len()
    );
    for (case, payload) in [("turn 1", turn1.as_slice()), ("turn 2", turn2.as_bytes())] {
        in_time(case, local.write_all(payload)).await.expect("sent");
        let mut echoed = vec![0; payload.len()];
        in_time(case, local.read_exact(&mut echoed))
            .await
            .expect("echoed");
        assert_eq!(echoed, payload, "{case}");
    }

    local.shutdown().await.expect("half closed");
    assert_eq!(read_all(&mut local).await, "goodbye");
    assert_eq!(server.seen.lock().hosts, [TUNNEL_ZSTD_HOST]);
    tunnel.stop().await;
}

#[tokio::test]
async fn an_answer_in_the_middle_of_an_upload_is_readable() {
    let server = TestServer::start(Mode::AnswerEarly).await;
    let tunnel = start(server.profile());
    let mut local = connect(&tunnel).await;
    // Far more than a channel window and the network buffers hold, in pieces because Windows
    // takes a single write of any size.
    let piece = vec![1; 65536];
    for _ in 0..512 {
        in_time("the upload", local.write_all(&piece))
            .await
            .expect("taken in");
    }
    assert_eq!(read_all(&mut local).await, harness::EARLY_ANSWER);
    assert!(is_connected(&tunnel.state().borrow()));
}

#[tokio::test]
async fn at_most_255_local_connections_are_served_at_once() {
    async fn echoes(local: &mut TcpStream) {
        local.write_all(b"x").await.expect("sent");
        let echoed = in_time("the echo", local.read_u8()).await;
        assert_eq!(echoed.expect("readable"), b'x');
    }

    let server = TestServer::start(Mode::Serve).await;
    let tunnel = start(server.profile());
    let mut served = Vec::with_capacity(255);
    for _ in 0..255 {
        let mut local = connect(&tunnel).await;
        echoes(&mut local).await;
        served.push(local);
    }
    let mut waiting = connect(&tunnel).await;
    waiting.write_all(b"y").await.expect("queued");
    let early = timeout(Duration::from_millis(300), waiting.read_u8()).await;
    assert!(early.is_err(), "served as number 256: {early:?}");
    let mut done = served.pop().expect("255 of them");
    done.shutdown().await.expect("half closed");
    assert_eq!(read_all(&mut done).await, "goodbye");
    let echoed = in_time("the echo", waiting.read_u8()).await;
    assert_eq!(echoed.expect("readable"), b'y');
}

#[tokio::test]
async fn a_channel_that_opens_too_late_is_closed() {
    let mut server = TestServer::start(Mode::HoldChannelOpen).await;
    let tunnel = start(server.profile());
    let mut local = connect(&tunnel).await;
    in_time(
        "the channel open",
        server.stalled.wait_for(|count| *count == 1),
    )
    .await
    .expect("the server runs");
    skip(Duration::from_secs(31)).await;
    local.shutdown().await.expect("half closed");
    let reply = read_all(&mut local).await;
    assert!(reply.starts_with(UNAVAILABLE), "{reply}");
    server.release.notify_one();
    in_time(
        "the end of the channel",
        server.ended_channels.wait_for(|count| *count == 1),
    )
    .await
    .expect("the server runs");
    assert!(is_connected(&tunnel.state().borrow()));
}

#[tokio::test]
async fn a_server_that_goes_silent_is_noticed() {
    let mut server = TestServer::start(Mode::HoldChannelOpen).await;
    let tunnel = start(server.profile());
    let _local = connect(&tunnel).await;
    in_time("the silence", server.stalled.wait_for(|count| *count == 1))
        .await
        .expect("the server runs");
    pause();
    let silent_since = Instant::now();
    let mut state = tunnel.state();
    timeout(Duration::from_secs(100), state.wait_for(is_reconnecting))
        .await
        .expect("noticed")
        .expect("the tunnel is alive");
    let seconds = silent_since.elapsed().as_secs();
    assert!((40..=46).contains(&seconds), "{seconds} s");
}

#[tokio::test]
async fn a_refusal_that_would_repeat_is_final() {
    let server = TestServer::start(Mode::RejectLogin).await;
    let foreign = TestServer::start(Mode::ForeignKeyExchange).await;
    let other_key = crypto::generate_key().expect("a key");
    let wrong_host = Profile {
        host_fingerprint: crypto::fingerprint(other_key.public_key()),
        ..server.profile()
    };
    for (profile, error, cause, logins) in [
        (
            wrong_host,
            ClientError::HostKeyMismatch,
            Failure::HostKeyChanged,
            0,
        ),
        (
            foreign.profile(),
            ClientError::NoCommonAlgorithm,
            Failure::WrongServer,
            0,
        ),
        (
            server.profile(),
            ClientError::LoginRejected,
            Failure::LoginRejected,
            1,
        ),
    ] {
        let case = &format!("{cause:?}");
        let tunnel = start(profile);
        let failed = reached(&tunnel, case, is_failed).await;
        let reason = error.to_string();
        assert_eq!(failed, TunnelState::Failed { cause, reason }, "{case}");
        let addr = tunnel.local_addr().expect("bound");
        assert!(TcpStream::connect(addr).await.is_err(), "{case}: closed");
        assert_eq!(server.seen.lock().logins.len(), logins, "{case}");
    }
    assert_eq!(server.seen.lock().connections, 2, "one attempt each");
    assert_eq!(foreign.seen.lock().connections, 1, "one attempt");
}

#[tokio::test]
async fn reconnects_with_the_listener_open() {
    let server = TestServer::start(Mode::BreakLogin).await;
    let tunnel = start(server.profile());
    let state = reached(&tunnel, "lost during login", is_reconnecting).await;
    assert!(matches!(
        state,
        TunnelState::Reconnecting { attempt: 1, .. }
    ));
    assert_eq!(server.seen.lock().logins.len(), 1);
    assert_eq!(tunnel.algorithms(), None);
    server.mode.send_replace(Mode::Serve);
    reached(&tunnel, "connected", is_connected).await;

    server.mode.send_replace(Mode::Down);
    let state = reached(&tunnel, "lost while connected", is_reconnecting).await;
    assert!(
        matches!(state, TunnelState::Reconnecting { attempt: 2, .. }),
        "a short session does not start the count again: {state:?}"
    );
    let mut waiting = connect(&tunnel).await;
    waiting.write_all(b"hello, ").await.expect("sent");
    waiting.shutdown().await.expect("half closed");
    server.mode.send_replace(Mode::Serve);
    assert_eq!(read_all(&mut waiting).await, "hello, goodbye");

    skip(Duration::from_secs(30)).await;
    server.mode.send_replace(Mode::Down);
    let state = reached(&tunnel, "lost after a while", is_reconnecting).await;
    assert!(
        matches!(state, TunnelState::Reconnecting { attempt: 1, .. }),
        "a lasting session starts the count again: {state:?}"
    );
    tunnel.stop().await;
}

#[tokio::test]
async fn a_refused_channel_or_a_failed_tunnel_answers_503_at_once() {
    let server = TestServer::start(Mode::RefuseChannels).await;
    let tunnel = start(server.profile());
    reached(&tunnel, "connected", is_connected).await;
    let mut refused = connect(&tunnel).await;
    refused
        .write_all(b"GET / HTTP/1.1\r\n\r\n")
        .await
        .expect("sent");
    refused.shutdown().await.expect("half closed");
    let reply = read_all(&mut refused).await;
    assert!(reply.starts_with(UNAVAILABLE), "refused: {reply}");

    server.mode.send_replace(Mode::Down);
    reached(&tunnel, "lost", is_reconnecting).await;
    let mut waiting = connect(&tunnel).await;
    server.mode.send_replace(Mode::RejectLogin);
    let reply = read_all(&mut waiting).await;
    assert!(reply.starts_with(UNAVAILABLE), "failed: {reply}");
    reached(&tunnel, "failed", is_failed).await;
}

#[tokio::test(start_paused = true)]
async fn waits_30_seconds_for_a_server_that_never_answers() {
    let server = TestServer::start(Mode::Stall).await;
    let tunnel = start(server.profile());
    let mut waiting = connect(&tunnel).await;
    waiting
        .write_all(b"GET / HTTP/1.1\r\n\r\n")
        .await
        .expect("sent");
    let sent_at = Instant::now();
    let mut reply = String::new();
    waiting.read_to_string(&mut reply).await.expect("readable");
    assert!(sent_at.elapsed().as_secs() >= 29, "{:?}", sent_at.elapsed());
    let (head, body) = reply.split_once("\r\n\r\n").expect("a complete head");
    assert!(head.starts_with(UNAVAILABLE), "{head}");
    assert!(
        head.contains(&format!("content-length: {}\r\n", body.len())),
        "{head}"
    );
    assert!(is_reconnecting(&tunnel.state().borrow()), "login timed out");
}

#[tokio::test]
async fn stop_ends_a_connection_in_its_key_exchange() {
    let mut server = TestServer::start(Mode::Stall).await;
    let tunnel = start(server.profile());
    in_time(
        "a key exchange",
        server.stalled.wait_for(|count| *count == 1),
    )
    .await
    .expect("the server runs");
    tunnel.stop().await;
    in_time("the end", server.stalled.wait_for(|count| *count == 0))
        .await
        .expect("the server runs");
}

#[tokio::test]
async fn an_occupied_port_is_named() {
    let server = TestServer::start(Mode::Serve).await;
    let (v4, v6) = (Ipv4Addr::LOCALHOST.into(), Ipv6Addr::LOCALHOST.into());
    let all_v4 = Ipv4Addr::UNSPECIFIED.into();
    let all_v6: IpAddr = Ipv6Addr::UNSPECIFIED.into();
    for (case, holder, only_v6, bind_addr, is_free) in [
        ("the same address", v4, true, v4, false),
        ("all IPv4 addresses", all_v4, true, v4, false),
        ("all addresses", all_v6, false, v4, false),
        ("all IPv6 addresses", all_v6, true, v6, false),
        ("all addresses, for IPv6", all_v6, false, v6, false),
        ("another address", v6, true, v4, true),
        ("all IPv6 addresses, for IPv4", all_v6, true, v4, true),
    ] {
        let holder = SocketAddr::new(holder, 0);
        let occupied = Socket::new(Domain::for_address(holder), Type::STREAM, None);
        let occupied = occupied.expect("a socket");
        if holder.is_ipv6() {
            occupied.set_only_v6(only_v6).expect("set");
        }
        occupied.bind(&holder.into()).expect("a free port");
        occupied.listen(1).expect("listening");
        let addr = occupied.local_addr().expect("bound").as_socket();
        let port = addr.expect("an IP address").port();
        let tunnel = start(Profile {
            bind_addr,
            bind_port: port,
            ..server.profile()
        });
        if is_free {
            let expected = SocketAddr::new(bind_addr, port);
            assert_eq!(tunnel.local_addr(), Some(expected), "{case}");
            continue;
        }
        let reason = format!("Port {port} is already in use");
        let cause = Failure::PortInUse;
        let failed = TunnelState::Failed { cause, reason };
        assert_eq!(*tunnel.state().borrow(), failed, "{case}");
        assert_eq!(tunnel.local_addr(), None, "{case}");
        assert_eq!(server.seen.lock().connections, 0, "{case}");
    }
}

fn invite(server: &TestServer, is_admin: bool) -> Invite {
    Invite {
        host: server.addr.ip().to_string(),
        port: server.addr.port(),
        fingerprint: server.fingerprint,
        tenant: "acme".to_owned(),
        code: [7; 32],
        kind: InviteFor::Person {
            username: "alice".to_owned(),
            is_admin,
        },
    }
}

fn new_profile(dir: &tempfile::TempDir) -> NewProfile<'_> {
    NewProfile {
        dir: dir.path(),
        name: "Work",
        key_name: "laptop",
        bind_addr: Ipv4Addr::LOCALHOST.into(),
        bind_port: 8080,
    }
}

fn answer(status: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    )
}

#[tokio::test]
async fn join_registers_a_key_that_then_connects() {
    let server = TestServer::start(Mode::Serve).await;
    let dir = tempfile::tempdir().expect("temp dir");
    for (is_admin, passphrase) in [(false, None), (true, Some("secret"))] {
        *server.answer.lock() = answer(
            "200 OK",
            &format!(r#"{{"login":"acme/alice","is_admin":{is_admin}}}"#),
        );
        let invite = invite(&server, is_admin);
        let profile = join(&invite, new_profile(&dir), None, passphrase)
            .await
            .expect("joined");
        assert_eq!(
            server.seen.lock().logins.last().map(String::as_str),
            Some("join")
        );
        let request = std::mem::take(&mut server.seen.lock().join_request);
        assert!(request.starts_with("POST /join HTTP/1.1\r\n"), "{request}");
        assert!(request.contains("\r\nhost: localhost\r\n"), "{request}");
        let code = ["7"; 32].join(",");
        let body =
            format!(r#"{{"tenant":"acme","code":[{code}],"key_name":"laptop","person":null}}"#);
        assert!(request.ends_with(&body), "{request}");
        assert_eq!(profile.username, "acme/alice");
        assert_eq!(profile.host_fingerprint, server.fingerprint);
        assert_eq!(profile.server_port, server.addr.port());
        assert_eq!(profile.is_admin, is_admin);

        let mut profiles = Profiles::open(dir.path()).expect("readable");
        profiles.save(profile.clone()).expect("saved");
        if is_admin {
            let missing = load_key(&profile, None).err();
            assert!(matches!(missing, Some(ClientError::PassphraseRequired)));
            let wrong = load_key(&profile, Some("wrong")).err();
            assert!(matches!(wrong, Some(ClientError::WrongPassphrase)));
        }
        let key = load_key(&profile, passphrase).expect("the right passphrase");
        let tunnel = Tunnel::start(
            Profile {
                bind_port: 0,
                ..profile
            },
            key,
        );
        reached(&tunnel, "connected", is_connected).await;
        tunnel.stop().await;
    }
}

#[tokio::test]
async fn a_failed_join_leaves_no_key() {
    let server = TestServer::start(Mode::Serve).await;
    let dir = tempfile::tempdir().expect("temp dir");

    for passphrase in [None, Some("")] {
        let refused = join(&invite(&server, true), new_profile(&dir), None, passphrase).await;
        assert!(matches!(refused, Err(ClientError::PassphraseRequired)));
    }
    let mut seat = invite(&server, false);
    seat.kind = InviteFor::Seat;
    let refused = join(&seat, new_profile(&dir), None, None).await;
    assert!(matches!(refused, Err(ClientError::PersonRequired)));
    assert_eq!(
        server.seen.lock().connections,
        0,
        "admin without passphrase, seat without a person"
    );

    let mut wrong_host = invite(&server, false);
    let other_key = crypto::generate_key().expect("a key");
    wrong_host.fingerprint = crypto::fingerprint(other_key.public_key());
    let refused = join(&wrong_host, new_profile(&dir), None, None).await;
    assert!(matches!(refused, Err(ClientError::HostKeyMismatch)));
    assert!(server.seen.lock().logins.is_empty(), "nothing was sent");
    assert_eq!(key_files(&dir), 0, "wrong host key");

    *server.answer.lock() = answer(
        "400 Bad Request",
        r#"{"error":{"message":"Ask for a new invite","type":"invalid_request_error","param":null,"code":"invalid_invite"}}"#,
    );
    let refused = join(&invite(&server, false), new_profile(&dir), None, None).await;
    assert!(
        matches!(&refused, Err(ClientError::Refused { code, message })
            if code == "invalid_invite" && message == "Ask for a new invite"),
        "{:?}",
        refused.err()
    );
    assert_eq!(key_files(&dir), 0, "refused invite");

    for (case, reply) in [
        ("success without a body", answer("200 OK", "")),
        ("an error without a code", answer("502 Bad Gateway", "oops")),
        ("too long", answer("200 OK", &" ".repeat(70_000))),
        (
            "another user",
            answer("200 OK", r#"{"login":"acme/bob","is_admin":false}"#),
        ),
        (
            "another tenant",
            answer("200 OK", r#"{"login":"other/alice","is_admin":false}"#),
        ),
        (
            "an admin key without a passphrase",
            answer("200 OK", r#"{"login":"acme/alice","is_admin":true}"#),
        ),
        (
            "a text that a terminal would obey",
            answer(
                "400 Bad Request",
                r#"{"error":{"message":"a\u001b[2Jb","code":"invalid_invite"}}"#,
            ),
        ),
    ] {
        *server.answer.lock() = reply;
        let refused = join(&invite(&server, false), new_profile(&dir), None, None).await;
        assert!(matches!(refused, Err(ClientError::MaybeJoined)), "{case}");
        assert_eq!(key_files(&dir), 0, "{case}");
    }
}

/// Gives the server a place once it has turned a client away.
async fn make_room(server: &TestServer) {
    while server.seen.lock().connections < 2 {
        sleep(Duration::from_millis(5)).await;
    }
    server.mode.send_replace(Mode::Serve);
}

#[tokio::test]
async fn a_join_waits_for_a_place_at_the_server_and_is_sent_once() {
    let dir = tempfile::tempdir().expect("temp dir");
    for full in [Mode::Down, Mode::BreakLogin] {
        let server = TestServer::start(full).await;
        let mut seat = invite(&server, false);
        seat.kind = InviteFor::Seat;
        let person = Person {
            first_name: "Carol".to_owned(),
            last_name: "Jones".to_owned(),
            username: "carol".to_owned(),
        };
        let join = || Box::pin(join(&seat, new_profile(&dir), Some(person.clone()), None));
        *server.answer.lock() = answer("200 OK", r#"{"login":"acme/carol","is_admin":false}"#);
        let both = async { tokio::join!(join(), make_room(&server)) };
        let (joined, ()) = in_time("a place", both).await;
        let profile = joined.expect("joined");
        assert_eq!(profile.username, "acme/carol", "{full:?}");
        let request = std::mem::take(&mut server.seen.lock().join_request);
        let sent = r#""person":{"first_name":"Carol","last_name":"Jones","username":"carol"}}"#;
        assert!(request.ends_with(sent), "{request}");

        // It hangs up without an answer: the seat may be taken.
        server.answer.lock().clear();
        let before = server.seen.lock().connections;
        let lost = in_time("the end", join()).await;
        assert!(matches!(lost, Err(ClientError::MaybeJoined)), "{full:?}");
        assert_eq!(server.seen.lock().connections, before + 1, "{full:?}");
    }
}

/// Cuts the waits between the attempts of a client short. Not the attempts: they have a time limit
/// of their own, by the same clock.
async fn skip_waits(server: &TestServer) -> ! {
    let mut tried = 0;
    loop {
        sleep(Duration::from_millis(5)).await;
        let connections = server.seen.lock().connections;
        if connections == tried {
            skip(Duration::from_millis(100)).await;
        } else {
            tried = connections;
            sleep(Duration::from_millis(50)).await;
        }
    }
}

#[tokio::test]
async fn a_server_without_a_place_is_asked_for_15_seconds_and_one_that_is_not_there_once() {
    let server = TestServer::start(Mode::Down).await;
    let mut invite = invite(&server, false);
    let since = Instant::now();
    let asked = async {
        tokio::select! {
            end = Box::pin(look_up(&invite)) => end,
            never = skip_waits(&server) => never,
        }
    };
    let end = timeout(Duration::from_secs(20), asked).await;
    let end = end.expect("it gives up");
    assert!(matches!(end, Err(ClientError::Connection(_))));
    let waited = since.elapsed().as_secs();
    assert!((15..20).contains(&waited), "{waited} s");
    let connections = server.seen.lock().connections;
    assert!(connections >= 5, "{connections} attempts");

    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await;
    invite.port = listener
        .expect("a free port")
        .local_addr()
        .expect("bound")
        .port();
    let since = Instant::now();
    let refused = look_up(&invite).await;
    assert!(matches!(refused, Err(ClientError::Connection(_))));
    assert!(since.elapsed().as_secs() < 10, "no second attempt");
}

#[tokio::test]
async fn a_look_at_an_invite_tells_whose_it_is() {
    let server = TestServer::start(Mode::Serve).await;
    let invite = invite(&server, false);
    let longest = "é".repeat(100);
    let named = |name: &str| format!(r#"{{"organization":"{name}"}}"#);
    for (reply, expected) in [
        (named("Acme"), Ok(Some("Acme"))),
        (r#"{"organization":null}"#.to_owned(), Ok(None)),
        (named(r"a\u001b[2Jb"), Err(())),
        (named(&longest), Ok(Some(longest.as_str()))),
        (named(&format!("{longest}x")), Err(())),
    ] {
        *server.answer.lock() = answer("200 OK", &reply);
        let preview = look_up(&invite).await;
        let request = std::mem::take(&mut server.seen.lock().join_request);
        assert!(
            request.starts_with("POST /join/preview HTTP/1.1\r\n"),
            "{request}"
        );
        let organization = match &preview {
            Ok(preview) => Ok(preview.organization.as_deref()),
            Err(ClientError::UnexpectedReply) => Err(()),
            Err(error) => panic!("{error}"),
        };
        assert_eq!(organization, expected, "{reply}");
    }
}

/// An event with one limit of which `used` is used.
fn limits_event(used: u64) -> String {
    let limit = r#"{"id":"b:user:7:budget","source":"policy","name":"Team","kind":"budget","#;
    let rest = r#""month":"2027-01","resets_at":1801440000000,"warn_percent":80,"state":"ok"}"#;
    format!("data: [{limit}\"shared\":false,\"limit\":100,\"used\":{used},{rest}]\n\n")
}

/// The start of a stream of events, with the first one.
fn limits_stream(used: u64) -> String {
    format!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\n{}",
        limits_event(used)
    )
}

#[tokio::test]
async fn the_limits_are_followed_on_one_stream_that_is_opened_again_when_it_fails() {
    const STREAM: &str = "GET /gatekeeper/api/me/budgets/events HTTP/1.1";
    let mut server = TestServer::start(Mode::Answer).await;
    *server.answer.lock() = limits_stream(1);
    let tunnel = start(server.profile());
    let mut limits = tunnel.limits();
    assert_eq!(used_at_once(&mut limits).await, 1);
    send_more(&mut server, limits_event(2) + &limits_event(3)).await;
    let used = used_while(&mut limits, skip(LONGEST)).await;
    assert_eq!(used, 3, "the newest of two");
    for sent in 4..=8 {
        send_more(&mut server, limits_event(sent)).await;
        assert_eq!(used_while(&mut limits, skip(LONGEST)).await, sent);
    }

    // However fast the server sends, the pauses have grown to at least 15 s by now.
    let meanwhile = async {
        // More than the HTTP library reads in one piece.
        for sent in 9..=100 {
            send_more(&mut server, limits_event(sent)).await;
        }
        // Its answer comes after them, so all have arrived, and the client has read them.
        *server.answer.lock() = answer("200 OK", "");
        request_other(&tunnel).await;
        skip(Duration::from_secs(10)).await;
        // The client has to run to close the channel, so the pauses that have run out are seen.
        channels_ended(&mut server, 1).await;
    };
    tokio::select! {
        early = limits.next() => panic!("before the pause was over: {early:?}"),
        () = meanwhile => {}
    }
    let used = used_while(&mut limits, skip(LONGEST)).await;
    assert_eq!(used, 100, "only the newest of those that came in the pause");
    // After a silence longer than the pause, the next list is not held back.
    skip(LONGEST).await;
    send_more(&mut server, limits_event(101)).await;
    assert_eq!(used_at_once(&mut limits).await, 101);
    let requests = std::mem::take(&mut server.seen.lock().requests);
    assert_eq!(requests, [STREAM, OTHER]);
    assert_eq!(
        std::mem::take(&mut server.seen.lock().hosts),
        [TUNNEL_HOST, TUNNEL_ZSTD_HOST]
    );

    let refusal = r#"{"error":{"message":"No.","code":"forbidden"}}"#;
    let refusal = answer("403 Forbidden", refusal);
    let ok = vec![limits_stream(6)];
    for (ended, case, text, answers) in [
        (2, "the end", "", ok.clone()),
        (3, "no list", "data: {}\n\n", ok),
        (
            4,
            "the end and a refusal",
            "",
            vec![refusal, limits_stream(6)],
        ),
    ] {
        send_more(&mut server, text.to_owned()).await;
        let used = used_after_failure(&mut server, &mut limits, ended, answers).await;
        assert_eq!(used, 6, "{case}");
    }
    let too_large = format!("data: {}\n\n", " ".repeat(1 << 20));
    send_more(&mut server, too_large + &limits_event(7)).await;
    let used = used_while(&mut limits, skip(LONGEST)).await;
    assert_eq!(used, 7, "a too large event is passed over");

    // It ends in the pause, with a list that waits.
    send_more(&mut server, limits_event(99)).await;
    send_more(&mut server, String::new()).await;
    let used = used_after_failure(&mut server, &mut limits, 6, vec![limits_stream(6)]).await;
    assert_eq!(used, 6, "a failure drops the list that waits");

    // A failure is followed by a pause too.
    skip(LONGEST).await;
    send_more(&mut server, String::new()).await;
    let meanwhile = async {
        channels_ended(&mut server, 7).await;
        skip(Duration::from_secs(2)).await;
        *server.answer.lock() = answer("200 OK", "");
        request_other(&tunnel).await;
    };
    tokio::select! {
        early = limits.next() => panic!("{early:?}"),
        () = meanwhile => {}
    }
    *server.answer.lock() = limits_stream(8);
    assert_eq!(used_while(&mut limits, skip(LONGEST)).await, 8);
    let requests = std::mem::take(&mut server.seen.lock().requests);
    assert_eq!(requests[..5], [STREAM; 5]);
    assert_eq!(requests[5..], [OTHER, STREAM]);

    server.mode.send_replace(Mode::Down);
    reached(&tunnel, "lost", is_reconnecting).await;
    *server.answer.lock() = limits_stream(9);
    server.mode.send_replace(Mode::Answer);
    assert_eq!(used_at_once(&mut limits).await, 9, "after a reconnect");
    send_more(&mut server, limits_event(10)).await;
    let used = used_at_once(&mut limits).await;
    assert_eq!(used, 10, "the pauses start over");

    // `limits` has an open stream and nobody waits for it.
    tunnel.stop().await;
    let closed = server.open_connections.wait_for(|count| *count == 0);
    let closed = in_time("the end of the connection", closed).await;
    closed.expect("the server runs");
    assert_eq!(in_time("the end", limits.next()).await, None);
}

#[tokio::test]
async fn a_request_for_limits_without_an_answer_leaves_no_channel_and_holds_up_no_stop() {
    for mode in [Mode::Answer, Mode::HoldChannelOpen] {
        let mut server = TestServer::start(mode).await;
        let tunnel = start(server.profile());
        let mut limits = tunnel.limits();
        let unanswered = async {
            let held = server.stalled.wait_for(|count| *count == 1);
            in_time("the request", held).await.expect("the server runs");
            // The time limit passes before the server opens the channel: with the clock paused,
            // the client's timer fires before the longer one of the test.
            pause();
            sleep(Duration::from_secs(21)).await;
            resume();
            server.release.notify_one();
            channels_ended(&mut server, 1).await;
        };
        tokio::select! {
            _ = limits.next() => panic!("{mode:?}: no answer was sent"),
            () = unanswered => {}
        }
        assert!(is_connected(&tunnel.state().borrow()), "{mode:?}");
        tunnel.stop().await;
        assert_eq!(in_time("the end", limits.next()).await, None, "{mode:?}");
    }

    let mut server = TestServer::start(Mode::Answer).await;
    // One that is waiting for an answer, and one that nobody waits for.
    let tunnel = start(server.profile());
    let (mut waiting, _idle) = (tunnel.limits(), tunnel.limits());
    let stopped = async {
        let held = server.stalled.wait_for(|count| *count == 1);
        held.await.expect("the server runs");
        tunnel.stop().await;
    };
    let both = async { tokio::join!(waiting.next(), stopped) };
    let (over, ()) = in_time("the stop", both).await;
    assert_eq!(over, None);
    let closed = server.open_connections.wait_for(|count| *count == 0);
    let closed = in_time("the end of the connection", closed).await;
    closed.expect("the server runs");
}

#[tokio::test]
async fn a_service_admin_is_not_asked_for_limits() {
    let server = TestServer::start(Mode::Answer).await;
    *server.answer.lock() = answer("200 OK", "[]");
    let tunnel = start(Profile {
        username: "service/anna".to_owned(),
        ..server.profile()
    });
    let mut limits = tunnel.limits();
    let connected = async {
        reached(&tunnel, "connected", is_connected).await;
        // Its channel is opened after one for the limits would be.
        request_other(&tunnel).await;
    };
    tokio::select! {
        answered = limits.next() => panic!("{answered:?}"),
        () = connected => {}
    }
    assert_eq!(server.seen.lock().requests, [OTHER]);
    tunnel.stop().await;
    assert_eq!(in_time("the end", limits.next()).await, None);
}
