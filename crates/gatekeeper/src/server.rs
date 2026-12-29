//! Starting and stopping the server, and the files in its data folder.

use std::{fs, net::SocketAddr, path::PathBuf, sync::Arc, time::Duration};

use anyhow::Context as _;
use gk_proto::{crypto, private_file};
use jiff::Timestamp;
use russh::keys::{PrivateKey, ssh_key::LineEnding};
use tokio::{net::TcpListener, task::spawn_blocking, time::interval};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use crate::{
    audit::Audit,
    config::Config,
    conns::Conns,
    db::Db,
    join, router,
    seal::Cipher,
    ssh::{self, Routers, Timing},
    state::AppState,
};

/// How often counts of repeated refusals are written.
const AUDIT_INTERVAL: Duration = Duration::from_secs(5);

pub fn database_path(config: &Config) -> PathBuf {
    config.data_dir.join("gatekeeper.db")
}

fn host_key_path(config: &Config) -> PathBuf {
    config.data_dir.join("host.key")
}

fn master_key_path(config: &Config) -> PathBuf {
    config.data_dir.join("master.key")
}

/// Creates the data folder with new keys and an empty database. Never replaces a key.
pub fn create(config: &Config) -> anyhow::Result<()> {
    let folder = &config.data_dir;
    fs::create_dir_all(folder).with_context(|| format!("creating {}", folder.display()))?;
    Cipher::create_key(&master_key_path(config))?;
    let host_key = crypto::generate_key()
        .and_then(|key| key.to_openssh(LineEnding::LF))
        .context("generating the host key")?;
    let path = host_key_path(config);
    private_file::create(&path, host_key.as_bytes())
        .with_context(|| format!("creating the host key {}", path.display()))?;
    Db::open(&database_path(config)).map(drop)
}

pub fn host_key(config: &Config) -> anyhow::Result<PrivateKey> {
    let path = host_key_path(config);
    let context = || format!("loading the host key {}", path.display());
    let key = private_file::read(&path).with_context(context)?;
    PrivateKey::from_openssh(key).with_context(context)
}

/// Opens the database that [`create`] made.
pub fn database(config: &Config) -> anyhow::Result<Db> {
    let path = database_path(config);
    anyhow::ensure!(
        path.is_file(),
        "there is no database at {}, run `gatekeeper init` first",
        path.display()
    );
    Db::open(&path)
}

/// A server that accepts connections. Dropping it leaves the server running.
pub struct Running {
    address: SocketAddr,
    state: Arc<AppState>,
    stop: CancellationToken,
    /// Every task of the server.
    tasks: TaskTracker,
}

/// Starts the server on `config.listen` with the data folder that [`create`] made.
pub async fn start(config: Config) -> anyhow::Result<Running> {
    start_with(config, Timing::default()).await
}

/// [`start`] for tests that cannot wait for the real time limits.
pub async fn start_with(config: Config, timing: Timing) -> anyhow::Result<Running> {
    let (state, host_key) = spawn_blocking(|| load(config)).await??;
    let listen = state.config.listen;
    let listener = TcpListener::bind(listen)
        .await
        .with_context(|| format!("listening on {listen}"))?;
    let address = listener.local_addr().context("reading the own address")?;

    let (stop, tasks) = (CancellationToken::new(), TaskTracker::new());
    let routers = Routers {
        user: router::new(Arc::clone(&state)),
        join: join::router(Arc::clone(&state)),
    };
    let server = ssh::Server::new(Arc::clone(&state), host_key, timing, routers, stop.clone());
    tasks.spawn(ssh::run(Arc::new(server), listener, tasks.clone()));
    tasks.spawn(
        stop.clone()
            .run_until_cancelled_owned(write_audit_counts(Arc::clone(&state))),
    );
    Ok(Running {
        address,
        state,
        stop,
        tasks,
    })
}

fn load(config: Config) -> anyhow::Result<(Arc<AppState>, PrivateKey)> {
    let db = Arc::new(database(&config)?);
    let host_key = host_key(&config)?;
    let state = AppState {
        cipher: Cipher::load(&master_key_path(&config))?,
        config,
        audit: Audit::new(Arc::clone(&db)),
        db,
        conns: Arc::new(Conns::new(Timestamp::now())),
        host_fingerprint: crypto::fingerprint(host_key.public_key()),
    };
    Ok((Arc::new(state), host_key))
}

async fn write_audit_counts(state: Arc<AppState>) {
    let mut ticks = interval(AUDIT_INTERVAL);
    loop {
        ticks.tick().await;
        state.audit.write_due();
    }
}

impl Running {
    pub const fn address(&self) -> SocketAddr {
        self.address
    }

    pub const fn state(&self) -> &Arc<AppState> {
        &self.state
    }

    /// Ends every connection and request, then writes everything that is queued.
    pub async fn shutdown(self) -> anyhow::Result<()> {
        self.stop.cancel();
        self.tasks.close();
        self.tasks.wait().await;
        let state = self.state;
        spawn_blocking(move || {
            state.audit.flush();
            state.db.close();
        })
        .await
        .context("closing the database")
    }
}

#[cfg(test)]
pub mod testing {
    use super::*;

    /// A config for a new server in `dir` on a free port.
    pub fn config(dir: &tempfile::TempDir) -> Config {
        let mut config = Config::new("gate.example:2222".parse().expect("valid"));
        config.listen = "127.0.0.1:0".parse().expect("valid");
        config.data_dir = dir.path().join("data");
        create(&config).expect("an empty folder");
        config
    }

    pub fn state(dir: &tempfile::TempDir) -> Arc<AppState> {
        load(config(dir)).expect("a new data folder").0
    }
}

#[cfg(test)]
#[expect(
    clippy::disallowed_methods,
    reason = "a test lists its folder on its own runtime"
)]
mod tests {
    use std::io;

    use tokio::{
        io::{AsyncReadExt as _, AsyncWriteExt as _},
        net::TcpStream,
        time::timeout,
    };

    use super::*;

    /// Waits until the server closes the connection.
    async fn closed(mut stream: TcpStream) {
        let mut greeting = Vec::new();
        let read = timeout(Duration::from_secs(10), stream.read_to_end(&mut greeting));
        // A reset ends the connection too.
        let _ = read.await.expect("the server hangs up");
    }

    /// Sends messages without a pause until the server closes the connection.
    async fn flood(mut stream: TcpStream) {
        // Lengths of packet and padding, SSH_MSG_IGNORE with no data, padding.
        let ignore = [0, 0, 0, 12, 10, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        let packets = ignore.repeat(8192);
        let flood = async {
            stream.write_all(b"SSH-2.0-flood\r\n").await?;
            loop {
                stream.write_all(&packets).await?;
            }
        };
        let end: Result<io::Result<()>, _> = timeout(Duration::from_secs(10), flood).await;
        end.expect("the server hangs up").expect_err("closed");
    }

    #[tokio::test]
    async fn connections_without_a_login_are_dropped_and_shutdown_writes_every_count() {
        let dir = tempfile::tempdir().expect("temp dir");
        let config = testing::config(&dir);
        let database = database_path(&config);
        let timing = Timing {
            login_deadline: Duration::from_millis(300),
        };
        let running = start_with(config, timing).await.expect("starts");
        let connected = TcpStream::connect(running.address()).await;
        flood(connected.expect("connects")).await;
        let mut silent = Vec::new();
        for _ in 0..7 {
            silent.push(
                TcpStream::connect(running.address())
                    .await
                    .expect("connects"),
            );
        }
        for stream in silent {
            closed(stream).await;
        }
        running.shutdown().await.expect("stops");

        let conn = rusqlite::Connection::open(database).expect("opens");
        let entries: (String, i64, i64) = conn
            .query_row(
                "SELECT group_concat(DISTINCT kind || ' ' || (detail ->> 'reason')), count(*), \
                 sum(count) FROM audit_event",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("a valid query");
        assert_eq!(entries, ("login.preauth_dropped timeout".to_owned(), 2, 8));
    }

    #[tokio::test]
    async fn nothing_starts_without_init() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut config = Config::new("gate.example:2222".parse().expect("valid"));
        config.data_dir = dir.path().to_owned();
        let error = start(config).await.err().expect("no database");
        assert!(error.to_string().contains("gatekeeper init"), "{error}");
        let files = fs::read_dir(dir.path()).expect("readable").count();
        assert_eq!(files, 0, "it must not create a database");
    }
}
