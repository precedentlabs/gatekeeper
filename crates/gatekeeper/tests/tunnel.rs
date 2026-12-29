//! The server and `gk-client` together, from the key exchange to the audit log.

use std::{
    future::pending,
    net::{Ipv4Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use axum::{Router, routing::get};
use futures_util::future::join_all;
use gatekeeper::{
    audit::{self, Actor, Kind, Record},
    conns::MAX_PER_KEY,
    server::{self, database_path},
    ssh::{self, Routers, Timing},
    store::{
        keys,
        users::{self, UserUpdate},
    },
};
use gk_client::{
    ClientError,
    join::{NewProfile, join},
    keys::load_key,
    profile::Profiles,
    session::Algorithms,
    tunnel::{Tunnel, TunnelState},
};
use gk_proto::{JOIN_USER, crypto, invite::Invite};
use harness::{Client, Server, detail, in_time, new_key, refusal, until, within};
use http::{
    Method,
    header::{HOST, ORIGIN},
};
use jiff::Timestamp;
use raw::{
    Process, REQUEST, check_channel_limit, check_connect, configure, exchange, log_in, relay, run,
};
use russh::{
    ChannelOpenFailure, Error,
    keys::{Algorithm, PrivateKey, PrivateKeyWithHashAlg},
};
use tokio::{
    io::AsyncReadExt as _,
    net::{TcpListener, TcpStream},
    time::Instant,
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

#[cfg(test)]
pub mod harness;

/// SSH clients that `gk-client` would never be, and the real binary.
#[cfg(test)]
pub mod raw {
    use std::{
        future::{pending, ready},
        net::{IpAddr, Ipv4Addr, SocketAddr},
        path::Path,
        process::Stdio,
        sync::Arc,
    };

    use gatekeeper::config::Config;
    use gk_client::profile::{Profile, Profiles};
    use gk_proto::crypto;
    use http::header::HOST;
    use russh::{
        ChannelOpenFailure,
        client::{self, Handle},
        keys::{PrivateKey, PrivateKeyWithHashAlg, PublicKeyOrCertificate},
    };
    use tokio::{
        io::{
            AsyncBufReadExt as _, AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _,
            BufReader, Lines, copy_bidirectional,
        },
        net::{TcpListener, TcpStream},
        process::{Child, ChildStdout, Command},
    };
    use tokio_util::sync::CancellationToken;

    use super::harness::{in_time, refusal, until};

    pub const REQUEST: &str =
        "GET /missing HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n";

    pub struct AnyServer;

    impl client::Handler for AnyServer {
        type Error = russh::Error;

        fn check_server_key(
            &mut self,
            _key: &PublicKeyOrCertificate,
        ) -> impl Future<Output = Result<bool, russh::Error>> {
            ready(Ok(true))
        }
    }

    /// The connection and whether the login was accepted. The server may send `window` bytes on
    /// each channel.
    pub async fn log_in(
        address: SocketAddr,
        username: &str,
        key: &Arc<PrivateKey>,
        window: u32,
    ) -> (Handle<AnyServer>, bool) {
        let mut config = client::Config::default();
        config.preferred = crypto::preferred();
        config.window_size = window;
        let mut handle = Box::pin(client::connect(Arc::new(config), address, AnyServer))
            .await
            .expect("connects");
        let key = PrivateKeyWithHashAlg::new(Arc::clone(key), None);
        let result = handle.authenticate_publickey(username, key).await;
        let is_accepted = result.expect("an answer").success();
        (handle, is_accepted)
    }

    /// Opens `limit` channels to `host`, sees the next one refused, and closes them while their
    /// requests still wait to be answered. The client's window has to be 0.
    pub async fn check_channel_limit(client: &Handle<AnyServer>, host: &str, limit: usize) {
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
            request.resize(64 * 1024, 0);
            channel.data_bytes(request).await.expect("sends");
            channel.close().await.expect("closes");
        }
        let what = format!("{host}: a closed channel is free again");
        Box::pin(until(&what, async || open().await.ok())).await;
    }

    /// `gatekeeper connect` with the connections in `client`: an everyday one and an admin one that
    /// asks for the passphrase `secret`.
    pub async fn check_connect(folder: &Path) {
        let mut profiles = Profiles::open(&folder.join("client")).expect("saved");
        let [everyday, admin] = profiles.list() else {
            panic!("{:?}", profiles.list())
        };
        assert_eq!((everyday.bind_port, admin.bind_port), (8080, 8081));
        assert!(everyday.key_path.is_absolute(), "{:?}", everyday.key_path);
        // All addresses, whose URL has to name the loopback one. Only Linux does not ask the user
        // about its firewall for that.
        let bind_addr: IpAddr = if cfg!(target_os = "linux") {
            Ipv4Addr::UNSPECIFIED.into()
        } else {
            Ipv4Addr::LOCALHOST.into()
        };
        let (everyday, admin) = (everyday.clone(), admin.clone());
        profiles
            .save(Profile {
                bind_addr,
                bind_port: 0,
                ..admin
            })
            .expect("saved");

        let connect = ["connect", "--dir", "client", "--profile"];
        let output = run(&connect[..3], folder, "")
            .await
            .expect_err("two connections");
        assert!(
            output.contains(r#"["127.0.0.1", "127.0.0.1-admin"]"#),
            "{output}"
        );
        let output = run(&[&connect[..], &["x"]].concat(), folder, "").await;
        let output = output.expect_err("an unknown name");
        assert!(output.contains("there is no such connection"), "{output}");
        let admin = [&connect[..], &["127.0.0.1-admin"]].concat();
        let mut tunnel = Process::start(&admin, folder, "secret").await;
        let url = tunnel.line("Local address: ").await;
        assert!(url.starts_with("http://127.0.0.1:"), "{url}");
        tunnel.line("Connected").await;
        let http = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("a client");
        let blocked = http.get(&url).header(HOST, "evil.example");
        assert_eq!(refusal(blocked).await, (403, "host_not_allowed".to_owned()));

        // A tunnel that has failed ends the command.
        let url: reqwest::Url = url.parse().expect("a URL");
        let bind_port = url.port().expect("a port");
        profiles
            .save(Profile {
                bind_addr,
                bind_port,
                ..everyday
            })
            .expect("saved");
        let output = run(&[&connect[..], &["127.0.0.1"]].concat(), folder, "").await;
        let output = output.expect_err("the port is taken");
        assert!(
            output.contains(&format!("Port {bind_port} is already in use")),
            "{output}"
        );
        tunnel.stop().await;
    }

    /// Relays one connection to `server` until the token is cancelled. Then both ends stay
    /// connected, but nothing arrives any more. Returns the address to connect to.
    pub async fn relay(server: SocketAddr) -> (CancellationToken, SocketAddr) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await;
        let listener = listener.expect("a free port");
        let address = listener.local_addr().expect("bound");
        let freeze = CancellationToken::new();
        let frozen = freeze.clone();
        // Ends with the runtime of the test.
        tokio::spawn(async move {
            let (mut client, _) = listener.accept().await.expect("accepts");
            let mut server = TcpStream::connect(server).await.expect("connects");
            let copied = copy_bidirectional(&mut client, &mut server);
            frozen.run_until_cancelled(copied).await;
            pending::<()>().await;
        });
        (freeze, address)
    }

    /// Sends a request and returns everything until the server closes.
    pub async fn exchange(
        mut stream: impl AsyncRead + AsyncWrite + Unpin,
        request: &str,
    ) -> String {
        stream.write_all(request.as_bytes()).await.expect("sent");
        let mut answer = String::new();
        in_time("the answer", stream.read_to_string(&mut answer))
            .await
            .expect("readable");
        answer
    }

    /// A running `gatekeeper`, killed on drop.
    pub struct Process {
        child: Child,
        lines: Lines<BufReader<ChildStdout>>,
    }

    impl Process {
        /// Starts it with one line of standard input.
        pub async fn start(args: &[&str], folder: &Path, input: &str) -> Self {
            let mut child = start(args, folder, input).await;
            let stdout = child.stdout.take().expect("piped");
            Self {
                child,
                lines: BufReader::new(stdout).lines(),
            }
        }

        /// Kills it and waits until it is gone, so that its folder can be deleted.
        pub async fn stop(mut self) {
            self.child.kill().await.expect("killed");
        }

        /// The rest of the next line that starts with `prefix`.
        pub async fn line(&mut self, prefix: &str) -> String {
            until(prefix, async || {
                let line = self.lines.next_line().await.expect("UTF-8");
                let line = line.unwrap_or_else(|| panic!("ended before {prefix:?}"));
                line.strip_prefix(prefix).map(str::to_owned)
            })
            .await
        }
    }

    /// Runs `gatekeeper` to its end. Returns what it printed, as an error when it failed.
    pub async fn run(args: &[&str], folder: &Path, input: &str) -> Result<String, String> {
        let child = start(args, folder, input).await;
        let output = in_time("the end of the process", child.wait_with_output()).await;
        let output = output.expect("runs");
        let text = [output.stdout, output.stderr].concat();
        let text = String::from_utf8(text).expect("UTF-8");
        if output.status.success() {
            Ok(text)
        } else {
            Err(text)
        }
    }

    /// Replaces the config `file`.
    pub fn configure(file: &Path, change: impl FnOnce(&mut Config)) -> Config {
        let mut config = Config::load(file).expect("valid");
        change(&mut config);
        std::fs::remove_file(file).expect("closed");
        config.save(file).expect("a new file");
        config
    }

    async fn start(args: &[&str], folder: &Path, input: &str) -> Child {
        let mut child = Command::new(env!("CARGO_BIN_EXE_gatekeeper"))
            .args(args)
            .current_dir(folder)
            .env("RUST_LOG", "off")
            // The default folder of the connections, on Linux.
            .env("XDG_CONFIG_HOME", folder)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("starts");
        let mut stdin = child.stdin.take().expect("piped");
        // A command that needs no input may be gone already.
        let _ = stdin.write_all(format!("{input}\n").as_bytes()).await;
        child
    }
}

/// How long a connection that has to end may last.
const SECOND: Duration = Duration::from_secs(1);

const fn is_failed(state: &TunnelState) -> bool {
    matches!(state, TunnelState::Failed { .. })
}

async fn disable(server: &Server, user_id: i64) {
    let update = UserUpdate {
        display_name: String::new(),
        enabled: false,
    };
    server
        .write(move |t| users::update(t, Timestamp::now(), Actor::default(), user_id, &update))
        .await;
}

/// Deletes the first key of the user and returns its id.
async fn delete_key(server: &Server, user_id: i64) -> i64 {
    server
        .write(move |t| {
            let key_id = keys::list(t, user_id)?[0].id;
            keys::delete(t, Timestamp::now(), Actor::default(), key_id)?;
            Ok(key_id)
        })
        .await
}

#[tokio::test]
async fn stock_openssh_finds_no_common_key_exchange() {
    let server = Server::start().await;
    let ssh = tokio::process::Command::new("ssh")
        .args([
            "-F",
            "none",
            "-o",
            "BatchMode=yes",
            "-o",
            "ConnectTimeout=10",
        ])
        .args(["-p", &server.running().address().port().to_string()])
        .arg("alice@127.0.0.1")
        .kill_on_drop(true)
        .output();
    match in_time("ssh", ssh).await {
        Ok(output) => {
            let error = String::from_utf8_lossy(&output.stderr);
            assert!(
                error.contains("no matching key exchange method found"),
                "{error}"
            );
            assert!(
                error.contains("Their offer: mlkem1024nistp384-sha384"),
                "{error}"
            );
        }
        Err(error) => eprintln!("skipped, ssh does not run here: {error}"),
    }
    server.stop().await;
}

#[tokio::test]
async fn a_connection_is_audited_from_login_to_close() {
    let server = Server::start().await;
    let key = new_key();
    server.add_key("bob", &key, false).await;
    let bob = server.user("bob").await;
    let fingerprint = crypto::fingerprint(key.public_key()).to_string();

    for (n, severity, is_new_ip) in [(0, "warning", true), (1, "info", false)] {
        let client = server.client("bob", Arc::clone(&key));
        client.connected().await;
        assert_eq!(
            client.tunnel.algorithms(),
            Some(Algorithms {
                kex: "mlkem1024nistp384-sha384".to_owned(),
                host_key: "ssh-mldsa87-p384".to_owned(),
                cipher: "aes256-gcm@openssh.com".to_owned(),
            })
        );
        let login = server.audit(Kind::LoginAccepted).await.remove(n);
        assert_eq!(login.severity, severity);
        assert_eq!(
            (login.user_id, login.username.as_deref()),
            (Some(bob), Some("bob"))
        );
        assert_eq!(login.key_fingerprint.as_ref(), Some(&fingerprint));
        assert_eq!(login.ip.as_deref(), Some("127.0.0.1"));
        let expected = serde_json::json!({
            "client_version": concat!("GateKeeper_", env!("CARGO_PKG_VERSION")),
            "is_admin": false,
            "new_ip": is_new_ip,
        });
        assert_eq!(detail(&login), expected);

        let mut received = 0;
        for _ in 0..2 {
            let local = client.tunnel.local_addr().expect("bound");
            let local = TcpStream::connect(local).await.expect("connects");
            let answer = exchange(local, REQUEST).await;
            assert!(answer.starts_with("HTTP/1.1 404 "), "{answer}");
            received += answer.len();
        }
        client.tunnel.stop().await;
        let closed = server
            .audited(Kind::ConnectionClosed, n + 1)
            .await
            .remove(n);
        assert_eq!(closed.conn_id, login.conn_id);
        assert_eq!(
            (closed.severity.as_ref(), closed.username.as_deref()),
            ("info", Some("bob"))
        );
        let closed = detail(&closed);
        assert_eq!(closed["reason"], "client");
        assert_eq!(closed["bytes_in"], REQUEST.len() * 2);
        assert_eq!(closed["bytes_out"], received);
    }
    server.stop().await;
}

#[tokio::test]
async fn an_invite_registers_one_key_of_its_kind() {
    let server = Server::start().await;
    let dir = tempfile::tempdir().expect("temp dir");
    let join = async |invite: &Invite, passphrase| {
        let new = NewProfile {
            dir: dir.path(),
            name: "Work",
            key_name: "laptop",
            bind_addr: Ipv4Addr::LOCALHOST.into(),
            bind_port: 0,
        };
        Box::pin(join(invite, new, passphrase)).await
    };

    let mut invite = server.invite("bob", false).await;
    let fingerprint = invite.fingerprint;
    invite.fingerprint = crypto::fingerprint(new_key().public_key());
    let refused = join(&invite, None).await;
    assert!(matches!(refused, Err(ClientError::HostKeyMismatch)));
    invite.fingerprint = fingerprint;

    let passphrase = Some("secret");
    let everyday = join(&invite, None).await.expect("the code is unused");
    let admin = server.invite("bob", true).await;
    let admin = join(&admin, passphrase).await.expect("a new invite");
    let Err(ClientError::Refused { code, .. }) = join(&invite, None).await else {
        panic!("an invite works once")
    };
    assert_eq!(code, "invalid_invite");

    let mut fingerprints = Vec::new();
    for (n, (profile, passphrase, is_admin)) in [(everyday, None, false), (admin, passphrase, true)]
        .into_iter()
        .enumerate()
    {
        assert_eq!(profile.username, "bob");
        let key = load_key(&profile, passphrase).expect("the right passphrase");
        fingerprints.push(crypto::fingerprint(key.public_key()).to_string());
        let client = Client::new(Tunnel::start(profile, key));
        client.connected().await;
        let login = server.audit(Kind::LoginAccepted).await.remove(n);
        assert_eq!(login.key_fingerprint.as_ref(), Some(&fingerprints[n]));
        assert_eq!(detail(&login)["is_admin"], is_admin, "what the key may do");
    }

    let entries = async |kind| {
        let records = server.audit(kind).await;
        let entry = |record: Record| {
            assert_eq!(record.target.as_deref(), Some("bob"));
            (
                record.severity.into_owned(),
                record.key_fingerprint,
                record.detail,
            )
        };
        records.into_iter().map(entry).collect::<Vec<_>>()
    };
    let entry = |severity: &str, key: Option<&String>, detail: &str| {
        (severity.to_owned(), key.cloned(), detail.to_owned())
    };
    let (everyday, admin) = (r#"{"is_admin":false}"#, r#"{"is_admin":true}"#);
    assert_eq!(
        entries(Kind::InviteCreated).await,
        [entry("info", None, everyday), entry("warning", None, admin)]
    );
    assert_eq!(
        entries(Kind::InviteUsed).await,
        [
            entry("info", Some(&fingerprints[0]), everyday),
            entry("warning", Some(&fingerprints[1]), admin)
        ]
    );
    let [(severity, key, detail)] = &entries(Kind::InviteRefused).await[..] else {
        panic!("one refusal")
    };
    assert_eq!(
        (severity.as_str(), detail.as_str()),
        ("warning", r#"{"is_admin":false,"reason":"used"}"#)
    );
    assert!(
        key.as_ref().is_some_and(|key| !fingerprints.contains(key)),
        "the new key: {key:?}"
    );
    server.stop().await;
}

#[tokio::test]
async fn only_the_gateway_is_reachable() {
    #[derive(Clone, Copy)]
    enum Open {
        Tcp(&'static str, u32),
        Session,
        Forward,
        X11,
        Socket,
        SocketForward,
    }

    let server = Server::start().await;
    let address = server.running().address();
    // Repeats of one user would only be counted, so each case has its own.
    for (username, open, expected) in [
        (
            "ann",
            Open::Tcp("127.0.0.1", 22),
            r#"{"channel":"direct-tcpip","host":"127.0.0.1","port":22}"#,
        ),
        (
            "bob",
            Open::Tcp("gatekeeper", 443),
            r#"{"channel":"direct-tcpip","host":"gatekeeper","port":443}"#,
        ),
        (
            "cat",
            Open::Tcp("join", 80),
            r#"{"channel":"direct-tcpip","host":"join","port":80}"#,
        ),
        ("dan", Open::Session, r#"{"channel":"session"}"#),
        (
            "eve",
            Open::Forward,
            r#"{"channel":"tcpip-forward","host":"127.0.0.1","port":8080}"#,
        ),
        (
            JOIN_USER,
            Open::Tcp("gatekeeper", 80),
            r#"{"channel":"direct-tcpip","host":"gatekeeper","port":80}"#,
        ),
        ("fay", Open::X11, r#"{"channel":"x11"}"#),
        ("gus", Open::Socket, r#"{"channel":"direct-streamlocal"}"#),
        (
            "hal",
            Open::SocketForward,
            r#"{"channel":"streamlocal-forward"}"#,
        ),
    ] {
        let key = new_key();
        if username != JOIN_USER {
            server.add_key(username, &key, false).await;
        }
        let (ssh, is_accepted) = log_in(address, username, &key, 65536).await;
        assert!(is_accepted, "{username}");
        let error = match open {
            Open::Tcp(host, port) => ssh
                .channel_open_direct_tcpip(host, port, "127.0.0.1", 1)
                .await
                .err(),
            Open::Session => ssh.channel_open_session().await.err(),
            Open::Forward => ssh.tcpip_forward("127.0.0.1", 8080).await.err(),
            Open::X11 => ssh.channel_open_x11("127.0.0.1", 1).await.err(),
            Open::Socket => ssh
                .channel_open_direct_streamlocal("/tmp/socket")
                .await
                .err(),
            Open::SocketForward => ssh.streamlocal_forward("/tmp/socket").await.err(),
        };
        let is_prohibited = match (open, &error) {
            (Open::Forward | Open::SocketForward, Some(Error::RequestDenied)) => true,
            (_, Some(Error::ChannelOpenFailure(reason))) => {
                *reason == ChannelOpenFailure::AdministrativelyProhibited
            }
            _ => false,
        };
        assert!(is_prohibited, "{username}: {error:?}");
        let entry = server
            .audit(Kind::TunnelRefused)
            .await
            .pop()
            .expect("audited");
        assert_eq!(
            (entry.severity.as_ref(), entry.detail.as_str()),
            ("warning", expected)
        );
        let known = (username != JOIN_USER).then_some(username);
        assert_eq!(entry.username.as_deref(), known);
        let fingerprint = crypto::fingerprint(key.public_key()).to_string();
        assert_eq!(entry.key_fingerprint, Some(fingerprint), "{username}");
    }
    server.stop().await;
}

#[tokio::test]
async fn foreign_web_pages_are_blocked_on_both_routers() {
    let server = Server::start().await;
    let bob = server.connect("bob", false).await;
    let get = || bob.request(Method::GET, "/missing");
    let post = bob.request(Method::POST, "/gatekeeper/api/missing");
    let evil = "http://evil.example";
    for (request, code, expected) in [
        (
            get().header(HOST, "evil.example"),
            "host_not_allowed",
            r#"{"reason":"host","value":"evil.example"}"#,
        ),
        (
            get().header(ORIGIN, evil),
            "origin_not_allowed",
            r#"{"reason":"origin","value":"http://evil.example"}"#,
        ),
        (post, "csrf_header_required", r#"{"reason":"csrf"}"#),
    ] {
        assert_eq!(refusal(request).await, (403, code.to_owned()));
        let entry = server
            .audit(Kind::GuardBlocked)
            .await
            .pop()
            .expect("audited");
        assert_eq!(
            (entry.severity.as_ref(), entry.detail.as_str()),
            ("warning", expected)
        );
        assert_eq!(entry.username.as_deref(), Some("bob"));
        assert!(entry.conn_id.is_some());
    }

    let key = new_key();
    let address = server.running().address();
    let (ssh, _) = log_in(address, JOIN_USER, &key, 65536).await;
    let channel = ssh
        .channel_open_direct_tcpip("join", 80, "127.0.0.1", 1)
        .await;
    let channel = channel.expect("the join router").into_stream();
    let request = REQUEST.replace("localhost", "evil.example");
    let answer = exchange(channel, &request).await;
    assert!(
        answer.starts_with("HTTP/1.1 403 ") && answer.contains("host_not_allowed"),
        "{answer}"
    );
    let entry = server
        .audit(Kind::GuardBlocked)
        .await
        .pop()
        .expect("audited");
    let fingerprint = crypto::fingerprint(key.public_key()).to_string();
    assert_eq!(
        (entry.username, entry.key_fingerprint),
        (None, Some(fingerprint))
    );
    server.stop().await;
}

#[tokio::test]
async fn a_revoked_user_or_key_is_cut_off_for_good() {
    let server = Server::start().await;
    for (n, username, reason, refused_as, known) in [
        (0, "bob", "disabled", "user_disabled", Some("bob")),
        (1, "carol", "key_removed", "unknown_key", None),
    ] {
        let client = server.connect(username, false).await;
        let user_id = server.user(username).await;
        let conns = &server.state().conns;
        if reason == "disabled" {
            disable(&server, user_id).await;
            conns.close_user(user_id, None);
        } else {
            conns.close_key(delete_key(&server, user_id).await, None);
        }
        let lost = client.reached(reason, |state| *state != TunnelState::Connected);
        within(SECOND, reason, lost).await;

        let state = client.reached("failed", is_failed).await;
        let TunnelState::Failed {
            reason: message, ..
        } = state
        else {
            panic!("{state:?}")
        };
        assert_eq!(message, ClientError::LoginRejected.to_string());
        let closed = server
            .audited(Kind::ConnectionClosed, n + 1)
            .await
            .remove(n);
        assert_eq!(detail(&closed)["reason"], reason);
        assert_eq!(closed.username.as_deref(), Some(username));
        let refused = server.audit(Kind::LoginRefused).await.remove(n);
        assert_eq!(detail(&refused)["reason"], refused_as);
        assert_eq!(
            (refused.username.as_deref(), refused.target.as_deref()),
            (known, Some(username))
        );
    }
    server.stop().await;
}

#[tokio::test]
async fn a_client_that_does_not_hang_up_is_cut_off_too() {
    let server = Server::start().await;
    let key = new_key();
    server.add_key("bob", &key, false).await;
    let bob = server.user("bob").await;
    let (freeze, address) = relay(server.running().address()).await;
    let (ssh, _) = log_in(address, "bob", &key, 0).await;
    let channel = ssh
        .channel_open_direct_tcpip("gatekeeper", 80, "127.0.0.1", 1)
        .await;
    let channel = channel.expect("the gateway");
    let request = REQUEST.replace("localhost", "evil.example");
    channel.data_bytes(request).await.expect("sent");
    // The guard has answered, and the answer has no room.
    server.audited(Kind::GuardBlocked, 1).await;

    disable(&server, bob).await;
    freeze.cancel();
    server.state().conns.close_user(bob, None);
    let closed = server.audited(Kind::ConnectionClosed, 1);
    // The server's grace takes half of the design's second, and a loaded machine may take the
    // rest. This still tells a wait without end apart, or a grace of several seconds.
    let limit = Duration::from_secs(3);
    let closed = within(limit, "the stalled client", closed).await.remove(0);
    assert_eq!(detail(&closed)["reason"], "disabled");
    server.stop().await;
}

async fn hang(_running: Option<Arc<()>>) {
    pending::<()>().await;
}

#[tokio::test]
async fn a_request_that_runs_ends_with_its_connection() {
    let server = Server::start().await;
    let state = server.state();
    let key = new_key();
    server.add_key("bob", &key, false).await;
    let bob = server.user("bob").await;

    // The same state behind a route that never answers.
    let (running, stop, tasks) = (Arc::new(()), CancellationToken::new(), TaskTracker::new());
    let handler = {
        let running = Arc::downgrade(&running);
        move || hang(running.upgrade())
    };
    let routers = Routers {
        user: Router::new().route("/missing", get(handler)),
        join: Router::new(),
    };
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await;
    let listener = listener.expect("a free port");
    let address = listener.local_addr().expect("bound");
    let host_key = server::host_key(&state.config).expect("created");
    let ssh = ssh::Server::new(
        Arc::clone(state),
        host_key,
        Timing::default(),
        routers,
        stop.clone(),
    );
    tasks.spawn(ssh::run(Arc::new(ssh), listener, tasks.clone()));

    let (ssh, _) = log_in(address, "bob", &key, 65536).await;
    let channel = ssh
        .channel_open_direct_tcpip("gatekeeper", 80, "127.0.0.1", 1)
        .await;
    let channel = channel.expect("the gateway");
    // The second request keeps hyper from noticing the end of the channel on its own.
    let requests = REQUEST.replace("Connection: close\r\n", "").repeat(2);
    channel.data_bytes(requests).await.expect("sent");
    let requests = || Arc::strong_count(&running) - 1;
    until("the request", async || (requests() == 1).then_some(())).await;

    state.conns.close_user(bob, None);
    let dropped = until("the end of the request", async || {
        (requests() == 0).then_some(())
    });
    within(SECOND, "the request", dropped).await;
    stop.cancel();
    tasks.close();
    in_time("the end of the server", tasks.wait()).await;
    server.stop().await;
}

#[tokio::test]
async fn a_refused_login_names_its_reason() {
    let server = Server::start().await;
    let [stranger, bob, carol, dave] = [(); 4].map(|()| new_key());
    for (username, key) in [("bob", &bob), ("carol", &carol), ("dave", &dave)] {
        server.add_key(username, key, false).await;
    }
    disable(&server, server.user("carol").await).await;
    let dave_id = server.user("dave").await;
    let dave_key = server
        .write(move |t| Ok(keys::list(t, dave_id)?[0].id))
        .await;
    let conns = &server.state().conns;
    let others: Vec<_> = (0..MAX_PER_KEY)
        .map(|_| conns.register(dave_id, dave_key).expect("below the limit"))
        .collect();

    // Who is behind a key is only recorded when that user tries to log in. One connection too
    // many looks like a lost one, so that the client tries again.
    for (n, username, key, reason, known, is_final) in [
        (0, "alice", &stranger, "unknown_key", None, true),
        (1, "alice", &bob, "wrong_user", None, true),
        (2, "carol", &carol, "user_disabled", Some("carol"), true),
        (
            3,
            "dave",
            &dave,
            "too_many_connections",
            Some("dave"),
            false,
        ),
    ] {
        let fingerprint = crypto::fingerprint(key.public_key()).to_string();
        let client = server.client(username, Arc::clone(key));
        let state = client
            .reached(reason, |state| *state != TunnelState::Connecting)
            .await;
        assert_eq!(is_failed(&state), is_final, "{reason}: {state:?}");
        drop(client);
        let entry = server.audit(Kind::LoginRefused).await.remove(n);
        assert_eq!(entry.severity, "warning");
        assert_eq!(detail(&entry), serde_json::json!({ "reason": reason }));
        assert_eq!(
            (entry.username.as_deref(), entry.target.as_deref()),
            (known, Some(username)),
            "{reason}"
        );
        assert_eq!(
            (entry.key_fingerprint, entry.ip.as_deref()),
            (Some(fingerprint), Some("127.0.0.1"))
        );
    }
    assert!(server.audit(Kind::LoginAccepted).await.is_empty());
    drop(others);
    server.client("dave", dave).connected().await; // there is a place again
    server.stop().await;
}

#[tokio::test]
async fn channels_are_limited_until_their_tasks_have_ended() {
    let server = Server::start().await;
    let key = new_key();
    server.add_key("bob", &key, false).await;
    let address = server.running().address();
    for (username, host, limit) in [(JOIN_USER, "join", 1), ("bob", "gatekeeper", 256)] {
        let (ssh, is_accepted) = log_in(address, username, &key, 0).await;
        assert!(is_accepted, "{username}");
        Box::pin(check_channel_limit(&ssh, host, limit)).await;
    }
    server.stop().await;
}

#[tokio::test]
async fn ten_refused_logins_are_a_burst() {
    let server = Server::start().await;
    let address = server.running().address();
    // `join` takes any key of the required type, and only that type.
    let weak = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).expect("supported");
    let weak = Arc::new(weak);
    // Two attempts each, because an IP may have only 8 connections before the login.
    let clients = [(); 5].map(|()| async {
        let (mut ssh, is_accepted) = log_in(address, JOIN_USER, &weak, 65536).await;
        let again = PrivateKeyWithHashAlg::new(Arc::clone(&weak), None);
        let again = ssh.authenticate_publickey(JOIN_USER, again).await;
        [is_accepted, again.expect("an answer").success()]
    });
    assert_eq!(join_all(clients).await, [[false; 2]; 5]);
    server.state().audit.flush();
    let refused = server.audit(Kind::LoginRefused).await;
    assert!(refused.len() <= 2, "{refused:?}");
    assert_eq!(refused.iter().map(|entry| entry.count).sum::<i64>(), 10);
    let [burst] = &server.audit(Kind::LoginBurst).await[..] else {
        panic!("one burst")
    };
    assert_eq!(
        (burst.severity.as_ref(), burst.ip.as_deref()),
        ("warning", Some("127.0.0.1"))
    );
    assert_eq!(burst.detail, r#"{"attempts":10,"by":"ip"}"#);
    server.stop().await;
}

#[tokio::test]
async fn unauthenticated_connections_are_few_and_short() {
    /// What the server sends until it closes or waits.
    async fn greeting(stream: &mut TcpStream) -> usize {
        // A reset closes it too.
        in_time("a greeting", stream.read(&mut [0; 64]))
            .await
            .unwrap_or(0)
    }

    // Counted under the real deadline, so that a slow machine loses none of them on the way.
    let server = Server::start().await;
    let address = server.running().address();
    let (joining, is_accepted) = log_in(address, JOIN_USER, &new_key(), 65536).await;
    assert!(is_accepted, "any key");
    let mut silent = Vec::new();
    for n in 1..=8 {
        let mut stream = TcpStream::connect(address).await.expect("connects");
        assert_eq!(
            greeting(&mut stream).await > 0,
            n < 8,
            "number {n} beside the joining one"
        );
        silent.push(stream);
    }
    let dropped = server.audited(Kind::LoginPreauthDropped, 1).await;
    assert_eq!(dropped[0].detail, r#"{"reason":"ip_limit"}"#);
    drop((joining, silent));
    let free = until("a free place", async || {
        let mut stream = TcpStream::connect(address).await.expect("connects");
        (greeting(&mut stream).await > 0).then_some(())
    });
    // Well before the deadline would make room.
    within(Duration::from_secs(10), "a free place", free).await;
    server.stop().await;

    assert_eq!(Timing::default().login_deadline, Duration::from_secs(20));
    let login_deadline = Duration::from_secs(4);
    let server = Server::start_with(Timing { login_deadline }, |_| {}).await;
    let since = Instant::now();
    let address = server.running().address();
    let (idle, is_accepted) = log_in(address, JOIN_USER, &new_key(), 65536).await;
    assert!(is_accepted, "any key");
    until("the end of the idle one", async || {
        idle.is_closed().then_some(())
    })
    .await;
    assert!(since.elapsed() >= login_deadline, "{:?}", since.elapsed());
    let dropped = server.audited(Kind::LoginPreauthDropped, 1).await;
    assert_eq!(dropped[0].detail, r#"{"reason":"timeout"}"#);
    server.stop().await;
}

#[tokio::test]
async fn the_command_line_leads_from_init_to_a_request() {
    let dir = tempfile::tempdir().expect("temp dir");
    let folder = dir.path();
    let file = folder.join("gatekeeper.toml");
    let init = ["init", "--public-address", "127.0.0.1:1", "--admin", "root"];
    run(&init, folder, "").await.expect("a new server");
    configure(&file, |config| {
        config.listen = (Ipv4Addr::LOCALHOST, 0).into();
    });
    let mut serve = Process::start(&["serve"], folder, "").await;
    let address: SocketAddr = serve
        .line("Listening on ")
        .await
        .parse()
        .expect("an address");
    let config = configure(&file, |config| {
        config.public_address = address.to_string().parse().expect("valid");
    });

    // A second process writes to the database of the first.
    let invite = async |args: &[&str]| {
        let output = run(args, folder, "").await.expect("a known user");
        let invite = output.lines().find(|line| line.starts_with("gk1_"));
        invite.expect("an invite").to_owned()
    };
    let everyday = invite(&["invite", "root"]).await;
    let admin = invite(&["invite", "root", "--admin"]).await;
    let join = async |invite: &[&str], passphrase| {
        let args = [&["join"], invite, &["--dir", "client/"]].concat();
        run(&args, folder, passphrase).await
    };
    // The next command names the folder, which is absolute.
    let next = |name: &str| {
        // On macOS the temporary folder is behind a link, and a process sees the target.
        let folder = if cfg!(unix) {
            &folder.canonicalize().expect("it exists")
        } else {
            folder
        };
        let dir = folder.join("client");
        let dir = dir.display();
        format!("gatekeeper connect --profile \"{name}\" --dir \"{dir}\"")
    };
    // As pasted from a mail that wrapped it. A piece that starts with a hyphen reads as an
    // option.
    let half = everyday.len() / 2;
    let at = half + everyday[half..].find(|c| c != '-').expect("a code");
    let output = join(&<[_; 2]>::from(everyday.split_at(at)), "")
        .await
        .expect("joins");
    assert!(output.contains(&next("127.0.0.1")), "{output}");
    let output = join(&[&admin], "").await.expect_err("no passphrase");
    assert!(output.contains("a passphrase is required"), "{output}");
    let output = join(&[&admin], "secret")
        .await
        .expect("the invite is unused");
    assert!(output.contains(&next("127.0.0.1-admin")), "{output}");
    let output = join(&[&everyday], "").await.expect_err("the same name");
    assert!(output.contains("already"), "{output}");
    let damaged = &admin[..admin.len() - 1];
    let output = join(&[damaged], "").await.expect_err("damaged");
    assert!(
        !output.contains(&damaged[..20]),
        "the code is a secret: {output}"
    );

    // A lock that cannot be opened: the connection is not saved after the invite was used.
    std::fs::create_dir_all(folder.join("broken/client.lock")).expect("created");
    let unsaved = invite(&["invite", "root"]).await;
    let output = run(&["join", &unsaved, "--dir", "broken"], folder, "").await;
    let output = output.expect_err("not saved");
    assert!(output.contains("the invite is used up"), "{output}");

    // Only on Linux can a test move the default folder.
    if cfg!(target_os = "linux") {
        let unused = invite(&["invite", "root"]).await;
        let output = run(&["join", &unused], folder, "").await.expect("joins");
        assert!(
            output.ends_with("connect --profile \"127.0.0.1\"\n"),
            "{output}"
        );
    }

    // Next to the two saved connections, a further one gets a port of its own. It is the fifth
    // and last join that the server allows in a minute.
    std::fs::create_dir(folder.join("third")).expect("created");
    let saved = folder.join("client/client.toml");
    std::fs::copy(saved, folder.join("third/client.toml")).expect("copied");
    let code = invite(&["invite", "root"]).await;
    let args = ["join", &code, "--dir", "third", "--profile", "third"];
    run(&args, folder, "").await.expect("joins");
    let third = Profiles::open(&folder.join("third")).expect("saved");
    assert_eq!(third.list()[2].bind_port, 8082);

    Box::pin(check_connect(folder)).await;

    let log = rusqlite::Connection::open(database_path(&config)).expect("opens");
    let entries = audit::verify(&log).expect("readable").expect("one chain");
    assert!(entries >= 7, "{entries}");
    serve.stop().await;
}

/// The mock upstream that the proxy tests will script.
#[cfg(test)]
mod scripted_upstream {
    use http::{HeaderValue, Method};
    use reqwest::{Client, RequestBuilder};

    use super::harness::{
        until,
        upstream::{Reply, Upstream, gate},
    };

    fn post(upstream: &Upstream) -> RequestBuilder {
        let client = Client::builder().no_proxy().build().expect("a client");
        client
            .post(format!("http://{}/v1/chat?beta=1", upstream.address))
            .header("x-test", "yes")
            .body("question")
    }

    async fn idle(upstream: &Upstream) {
        until("the end of the request", async || {
            (upstream.running() == 0).then_some(())
        })
        .await;
    }

    #[tokio::test]
    async fn a_reply_follows_its_script() {
        let upstream = Upstream::start().await;
        let gate = gate();
        let reply = Reply::default().wait(&gate);
        let reply = reply.head(429, &[("retry-after", "7")]).send("one");
        upstream.script(reply.wait(&gate).send("two"));

        let answer = tokio::spawn(post(&upstream).send());
        let seen = until("the request", async || upstream.take_seen().pop()).await;
        assert_eq!(
            (seen.method, seen.uri.to_string()),
            (Method::POST, "/v1/chat?beta=1".to_owned())
        );
        assert_eq!(
            (&seen.headers["x-test"], &*seen.body),
            (&HeaderValue::from_static("yes"), &b"question"[..])
        );
        assert_eq!(upstream.running(), 1);
        assert!(!answer.is_finished(), "the head waits");

        gate.add_permits(1);
        let mut answer = answer.await.expect("no panic").expect("an answer");
        assert_eq!(
            (answer.status().as_u16(), &answer.headers()["retry-after"]),
            (429, &HeaderValue::from_static("7"))
        );
        assert_eq!(
            answer.chunk().await.expect("readable").as_deref(),
            Some(&b"one"[..])
        );
        assert_eq!(upstream.running(), 1, "the second piece waits");
        gate.add_permits(1);
        assert_eq!(
            answer.chunk().await.expect("readable").as_deref(),
            Some(&b"two"[..])
        );
        assert_eq!(answer.chunk().await.expect("complete"), None);
        idle(&upstream).await;
    }

    #[tokio::test]
    async fn both_sides_can_disconnect() {
        let upstream = Upstream::start().await;
        upstream.script(Reply::default().disconnect());
        post(&upstream).send().await.expect_err("no head");

        upstream.script(Reply::default().head(200, &[]).send("one").disconnect());
        let mut answer = post(&upstream).send().await.expect("a head");
        assert_eq!(
            answer.chunk().await.expect("readable").as_deref(),
            Some(&b"one"[..])
        );
        answer.chunk().await.expect_err("broken off");

        upstream.script(Reply::default().head(200, &[]).wait(&gate()));
        let answer = post(&upstream).send().await.expect("a head");
        assert_eq!(upstream.running(), 1);
        drop(answer);
        idle(&upstream).await;

        let request = post(&upstream);
        drop(upstream);
        until("the closed port", async || {
            let again = request.try_clone().expect("a body in memory");
            again.send().await.err()
        })
        .await;
    }
}
