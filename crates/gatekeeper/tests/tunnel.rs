//! The server and `gk-client` together, from the key exchange to the audit log.

use std::{future::pending, net::Ipv4Addr, sync::Arc, time::Duration};

use axum::{Router, routing::get};
use bytes::Bytes;
use futures_util::future::join_all;
use gatekeeper::{
    audit::{self, Actor, Kind, Record},
    conns::{Holder, MAX_PER_KEY, MAX_ZSTD_CHANNELS},
    files::{self, database_path},
    realm::Realm,
    ssh::{self, Timing},
    store::{
        keys, providers,
        seats::{self, NewSeats},
        users::{self, UserUpdate},
    },
    tenants::{Served, Tenants},
};
use gk_client::{
    ClientError,
    join::join,
    keys::load_key,
    profile::{Profile, Profiles},
    session::Algorithms,
    tunnel::{Tunnel, TunnelState},
};
use gk_policy::{BlockSettings, Target};
use gk_proto::{
    JOIN_HOST, JOIN_USER, TUNNEL_HOST, TUNNEL_PORT, TUNNEL_ZSTD_HOST,
    compress::{CLIENT_WINDOW_LOG, ZstdStream},
    crypto,
    invite::{Invite, InviteFor},
};
use harness::{
    Client, Server, audit as audit_of, detail,
    gateway::Gateway,
    in_time, is_failed,
    management::user_change,
    new_key, new_profile, refusal, until,
    upstream::{Reply, Upstream},
    within, write,
};
use http::{
    Method,
    header::{HOST, ORIGIN},
};
use jiff::Timestamp;
use raw::{
    Open, REQUEST, assert_tunnel_refused, check_channel_limit, check_connect, exchange, log_in,
    read_response, relay, run,
};
use realms::{fill, init_and_serve, invite_in, json, log_of};
use russh::{
    ChannelOpenFailure,
    keys::{Algorithm, PrivateKey, PrivateKeyWithHashAlg},
};
use serde_json::Value;
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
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

    use bytes::Bytes;
    use gatekeeper::{audit::Kind, config::Config};
    use gk_client::profile::{Profile, Profiles};
    use gk_proto::{
        JOIN_USER, TUNNEL_PORT, TUNNEL_ZSTD_HOST,
        compress::{CLIENT_WINDOW_LOG, ZstdStream},
        crypto,
    };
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

    use super::harness::{Server, audit as audit_of, in_time, new_key, refusal, until};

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

    #[derive(Clone, Copy)]
    pub enum Open {
        Tcp(&'static str, u32),
        Session,
        Forward,
        X11,
        Socket,
        SocketForward,
    }

    pub async fn assert_tunnel_refused(
        server: &Server,
        username: &str,
        open: Open,
        expected: &str,
    ) {
        let key = new_key();
        if username != JOIN_USER {
            server.add_key(username, &key, false).await;
        }
        let login = if username == JOIN_USER {
            username.to_owned()
        } else {
            format!("a/{username}")
        };
        let (ssh, is_accepted) = log_in(server.running().address(), &login, &key, 65536).await;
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
            (Open::Forward | Open::SocketForward, Some(russh::Error::RequestDenied)) => true,
            (_, Some(russh::Error::ChannelOpenFailure(reason))) => {
                *reason == ChannelOpenFailure::AdministrativelyProhibited
            }
            _ => false,
        };
        assert!(is_prohibited, "{username}: {error:?}");
        let realm = server.realm(if username == JOIN_USER {
            "service"
        } else {
            "a"
        });
        let entry = audit_of(&realm, Kind::TunnelRefused)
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

    /// Opens `limit` channels across `hosts`, sees the next one on each refused, and closes them
    /// while their requests still wait to be answered. The client's window has to be 0.
    pub async fn check_channel_limit(client: &Handle<AnyServer>, hosts: &[&str], limit: usize) {
        let open = |host| client.channel_open_direct_tcpip(host, TUNNEL_PORT, "127.0.0.1", 1);
        let mut channels = Vec::with_capacity(limit);
        for index in 0..limit {
            let host = hosts[index % hosts.len()];
            channels.push((host, open(host).await.expect("below the limit")));
        }
        for &host in hosts {
            let refused = open(host).await.err();
            assert!(
                matches!(
                    refused,
                    Some(russh::Error::ChannelOpenFailure(
                        ChannelOpenFailure::ResourceShortage
                    ))
                ),
                "{host}: {refused:?}"
            );
        }

        // Every task now waits on the 0 window for room to answer.
        let mut request = b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n".to_vec();
        request.resize(64 * 1024, 0);
        let request = Bytes::from(request);
        for (host, channel) in channels {
            if host == TUNNEL_ZSTD_HOST {
                let mut stream =
                    ZstdStream::new(channel.into_stream(), CLIENT_WINDOW_LOG).expect("zstd stream");
                stream.write_all(&request).await.expect("sends");
                stream.flush().await.expect("flushes");
            } else {
                channel
                    .data_bytes(Bytes::clone(&request))
                    .await
                    .expect("sends");
                channel.close().await.expect("closes");
            }
        }
        let mut reopened = Vec::with_capacity(limit);
        for index in 0..limit {
            let host = hosts[index % hosts.len()];
            let what = format!("{host}: a closed channel is free again");
            reopened.push(Box::pin(until(&what, async || open(host).await.ok())).await);
        }
        assert_eq!(reopened.len(), limit);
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
        assert!(output.contains(r#"["a", "a-admin"]"#), "{output}");
        let output = run(&[&connect[..], &["x"]].concat(), folder, "").await;
        let output = output.expect_err("an unknown name");
        assert!(output.contains("there is no such connection"), "{output}");
        let admin = [&connect[..], &["a-admin"]].concat();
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
        let output = run(&[&connect[..], &["a"]].concat(), folder, "").await;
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
        stream.flush().await.expect("flushed");
        let mut answer = String::new();
        in_time("the answer", stream.read_to_string(&mut answer))
            .await
            .expect("readable");
        answer
    }

    /// Reads one HTTP/1.1 response with a `content-length` header on a keep-alive stream without
    /// waiting for EOF.
    pub async fn read_response(stream: &mut (impl AsyncRead + Unpin)) -> String {
        let mut data = Vec::new();
        let mut buf = [0u8; 1024];
        let head_end = loop {
            let n = in_time("response head", stream.read(&mut buf))
                .await
                .expect("readable");
            assert!(n > 0, "unexpected EOF before HTTP head");
            data.extend_from_slice(&buf[..n]);
            if let Some(pos) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
        };
        let head = std::str::from_utf8(&data[..head_end]).expect("UTF-8 head");
        let len: usize = head
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse().expect("length"))
            })
            .expect("content-length");
        while data.len() < head_end + len {
            let n = in_time("response body", stream.read(&mut buf))
                .await
                .expect("readable");
            assert!(n > 0, "unexpected EOF in HTTP body");
            data.extend_from_slice(&buf[..n]);
        }
        String::from_utf8(data).expect("UTF-8 response")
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

        /// The soft and the hard limit of open files.
        #[cfg(target_os = "linux")]
        pub async fn open_files(&self) -> [String; 2] {
            let id = self.child.id().expect("it runs");
            let limits = tokio::fs::read_to_string(format!("/proc/{id}/limits"));
            let limits = limits.await.expect("readable");
            let mut lines = limits.lines();
            let limits = lines.find_map(|line| line.strip_prefix("Max open files"));
            let mut limits = limits.expect("a line").split_whitespace();
            [(); 2].map(|()| limits.next().expect("a limit").to_owned())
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
        let program = env!("CARGO_BIN_EXE_gatekeeper");
        let mut command = if cfg!(target_os = "linux") {
            // With few open files, as a service may be started.
            let mut shell = Command::new("sh");
            shell.args(["-c", "ulimit -Sn 256 && exec \"$0\" \"$@\"", program]);
            shell
        } else {
            Command::new(program)
        };
        let mut child = command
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

/// The command line from `init` on, and what one tenant may see of another.
#[cfg(test)]
pub mod realms {
    use std::{
        net::{Ipv4Addr, SocketAddr},
        path::Path,
        sync::Arc,
    };

    use gatekeeper::{
        audit::Actor,
        config::Config,
        files,
        realm::Realm,
        state::AppState,
        store::{
            groups::{self, NewGroup},
            users::{self, UserUpdate},
        },
    };
    use gk_policy::{BlockSettings, Target};
    use gk_proto::invite::Invite;
    use http::Method;
    use jiff::Timestamp;
    use rusqlite::Transaction;
    use serde_json::Value;

    use super::{
        harness::{
            Client, Server,
            gateway::{Gateway, require_tokens, set_token},
            write,
        },
        raw::{Process, configure, run},
    };

    /// A new server with the tenant `a`, in which `root` is a user, running as a process of its own.
    /// Returns it with the invite that `init` printed and its config.
    pub async fn init_and_serve(folder: &Path) -> (Process, Invite, Config) {
        let file = folder.join("gatekeeper.toml");
        let init = [
            "init",
            "--public-address",
            "127.0.0.1:1",
            "--organization",
            "Tenant a",
            "--tenant",
            "a",
            "--admin",
            "anna",
        ];
        let output = run(&init, folder, "").await.expect("a new server");
        let invites: Vec<_> = output.lines().filter(|l| l.starts_with("gk")).collect();
        let [invite] = invites[..] else {
            panic!("one invite: {output}")
        };
        configure(&file, |config| {
            config.listen = (Ipv4Addr::LOCALHOST, 0).into();
        });
        let mut serve = Process::start(&["serve"], folder, "").await;
        let address = serve.line("Listening on ").await;
        let address: SocketAddr = address.parse().expect("an address");
        configure(&file, |config| {
            config.public_address = address.to_string().parse().expect("valid");
        });
        // The port was not known when it was created.
        let mut invite = Invite::decode(invite).expect("valid");
        invite.port = address.port();

        let config = Config::load(&file).expect("valid");
        let tenant = files::database(&config, Realm::Tenant(1)).expect("opens beside the server");
        let add = |t: &Transaction<'_>| {
            let new = ("root", "", None);
            users::create(t, Timestamp::now(), Actor::default(), new, None)
        };
        tenant.write(add).await.expect("a new user");
        (serve, invite, config)
    }

    /// The invite that the command prints. It writes to a database that the server has open too.
    pub async fn invite_in(folder: &Path, args: &[&str]) -> String {
        let output = run(args, folder, "").await.expect("a known user");
        let invite = output.lines().find(|line| line.starts_with("gk2_"));
        invite.expect("an invite").to_owned()
    }

    /// The answer to `GET`; what is not JSON is a string.
    pub async fn json(client: &Client, path: &str) -> Value {
        let answer = client.request(Method::GET, path).send().await;
        let answer = answer.expect("an answer");
        assert_eq!(answer.status(), 200, "{path}");
        let body = answer.text().await.expect("a complete body");
        serde_json::from_str(&body).unwrap_or(Value::String(body))
    }

    /// The ids and kinds of all entries in the log of the realm.
    pub async fn log_of(state: &AppState) -> Vec<(i64, String)> {
        write(state, |t| {
            let mut entries = t.prepare("SELECT id, kind FROM audit_event ORDER BY id")?;
            let entries = entries.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            Ok(entries.collect::<rusqlite::Result<_>>()?)
        })
        .await
    }

    /// Gives the realm one of everything, all named `mark`. Its first user gets it.
    pub async fn fill(server: Server, state: &Arc<AppState>, mark: &'static str) -> Server {
        let gateway = Gateway::in_realm(server, Arc::clone(state), mark).await;
        let nowhere = (Ipv4Addr::LOCALHOST, 1).into();
        let endpoint = gateway.endpoint(mark, nowhere, |new| new.enabled = false);
        gateway.model(mark, &[endpoint.await]).await;
        let user = (Target::User { user_id: 1 }, BlockSettings::default());
        gateway.policy(vec![user, gateway.pool()], &[(0, 1)]).await;
        require_tokens(state, gateway.provider, true).await;
        set_token(state, 1, gateway.provider, "sk-alice").await;
        write(state, move |t| {
            let (now, by) = (Timestamp::now(), Actor::default());
            let update = UserUpdate {
                display_name: mark.to_owned(),
                enabled: true,
                ends_at: None,
            };
            users::update(t, now, by, 1, &update)?;
            let group = NewGroup {
                name: mark.to_owned(),
                user_ids: vec![1],
            };
            groups::create(t, now, by, &group)?;
            t.execute("UPDATE policy SET name = ?1", [mark])?;
            t.execute(
                "INSERT INTO usage (ts, user_id, username, key_id, model_id, model_name, \
                 provider_name, api, status, duration_ms, queued_ms, tok_in, tok_cache_read, \
                 tok_cache_write, tok_out, cost_nusd, estimated, conn_id, ip, bytes_in, bytes_out, \
                 global) VALUES (5, 1, 'alice', 1, 1, ?1, ?1, 'chat', 200, 5, 0, 10, 0, 0, 20, 30, \
                 0, 7, '192.0.2.1', 1, 1, 0)",
                [mark],
            )?;
            Ok(())
        })
        .await;
        gateway.server
    }
}

/// How long a connection that has to end may last.
const SECOND: Duration = Duration::from_secs(1);

async fn disable(server: &Server, user_id: i64) {
    let update = UserUpdate {
        display_name: String::new(),
        enabled: false,
        ends_at: None,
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
        .arg("a/alice@127.0.0.1")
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

        let send_404 = async |request: &str, expected_body: &str| {
            let local = client.tunnel.local_addr().expect("bound");
            let local = TcpStream::connect(local).await.expect("connects");
            let answer = exchange(local, request).await;
            assert!(answer.starts_with("HTTP/1.1 404 "), "{answer}");
            let (_, body) = answer.split_once("\r\n\r\n").expect("HTTP headers");
            assert_eq!(body, expected_body);
        };
        for _ in 0..2 {
            send_404(
                REQUEST,
                r#"{"error":{"message":"Not found.","type":"invalid_request_error","param":null,"code":"not_found"}}"#,
            )
            .await;
        }
        let mut sent = REQUEST.len() * 2;
        if n == 1 {
            let payload = format!(r#"{{"model":"missing","pad":"{}"}}"#, "x".repeat(16 << 10));
            let request = format!(
                "POST /v1/chat/completions HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                payload.len()
            );
            send_404(
                &request,
                r#"{"error":{"message":"The model does not exist or you do not have access to it.","type":"invalid_request_error","param":null,"code":"model_not_found"}}"#,
            )
            .await;
            sent += request.len();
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
        let bytes_in = closed["bytes_in"].as_u64().expect("bytes_in");
        let bytes_out = closed["bytes_out"].as_u64().expect("bytes_out");
        assert!(bytes_in > 0 && bytes_out > 0, "{closed}");
        if n == 1 {
            assert!(
                bytes_in < (sent / 2) as u64,
                "expected compressed bytes_in ({bytes_in}) < half of {sent}"
            );
        }
    }
    server.stop().await;
}

#[tokio::test]
async fn an_invite_registers_one_key_of_its_kind() {
    let server = Server::start().await;
    let dir = tempfile::tempdir().expect("temp dir");
    let join = async |invite: &Invite, passphrase| {
        Box::pin(join(invite, new_profile(dir.path()), None, passphrase)).await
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
        assert_eq!(profile.username, "a/bob");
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
    let server = Server::start().await;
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
            "ida",
            Open::Tcp(TUNNEL_ZSTD_HOST, 443),
            r#"{"channel":"direct-tcpip","host":"gatekeeper-zstd","port":443}"#,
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
        assert_tunnel_refused(&server, username, open, expected).await;
    }
    server.stop().await;
}

#[tokio::test]
async fn join_cannot_reach_the_zstd_tunnel() {
    let server = Server::start().await;
    assert_tunnel_refused(
        &server,
        JOIN_USER,
        Open::Tcp(TUNNEL_ZSTD_HOST, TUNNEL_PORT),
        r#"{"channel":"direct-tcpip","host":"gatekeeper-zstd","port":80}"#,
    )
    .await;
    server.stop().await;
}

#[tokio::test]
async fn zstd_channel_exchanges_compressed_http_while_plain_stays_uncompressed() {
    let gateway = Gateway::start().await;
    let upstream = Upstream::start().await;
    let gpu = gateway.endpoint("gpu", upstream.address, |_| {}).await;
    gateway.model("m", &[gpu]).await;
    let user_id = gateway.server.user("bob").await;
    gateway
        .policy(
            vec![
                (Target::User { user_id }, BlockSettings::default()),
                gateway.pool(),
            ],
            &[(0, 1)],
        )
        .await;
    let key = new_key();
    gateway.server.add_key("bob", &key, false).await;
    let address = gateway.server.running().address();

    let reply_padding = "~".repeat(16 << 10);
    let reply_body = Bytes::from(format!(
        r#"{{"choices":[{{"message":{{"content":"{reply_padding}"}}}}],"usage":{{"prompt_tokens":1,"completion_tokens":1}}}}"#
    ));
    let reply_len = reply_body.len().to_string();
    upstream.script(
        Reply::default()
            .head(
                200,
                &[
                    ("content-type", "application/json"),
                    ("content-length", &reply_len),
                ],
            )
            .send(Bytes::clone(&reply_body)),
    );

    let request_padding = "x".repeat(16 << 10);
    let request_body =
        format!(r#"{{"model":"m","messages":[{{"role":"user","content":"{request_padding}"}}]}}"#);
    let zstd_request = format!(
        "POST /v1/chat/completions HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{request_body}",
        request_body.len()
    );

    let (ssh, is_accepted) = log_in(address, "a/bob", &key, 65536).await;
    assert!(is_accepted);
    let zstd_channel = ssh
        .channel_open_direct_tcpip(TUNNEL_ZSTD_HOST, TUNNEL_PORT, "127.0.0.1", 1)
        .await
        .expect("zstd channel opens")
        .into_stream();
    let zstd_stream = ZstdStream::new(zstd_channel, CLIENT_WINDOW_LOG).expect("zstd stream");
    let zstd_answer = exchange(zstd_stream, &zstd_request).await;
    assert!(zstd_answer.starts_with("HTTP/1.1 200 "), "{zstd_answer}");
    let (_, response_body) = zstd_answer.split_once("\r\n\r\n").expect("HTTP headers");
    assert_eq!(response_body.as_bytes(), reply_body.as_ref());
    let seen = upstream.take_seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(
        seen[0].body.as_ref(),
        request_body.replacen(r#""m""#, r#""up/m""#, 1).as_bytes()
    );
    ssh.disconnect(russh::Disconnect::ByApplication, "", "")
        .await
        .expect("disconnects");

    let closed = gateway
        .server
        .audited(Kind::ConnectionClosed, 1)
        .await
        .remove(0);
    let closed = detail(&closed);
    let bytes_in = closed["bytes_in"].as_u64().expect("bytes_in");
    let bytes_out = closed["bytes_out"].as_u64().expect("bytes_out");
    assert!(
        bytes_in > 0 && bytes_in < zstd_request.len() as u64,
        "expected compressed bytes_in ({bytes_in}) < logical request ({})",
        zstd_request.len()
    );
    assert!(
        bytes_out > 0 && bytes_out < zstd_answer.len() as u64,
        "expected compressed bytes_out ({bytes_out}) < logical response ({})",
        zstd_answer.len()
    );

    let (plain_ssh, is_accepted) = log_in(address, "a/bob", &key, 65536).await;
    assert!(is_accepted);
    let plain_channel = plain_ssh
        .channel_open_direct_tcpip(TUNNEL_HOST, TUNNEL_PORT, "127.0.0.1", 1)
        .await
        .expect("plain channel opens")
        .into_stream();
    let plain_answer = exchange(plain_channel, REQUEST).await;
    assert!(plain_answer.starts_with("HTTP/1.1 404 "), "{plain_answer}");

    gateway.stop().await;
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
    let entry = audit_of(&server.realm("service"), Kind::GuardBlocked)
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

        let state = client.failed().await;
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
    let (ssh, _) = log_in(address, "a/bob", &key, 0).await;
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
    let service = Served::new(server.realm("service"));
    let tenant = Served {
        state: Arc::clone(state),
        router: Router::new().route("/missing", get(handler)),
    };
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await;
    let listener = listener.expect("a free port");
    let address = listener.local_addr().expect("bound");
    let host_key = files::host_key(&state.shared.config).expect("created");
    let ssh = ssh::Server::new(
        Tenants::new(service, [tenant]),
        Router::new(),
        host_key,
        Timing::default(),
        stop.clone(),
    );
    tasks.spawn(ssh::run(Arc::new(ssh), listener, tasks.clone()));

    let (ssh, _) = log_in(address, "a/bob", &key, 65536).await;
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
        .map(|_| {
            let holder = Holder {
                user_id: dave_id,
                key_id: dave_key,
                ends_at: None,
            };
            conns.register(holder, None).expect("below the limit")
        })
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
    for (username, hosts, limit) in [
        (JOIN_USER, &[JOIN_HOST][..], 1),
        ("a/bob", &[TUNNEL_HOST, TUNNEL_ZSTD_HOST][..], 256),
    ] {
        let (ssh, is_accepted) = log_in(address, username, &key, 0).await;
        assert!(is_accepted, "{username}");
        Box::pin(check_channel_limit(&ssh, hosts, limit)).await;
    }
    server.stop().await;
}

#[tokio::test]
async fn zstd_channels_are_limited_per_key_across_connections() {
    async fn open(
        ssh: &russh::client::Handle<raw::AnyServer>,
        host: &str,
    ) -> Result<russh::Channel<russh::client::Msg>, Box<russh::Error>> {
        ssh.channel_open_direct_tcpip(host, TUNNEL_PORT, "127.0.0.1", 1)
            .await
            .map_err(Box::new)
    }

    let server = Server::start().await;
    let [bob_key1, bob_key2] = [(); 2].map(|()| new_key());
    server.add_key("bob", &bob_key1, false).await;
    server.add_key("bob", &bob_key2, false).await;
    let address = server.running().address();

    let (conn1, ok1) = log_in(address, "a/bob", &bob_key1, 0).await;
    let (conn2, ok2) = log_in(address, "a/bob", &bob_key1, 0).await;
    let (conn3, ok3) = log_in(address, "a/bob", &bob_key1, 0).await;
    let (other_key, ok_other) = log_in(address, "a/bob", &bob_key2, 0).await;
    assert!(ok1 && ok2 && ok3 && ok_other);

    let mut channels = Vec::with_capacity(MAX_ZSTD_CHANNELS);
    for conn in [&conn1, &conn2] {
        for _ in 0..(MAX_ZSTD_CHANNELS / 2) {
            channels.push(open(conn, TUNNEL_ZSTD_HOST).await.expect("below limit"));
        }
    }

    // 513th zstd channel on a third connection of the same key is refused and audited.
    let refused = open(&conn3, TUNNEL_ZSTD_HOST).await.err();
    assert!(
        matches!(
            refused.as_deref(),
            Some(russh::Error::ChannelOpenFailure(
                ChannelOpenFailure::ResourceShortage
            ))
        ),
        "expected ResourceShortage at 513th zstd channel: {refused:?}"
    );
    let entry = server
        .audited(Kind::TunnelRefused, 1)
        .await
        .pop()
        .expect("audited");
    assert_eq!(
        (
            entry.severity.as_ref(),
            entry.username.as_deref(),
            entry.detail.as_str()
        ),
        (
            "warning",
            Some("bob"),
            r#"{"channel":"direct-tcpip","host":"gatekeeper-zstd","port":80}"#
        )
    );

    // Plain channels and the same user's other key are not affected.
    let plain = open(&conn3, TUNNEL_HOST).await.expect("plain not counted");
    let other = open(&other_key, TUNNEL_ZSTD_HOST)
        .await
        .expect("another key of the same user is not affected");

    // Closing one zstd channel frees a permit even after data was written on a 0-window channel.
    let freed = channels.pop().expect("512 open");
    let mut stream = ZstdStream::new(freed.into_stream(), CLIENT_WINDOW_LOG).expect("zstd stream");
    stream
        .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .await
        .expect("sent");
    stream.flush().await.expect("flushed");
    drop(stream);

    let reopened = Box::pin(until("a closed zstd channel is free again", async || {
        open(&conn3, TUNNEL_ZSTD_HOST).await.ok()
    }))
    .await;
    let refused_again = open(&conn3, TUNNEL_ZSTD_HOST).await.err();
    assert!(
        matches!(
            refused_again.as_deref(),
            Some(russh::Error::ChannelOpenFailure(
                ChannelOpenFailure::ResourceShortage
            ))
        ),
        "limit holds again: {refused_again:?}"
    );
    drop((
        reopened, channels, plain, other, conn1, conn2, conn3, other_key,
    ));
    server.stop().await;
}

#[tokio::test]
async fn idle_channels_close_cleanly_as_eof() {
    let server = Server::start_with(
        Timing {
            http_idle: Duration::from_secs(2),
            ..Timing::default()
        },
        |_| {},
    )
    .await;
    let key = new_key();
    server.add_key("bob", &key, false).await;

    // Local TCP keep-alive through gk-client closes cleanly on idle, and a fresh connection works.
    let bob = server.client("bob", Arc::clone(&key));
    bob.connected().await;
    let local_addr = bob.tunnel.local_addr().expect("bound");
    let mut local = TcpStream::connect(local_addr).await.expect("connects");
    local
        .write_all(b"GET /missing HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .await
        .expect("sent");
    let local_resp = read_response(&mut local).await;
    assert!(local_resp.starts_with("HTTP/1.1 404 "), "{local_resp}");
    let mut buf = [0u8; 64];
    let n = in_time("local idle EOF", local.read(&mut buf))
        .await
        .expect("clean EOF");
    assert_eq!(n, 0);
    let next = in_time("next request", bob.request(Method::GET, "/missing").send())
        .await
        .expect("succeeds");
    assert_eq!(next.status(), 404);

    bob.tunnel.stop().await;
    server.stop().await;
}

#[tokio::test]
async fn a_connection_that_may_only_join_sends_little() {
    let server = Server::start().await;
    let key = new_key();
    server.add_key("bob", &key, false).await;
    let address = server.running().address();
    let request = |size: usize| {
        let head =
            "POST /missing HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: ";
        let fixed = head.len() + "\r\n\r\n".len();
        let digits = (size - fixed).ilog10() as usize + 1;
        let body_len = size - fixed - digits;
        let req = format!("{head}{body_len}\r\n\r\n{}", "x".repeat(body_len));
        assert_eq!(req.len(), size);
        req
    };
    let half = 32 << 10;
    for (username, host, size, is_extended, is_served) in [
        (JOIN_USER, "join", half, false, true),
        (JOIN_USER, "join", half + 1, false, false),
        (JOIN_USER, "join", 1 << 10, true, false),
        ("a/bob", "gatekeeper", half + 1, true, true),
    ] {
        let case = format!("{username}, {size} bytes more, extended: {is_extended}");
        let (ssh, is_accepted) = log_in(address, username, &key, 65536).await;
        assert!(is_accepted, "{case}");
        let open = || ssh.channel_open_direct_tcpip(host, 80, "127.0.0.1", 1);
        let first = open().await.expect("a free channel").into_stream();
        let first = exchange(first, &request(half)).await;
        assert!(first.starts_with("HTTP/1.1 404 "), "{case}: {first}");

        // What was sent on the first channel still counts.
        let mut second = Box::pin(until("a free channel", async || open().await.ok())).await;
        if is_extended {
            second.extended_data_bytes(1, "x").await.expect("sent");
        }
        let payload = if !is_served && !is_extended {
            // Reach MAX_JOIN_DATA on channel 2, then send one incomplete byte on channel 3 so
            // hyper cannot reply before Handler::data sees byte 65,537 and closes the session.
            let answer = exchange(second.into_stream(), &request(half)).await;
            assert!(answer.starts_with("HTTP/1.1 404 "), "{case}: {answer}");
            second = Box::pin(until("a free channel", async || open().await.ok())).await;
            String::from("G")
        } else {
            request(size)
        };
        // Fails when the server has hung up already.
        let _ = second.data_bytes(payload).await;
        let mut answer = String::new();
        let mut second = second.into_stream();
        let read = in_time(&case, second.read_to_string(&mut answer)).await;
        read.expect("readable");
        assert_eq!(answer.starts_with("HTTP/1.1 404 "), is_served, "{case}");
        if !is_served {
            until(&case, async || ssh.is_closed().then_some(())).await;
        }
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
    let clients = [(); 5].map(|()| async {
        let (mut ssh, is_accepted) = log_in(address, JOIN_USER, &weak, 65536).await;
        let again = PrivateKeyWithHashAlg::new(Arc::clone(&weak), None);
        let again = ssh.authenticate_publickey(JOIN_USER, again).await;
        [is_accepted, again.expect("an answer").success()]
    });
    assert_eq!(join_all(clients).await, [[false; 2]; 5]);
    let service = server.realm("service");
    service.audit.flush();
    let refused = audit_of(&service, Kind::LoginRefused).await;
    assert!(refused.len() <= 2, "{refused:?}");
    assert_eq!(refused.iter().map(|entry| entry.count).sum::<i64>(), 10);
    let [burst] = &audit_of(&service, Kind::LoginBurst).await[..] else {
        panic!("one burst")
    };
    assert_eq!(
        (burst.severity.as_ref(), burst.ip.as_deref()),
        ("warning", Some("127.0.0.1"))
    );
    assert_eq!(burst.detail, r#"{"attempts":10,"by":"ip"}"#);
    server.stop().await;
}

/// The first entry about a connection that was dropped before its login.
async fn dropped(server: &Server) -> Record {
    let service = server.realm("service");
    until("a dropped connection", async || {
        audit_of(&service, Kind::LoginPreauthDropped).await.pop()
    })
    .await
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
    for n in 1..=32 {
        let mut stream = TcpStream::connect(address).await.expect("connects");
        assert_eq!(
            greeting(&mut stream).await > 0,
            n < 32,
            "number {n} beside the joining one"
        );
        silent.push(stream);
    }
    let dropped = dropped(&server).await;
    assert_eq!(dropped.detail, r#"{"reason":"ip_limit"}"#);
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
    let server = Server::start_with(
        Timing {
            login_deadline,
            ..Timing::default()
        },
        |_| {},
    )
    .await;
    let since = Instant::now();
    let address = server.running().address();
    let (idle, is_accepted) = log_in(address, JOIN_USER, &new_key(), 65536).await;
    assert!(is_accepted, "any key");
    until("the end of the idle one", async || {
        idle.is_closed().then_some(())
    })
    .await;
    assert!(since.elapsed() >= login_deadline, "{:?}", since.elapsed());
    let dropped = self::dropped(&server).await;
    assert_eq!(dropped.detail, r#"{"reason":"timeout"}"#);
    server.stop().await;
}

#[tokio::test]
async fn the_invite_of_init_makes_a_service_admin_and_a_later_one_a_tenant_admin() {
    let dir = tempfile::tempdir().expect("temp dir");
    let folder = dir.path();
    let (serve, of_init, _) = init_and_serve(folder).await;
    let of_tenant = invite_in(folder, &["invite", "a/root", "--admin"]).await;
    let old = of_tenant.replacen("gk2_", "gk1_", 1);
    let output = run(&["join", &old, "--dir", "client"], folder, "").await;
    let output = output.expect_err("of another version");
    assert!(
        output.contains("from an older version of GateKeeper"),
        "{output}"
    );

    for (invite, name, login) in [
        (of_init.encode(), "service", "service/anna"),
        (of_tenant, "tenant", "a/root"),
    ] {
        let args = ["join", &invite, "--dir", "client", "--profile", name];
        let output = run(&args, folder, "secret").await.expect("joins");
        assert!(output.contains(&format!("Joined as {login}.")), "{output}");
    }
    let profiles = Profiles::open(&folder.join("client")).expect("saved");
    let mut clients = Vec::new();
    for profile in profiles.list() {
        let key = load_key(profile, Some("secret")).expect("the right passphrase");
        let profile = Profile {
            bind_port: 0,
            ..profile.clone()
        };
        clients.push(Client::new(Tunnel::start(profile, key)));
    }
    for (client, (name, role)) in clients.iter().zip([("anna", "service"), ("root", "admin")]) {
        client.connected().await;
        let me = json(client, "/gatekeeper/api/me").await;
        assert_eq!((&me["username"], &me["role"]), (&name.into(), &role.into()));
    }
    // A service admin has no models.
    for (path, of_tenant) in [("/v1/models", 200), ("/gatekeeper/skill.md", 200)] {
        let mut statuses = Vec::new();
        for client in &clients {
            let answer = client.request(Method::GET, path).send().await;
            statuses.push(answer.expect("an answer").status().as_u16());
        }
        assert_eq!(statuses, [404, of_tenant], "{path}");
    }
    serve.stop().await;
}

#[tokio::test]
async fn tenants_with_the_same_names_and_ids_see_only_their_own() {
    let mut server = Server::start().await;
    let b = server.tenant("b").await;
    let a = Arc::clone(server.state());
    let marks = ["only-in-a", "only-in-b"];
    let mut clients = Vec::new();
    for (state, tenant, mark) in [(&a, "a", marks[0]), (&b, "b", marks[1])] {
        let login = format!("{tenant}/alice");
        assert_eq!(server.user(&login).await, 1, "equal ids");
        clients.push(server.connect(&login, true).await);
        server = fill(server, state, mark).await;
    }

    let before = log_of(&b).await;
    let mut keys = Vec::new();
    for state in [&a, &b] {
        keys.push(write(state, |t| Ok(keys::list(t, 1)?[0].fingerprint.clone())).await);
    }
    // Whether an answer has the mark of its own tenant.
    for (path, is_marked) in [
        ("me", true),
        ("me/models", true),
        ("me/usage?from=0&to=9&bucket=day", false),
        ("me/keys", false),
        ("me/tokens", true),
        ("admin/users", true),
        ("admin/users/1/keys", false),
        ("admin/users/1/tokens", true),
        ("admin/groups", true),
        ("admin/providers", true),
        ("admin/models", true),
        ("admin/policies", true),
        ("admin/usage?from=0&to=9&bucket=day&group_by=model", true),
        ("admin/audit", true),
        ("admin/audit.jsonl", true),
        ("admin/access-review", true),
        ("admin/access-review.csv", true),
        ("admin/settings", false),
    ] {
        let answers = [
            json(&clients[0], &format!("/gatekeeper/api/{path}")).await,
            json(&clients[1], &format!("/gatekeeper/api/{path}")).await,
        ];
        for (own, foreign) in [(0, 1), (1, 0)] {
            let answer = answers[own].to_string();
            assert_eq!(answer.contains(marks[own]), is_marked, "{path}: {answer}");
            let is_foreign = [marks[foreign], &keys[foreign]].map(|text| answer.contains(text));
            assert_eq!(is_foreign, [false, false], "{path}: {answer}");
        }
    }
    let change = user_change(false, None);
    let other = server.connect("a/bob", false).await;
    let bob = server.user("a/bob").await;
    let disabled = clients[0]
        .request(Method::PUT, &format!("/gatekeeper/api/admin/users/{bob}"))
        .header("x-gatekeeper-csrf", "1")
        .body(change.to_string());
    let disabled = disabled.send().await.expect("an answer");
    assert_eq!(disabled.status(), 200);
    other.failed().await;
    assert_eq!(log_of(&b).await, before);

    // A sealed key is of no use in another database, although all ids are the same.
    let sealed = "SELECT api_key_enc FROM endpoint WHERE id = 1";
    let sealed: String = write(&a, move |t| Ok(t.query_row(sealed, [], |r| r.get(0))?)).await;
    for (state, is_usable) in [(&a, true), (&b, false)] {
        let (cipher, sealed) = (state.cipher.clone(), sealed.clone());
        let upstream = write(state, move |t| {
            t.execute(
                "UPDATE endpoint SET api_key_enc = ?1, auth_style = 'bearer'",
                [sealed],
            )?;
            Ok(providers::upstream(t, &cipher, 1).is_ok())
        });
        assert_eq!(upstream.await, is_usable);
    }
    server.stop().await;
}

#[tokio::test]
async fn a_login_is_checked_in_the_realm_that_it_names() {
    let server = Server::start().await;
    let b = server.tenant("b").await;
    server.user("b/alice").await;
    let key = new_key();
    server.add_key("a/alice", &key, true).await;
    let everyday = new_key();
    server.add_key("service/anna", &everyday, false).await;
    let service = server.realm("service");
    let a = server.realm("a");
    for (login, key, log, reason, known, target) in [
        ("b/alice", &key, &b, "unknown_key", None, "alice"),
        (
            "service/alice",
            &key,
            &service,
            "unknown_key",
            None,
            "service/alice",
        ),
        (
            "ghost/alice",
            &key,
            &service,
            "unknown_tenant",
            None,
            "ghost/alice",
        ),
        (
            "service/anna",
            &everyday,
            &service,
            "not_an_admin_key",
            Some("service/anna"),
            "service/anna",
        ),
    ] {
        let state = server.client(login, Arc::clone(key));
        let state = state.failed().await;
        let TunnelState::Failed {
            reason: message, ..
        } = state
        else {
            panic!("{state:?}")
        };
        // The client cannot tell them apart.
        assert_eq!(message, ClientError::LoginRejected.to_string(), "{login}");
        let entry = audit_of(log, Kind::LoginRefused)
            .await
            .pop()
            .expect("audited");
        assert_eq!(detail(&entry), serde_json::json!({ "reason": reason }));
        assert_eq!(
            (
                entry.username.as_deref(),
                entry.target.as_deref(),
                entry.user_id
            ),
            (known, Some(target), None),
            "{login}"
        );
    }
    assert_eq!(audit_of(&b, Kind::LoginRefused).await.len(), 1);
    assert_eq!(audit_of(&a, Kind::LoginRefused).await.len(), 0);

    server.client("a/alice", key).connected().await;
    let anna = server.connect("service/anna", true).await;
    let login = audit_of(&service, Kind::LoginAccepted).await.remove(0);
    let who = (login.username.as_deref(), login.user_id);
    assert_eq!(who, (Some("service/anna"), None));
    assert_eq!(audit_of(&a, Kind::LoginAccepted).await.len(), 1);
    drop(anna);

    // One more than the tenant may have. It is tried again later.
    server.change_tenant("b", "max_connections = 1").await;
    let _first = server.connect("b/bob", false).await;
    let second = new_key();
    server.add_key("b/bob", &second, false).await;
    let second = server.client("b/bob", second);
    let is_settled = |state: &TunnelState| *state != TunnelState::Connecting;
    let state = second.reached("refused", is_settled).await;
    assert!(!is_failed(&state), "{state:?}");
    let refused = audit_of(&b, Kind::LoginRefused)
        .await
        .pop()
        .expect("audited");
    assert_eq!(detail(&refused)["reason"], "tenant_connections");
    server.stop().await;
}

#[tokio::test]
async fn a_shutdown_leaves_every_database_and_the_export_complete() {
    let folder = tempfile::tempdir().expect("temp dir");
    let data = folder.path().join("data");
    let server = Server::start_with(Timing::default(), |config| config.data_dir = data).await;
    server.tenant("b").await;
    let config = server.state().shared.config.clone();
    let logins = ["service/anna", "a/alice", "b/alice"];
    let clients = join_all(logins.map(|login| server.connect(login, true))).await;
    server.stop().await;
    drop(clients);
    let exported = tokio::fs::read_to_string(config.audit_file.as_ref().expect("on"));
    let exported = exported.await.expect("the export file");
    let lines: Vec<Value> = exported
        .lines()
        .map(|line| serde_json::from_str(line).expect("JSON"))
        .collect();
    for (realm, tenant) in [
        (Realm::Service, Value::Null),
        (Realm::Tenant(1), "a".into()),
        (Realm::Tenant(2), "b".into()),
    ] {
        let path = database_path(&config, realm);
        assert!(!path.with_extension("db-wal").exists(), "{realm:?}: closed");
        let conn = rusqlite::Connection::open(path).expect("opens");
        let entries = audit::verify(&conn).expect("readable").expect("one chain");
        let query = "SELECT detail ->> 'reason' FROM audit_event ORDER BY id DESC LIMIT 1";
        let last: Option<String> = conn
            .query_row(query, [], |row| row.get(0))
            .expect("entries");
        assert_eq!(last.as_deref(), Some("shutdown"), "{realm:?}");
        let of_realm = lines.iter().filter(|line| line["tenant"] == tenant).count();
        assert_eq!(of_realm as u64, entries, "{realm:?}");
    }
}

#[tokio::test]
async fn the_command_line_leads_from_init_to_a_request() {
    let dir = tempfile::tempdir().expect("temp dir");
    let folder = dir.path();
    let (serve, _, config) = init_and_serve(folder).await;
    #[cfg(target_os = "linux")]
    {
        let [soft, hard] = serve.open_files().await;
        assert_eq!(soft, hard, "each tenant and each connection needs some");
    }
    let invite = async |args: &[&str]| invite_in(folder, args).await;
    let everyday = invite(&["invite", "a/root"]).await;
    let admin = invite(&["invite", "a/root", "--admin"]).await;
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
    assert!(output.contains("Joined as a/root."), "{output}");
    assert!(output.contains("You are joining Tenant a\n"), "{output}");
    assert!(output.contains(&next("a")), "{output}");
    let output = join(&[&admin], "").await.expect_err("no passphrase");
    assert!(output.contains("a passphrase is required"), "{output}");
    let output = join(&[&admin], "secret")
        .await
        .expect("the invite is unused");
    assert!(output.contains(&next("a-admin")), "{output}");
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
    let unsaved = invite(&["invite", "a/root"]).await;
    let output = run(&["join", &unsaved, "--dir", "broken"], folder, "").await;
    let output = output.expect_err("not saved");
    assert!(output.contains("the invite is used up"), "{output}");

    // Only on Linux can a test move the default folder.
    if cfg!(target_os = "linux") {
        let unused = invite(&["invite", "a/root"]).await;
        let output = run(&["join", &unused], folder, "").await.expect("joins");
        assert!(output.ends_with("connect --profile \"a\"\n"), "{output}");
    }

    // Next to the two saved connections, a further one gets a port of its own.
    std::fs::create_dir(folder.join("third")).expect("created");
    let saved = folder.join("client/client.toml");
    std::fs::copy(saved, folder.join("third/client.toml")).expect("copied");
    let code = invite(&["invite", "a/root"]).await;
    let args = ["join", &code, "--dir", "third", "--profile", "third"];
    run(&args, folder, "").await.expect("joins");
    let third = Profiles::open(&folder.join("third")).expect("saved");
    assert_eq!(third.list()[2].bind_port, 8082);

    Box::pin(check_connect(folder)).await;

    let log = rusqlite::Connection::open(database_path(&config, Realm::Tenant(1))).expect("opens");
    let entries = audit::verify(&log).expect("readable").expect("one chain");
    assert!(entries >= 7, "{entries}");
    serve.stop().await;
}

#[tokio::test]
async fn without_a_terminal_a_seat_code_needs_the_whole_person_before_anything_is_registered() {
    let dir = tempfile::tempdir().expect("temp dir");
    let folder = dir.path();
    let (serve, of_init, config) = init_and_serve(folder).await;
    let tenant = files::database(&config, Realm::Tenant(1)).expect("opens beside the server");
    let code = tenant.write(|t| {
        let now = Timestamp::now();
        let new = NewSeats {
            seats: 1,
            expires_at: now.as_millisecond() + 60_000,
            access_ends_at: None,
            group_ids: Vec::new(),
        };
        seats::create(t, now, Actor::default(), &new)
    });
    let code = code.await.expect("a new code");
    let invite = Invite {
        tenant: "a".to_owned(),
        code,
        kind: InviteFor::Seat,
        ..of_init
    };
    let invite = invite.encode();
    let who = [
        "--first-name",
        "Carol",
        "--last-name",
        "Jones",
        "--username",
        "carol",
    ];
    let join = async |who: &[&str]| {
        let args = [&["join", &invite, "--dir", "client"], who].concat();
        run(&args, folder, "").await
    };
    let users = async || tenant.read(users::count).await.expect("a valid query");
    for missing in [0, 2, 4] {
        let mut who = who.to_vec();
        who.drain(missing..missing + 2);
        let output = join(&who).await.expect_err("incomplete");
        assert!(
            output.contains("--first-name, --last-name and --username"),
            "{output}"
        );
    }
    let taken = [&who[..5], &["root"]].concat();
    let output = join(&taken).await.expect_err("there is a root");
    assert!(output.contains("already taken"), "{output}");
    assert_eq!(users().await, 1);
    let output = join(&who).await.expect("the seat is free");
    assert!(output.contains("You are joining Tenant a\n"), "{output}");
    assert!(output.contains("Joined as a/carol."), "{output}");
    assert_eq!(users().await, 2);

    let person = invite_in(folder, &["invite", "a/root"]).await;
    let args = [
        &["join", &person, "--dir", "client", "--profile", "b"],
        &who[..],
    ]
    .concat();
    let output = run(&args, folder, "").await.expect_err("it names root");
    assert!(output.contains("names the user already"), "{output}");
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
