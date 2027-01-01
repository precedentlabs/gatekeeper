//! Starting and stopping the server.

use std::{
    net::SocketAddr,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::Context as _;
use gk_proto::crypto;
use jiff::Timestamp;
use russh::keys::PrivateKey;
use tokio::{net::TcpListener, task::spawn_blocking, time::interval};
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use tracing::Instrument as _;

pub use crate::files::{FirstTenant, create, create_tenant};
use crate::{
    config::Config,
    db::READER_IDLE,
    discovery, export, files, join,
    realm::{Realm, Standing},
    retention,
    ssh::{self, Timing},
    state::{AppState, Shared},
    store::{self, tenants::Tenant},
    tenants::{Served, Tenants, open_tenant},
};

/// How often tenants that are over are looked for, counts of repeated refusals written and unused
/// readers closed.
const HOUSEKEEPING: Duration = Duration::from_secs(5);

/// A server that accepts connections. Dropping it leaves the server running.
pub struct Running {
    address: SocketAddr,
    tenants: Arc<Tenants>,
    stop: CancellationToken,
    /// Every task of the server, except those of [`Tenants`].
    tasks: TaskTracker,
}

/// Starts the server on `config.listen` with the data folder that [`create`] made.
pub async fn start(config: Config) -> anyhow::Result<Running> {
    start_with(config, Timing::default()).await
}

/// [`start`] for tests that cannot wait for the real time limits.
pub async fn start_with(config: Config, timing: Timing) -> anyhow::Result<Running> {
    let listen = config.listen;
    let loaded = spawn_blocking(|| load(config)).await??;
    let Loaded {
        service,
        tenants,
        deleted,
        host_key,
    } = loaded;
    let service = in_force(service).await?;
    let (mut served, mut failure) = (Vec::with_capacity(tenants.len()), None);
    for tenant in tenants {
        let tenant = async { in_force(tenant?).await };
        match tenant.await {
            Ok(tenant) => served.push(tenant),
            Err(error) => {
                let text = format!("{error:#}");
                tracing::error!(error = text, "a tenant is not served");
                failure = Some(error);
            }
        }
    }
    if let (true, Some(failure)) = (served.is_empty(), failure) {
        return Err(failure);
    }
    let listener = TcpListener::bind(listen)
        .await
        .with_context(|| format!("listening on {listen}"))?;
    let address = listener.local_addr().context("reading the own address")?;

    let tenants = Tenants::new(service, served);
    let (stop, tasks) = (CancellationToken::new(), TaskTracker::new());
    let join = join::router(Arc::clone(&tenants));
    let server = ssh::Server::new(Arc::clone(&tenants), join, host_key, timing, stop.clone());
    tasks.spawn(ssh::run(Arc::new(server), listener, tasks.clone()));
    tasks.spawn(
        stop.clone()
            .run_until_cancelled_owned(keep_house(Arc::clone(&tenants))),
    );
    tasks.spawn(discovery::run(Arc::clone(&tenants), stop.clone()));
    tasks.spawn(export::run(Arc::clone(&tenants), stop.clone()));
    tasks.spawn(
        stop.clone()
            .run_until_cancelled_owned(retention::run(Arc::clone(&tenants))),
    );
    for (id, state) in deleted {
        tenants.close_deleted(id, state);
    }
    Ok(Running {
        address,
        tenants,
        stop,
        tasks,
    })
}

async fn in_force(state: Arc<AppState>) -> anyhow::Result<Served> {
    let context = || format!("reading the policies of {}", state.standing.load().slug);
    let reloaded = state.reload().instrument(state.span()).await;
    reloaded.with_context(context)?;
    Ok(Served::new(state))
}

/// What the data folder holds.
struct Loaded {
    service: Arc<AppState>,
    /// An error names the tenant whose database cannot be opened.
    tenants: Vec<anyhow::Result<Arc<AppState>>>,
    /// Deleted ones whose folders are still there, `None` when the database cannot be opened.
    deleted: Vec<(i64, Option<Arc<AppState>>)>,
    host_key: PrivateKey,
}

fn load(config: Config) -> anyhow::Result<Loaded> {
    let service_db = Arc::new(files::database(&config, Realm::Service)?);
    let host_key = files::host_key(&config)?;
    let key = files::master_key(&config)?;
    let host_fingerprint = crypto::fingerprint(host_key.public_key());
    let (tenants, deleted) = service_db
        .read_blocking(|conn| -> rusqlite::Result<_> {
            Ok((store::tenants::list(conn)?, store::tenants::deleted(conn)?))
        })
        .context("reading the tenants")?;
    let shared = Arc::new(Shared::new(
        config,
        Arc::clone(&service_db),
        host_fingerprint,
    )?);
    let service = AppState::new(
        Arc::clone(&shared),
        (Realm::Service, Standing::service()),
        service_db,
        key.cipher(Realm::Service),
    );
    let open = |tenant: &Tenant| {
        open_tenant(Arc::clone(&shared), &key, tenant.id, tenant.into()).map(Arc::new)
    };
    let is_there = |tenant: &&Tenant| files::tenant_folder(&shared.config, tenant.id).exists();
    let deleted = deleted.iter().filter(is_there).map(|tenant| {
        let opened = open(tenant).inspect_err(|error| {
            let error = format!("{error:#}");
            tracing::error!(error, "a deleted tenant is removed without a last export");
        });
        (tenant.id, opened.ok())
    });
    Ok(Loaded {
        tenants: tenants.iter().map(open).collect(),
        deleted: deleted.collect(),
        service: Arc::new(service),
        host_key,
    })
}

async fn keep_house(tenants: Arc<Tenants>) {
    let mut ticks = interval(HOUSEKEEPING);
    loop {
        ticks.tick().await;
        tenants.close_ended(Timestamp::now());
        let realms = tenants.realms();
        for state in &realms {
            state.span().in_scope(|| state.audit.write_due());
        }
        let closed = spawn_blocking(move || {
            // None within the first minute after the computer has started.
            let Some(time) = Instant::now().checked_sub(READER_IDLE) else {
                return;
            };
            for state in realms {
                state.db.close_readers_unused_since(time);
            }
        });
        if let Err(error) = closed.await {
            tracing::error!(%error, "closing unused readers failed");
        }
    }
}

impl Running {
    pub const fn address(&self) -> SocketAddr {
        self.address
    }

    pub const fn tenants(&self) -> &Arc<Tenants> {
        &self.tenants
    }

    /// Ends every connection and request, then writes everything that is queued and exports it as far
    /// as [`export::finish`] waits. The service's database is the last one closed.
    pub async fn shutdown(self) -> anyhow::Result<()> {
        self.stop.cancel();
        self.tasks.close();
        self.tasks.wait().await;
        self.tenants.end_records().await;
        let service = &self.tenants.service.state;
        let written = service.shared.ledger.finish();
        written.instrument(service.span()).await;
        let realms = self.tenants.realms();
        for state in &realms {
            state.span().in_scope(|| state.audit.flush());
        }
        export::finish(&self.tenants).await;
        spawn_blocking(move || {
            for state in realms.iter().rev() {
                state.span().in_scope(|| state.db.close());
            }
        })
        .await
        .context("closing the databases")
    }
}

#[cfg(test)]
pub mod testing {
    use std::io;

    use parking_lot::Mutex;
    use tokio::{task::yield_now, time::timeout};
    use tracing::subscriber::{DefaultGuard, NoSubscriber};

    use super::*;

    /// What a thread logs, for the test that runs on it.
    #[derive(Clone, Default)]
    pub struct Log(Arc<Mutex<Vec<u8>>>);

    impl io::Write for Log {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().write(bytes)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Log {
        /// Catches what this thread logs until the guard is dropped.
        pub fn capture() -> (Self, DefaultGuard) {
            let log = Self::default();
            // Else a thread of another test, which has no log, could turn a span off for all threads.
            let _ = tracing::subscriber::set_global_default(NoSubscriber::default());
            let subscriber = tracing_subscriber::fmt()
                .with_ansi(false)
                .with_writer({
                    let log = log.clone();
                    move || log.clone()
                })
                .finish();
            (log, tracing::subscriber::set_default(subscriber))
        }

        pub fn text(&self) -> String {
            String::from_utf8(self.0.lock().clone()).expect("text")
        }
    }

    /// A config for a new server in `dir` on a free port.
    pub fn config(dir: &tempfile::TempDir) -> Config {
        let mut config = Config::new("gate.example:2222".parse().expect("valid"));
        config.listen = "127.0.0.1:0".parse().expect("valid");
        config.data_dir = dir.path().join("data");
        config.audit_file = Some(config.data_dir.join("audit.jsonl"));
        create(&config, &FIRST).expect("an empty folder");
        config
    }

    const FIRST: FirstTenant<'_> = FirstTenant {
        slug: "acme",
        name: "Acme",
    };

    /// The tenant of a new server.
    pub fn state(dir: &tempfile::TempDir) -> Arc<AppState> {
        states(dir).1
    }

    /// The service and the tenant of a new server.
    pub fn states(dir: &tempfile::TempDir) -> (Arc<AppState>, Arc<AppState>) {
        states_with(config(dir))
    }

    /// Those of a data folder that has one tenant.
    pub fn states_with(config: Config) -> (Arc<AppState>, Arc<AppState>) {
        let Loaded {
            service,
            mut tenants,
            ..
        } = load(config).expect("a data folder");
        (service, tenants.remove(0).expect("a database"))
    }

    /// Moves the clock of tokio on, which then runs as before. A clock that stands would jump to the
    /// next time limit while the thread of a database writes.
    pub async fn pass(time: Duration) {
        tokio::time::pause();
        tokio::time::advance(time).await;
        tokio::time::resume();
    }

    pub async fn until(is_true: impl Fn() -> bool) {
        let wait = async {
            while !is_true() {
                yield_now().await;
            }
        };
        let end = timeout(Duration::from_secs(20), wait).await;
        end.expect("too late");
    }

    /// Those of a new server, as they are served.
    pub fn tenants(dir: &tempfile::TempDir) -> Arc<Tenants> {
        let (service, tenant) = states(dir);
        Tenants::new(Served::new(service), [Served::new(tenant)])
    }
}

#[cfg(test)]
#[expect(
    clippy::disallowed_methods,
    reason = "a test lists its folder on its own runtime"
)]
mod tests {
    use std::{fs, io, net::Ipv4Addr};

    use tokio::{
        io::{AsyncReadExt as _, AsyncWriteExt as _},
        net::TcpStream,
        time::{sleep, timeout},
    };

    use super::*;
    use crate::{
        conns::Holder,
        store::{
            audit::Stream,
            providers::{self, EndpointUpdate},
            testing::{ADMIN, NOW, add_entries, add_provider, endpoint, ids, write},
        },
    };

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
        let database = files::database_path(&config, Realm::Service);
        let exported = config.data_dir.join("audit.jsonl");
        let timing = Timing {
            login_deadline: Duration::from_millis(300),
            ..Timing::default()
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
                 sum(count) FROM audit_event WHERE kind <> 'admin.changed'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("a valid query");
        assert_eq!(entries, ("login.preauth_dropped timeout".to_owned(), 2, 8));
        let exported = tokio::fs::read_to_string(exported)
            .await
            .expect("the export file");
        let exported: Vec<_> = exported.lines().skip(1).collect(); // the tenant was created
        assert_eq!(exported.len(), 2, "{exported:?}");
        let is_of_service = |line: &&str| line.contains(r#""tenant":null"#);
        assert!(exported.iter().all(is_of_service), "{exported:?}");
    }

    #[tokio::test]
    async fn a_running_server_exports_purges_and_discovers() {
        let dir = tempfile::tempdir().expect("temp dir");
        let config = testing::config(&dir);
        let exported = config.data_dir.join("audit.jsonl");
        let db = files::database(&config, Realm::Tenant(1)).expect("exists");
        // The first has expired and was exported before the start.
        add_entries(&db, [0, Timestamp::now().as_millisecond()]).await;
        write(&db, |t| Ok(Stream::Audit.set_exported(t, 1)?))
            .await
            .expect("stored");
        let provider = add_provider(&db, "local").await;
        let asked = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await;
        let asked = asked.expect("a free port");
        let address = asked.local_addr().expect("bound");
        write(&db, move |t| {
            let update = EndpointUpdate {
                base_url: &format!("http://{address}/v1"),
                ..endpoint("gpu")
            };
            providers::create_endpoint(t, NOW, ADMIN, provider, &update)
        })
        .await
        .expect("a new endpoint");
        drop(db);
        let running = start(config).await.expect("starts");
        let acme = running.tenants().get("acme").expect("a tenant");
        let asked = timeout(Duration::from_secs(10), asked.accept()).await;
        asked.expect("it asks for models").expect("accepts");
        let deadline = Instant::now() + Duration::from_secs(10);
        let (mut is_exported, mut is_purged) = (false, false);
        while !(is_exported && is_purged) {
            let lines = tokio::fs::read_to_string(&exported).await;
            is_exported = lines.is_ok_and(|lines| lines.contains(r#""tenant":"acme","id":2,"#));
            is_purged = ids(&acme.state.db, "audit_event").await[0] == 2;
            assert!(
                Instant::now() < deadline,
                "exported: {is_exported}, purged: {is_purged}"
            );
            sleep(Duration::from_millis(20)).await;
        }
        running.shutdown().await.expect("stops");
    }

    #[tokio::test]
    async fn the_connections_of_a_tenant_that_has_ended_are_closed_every_few_seconds() {
        let dir = tempfile::tempdir().expect("temp dir");
        let tenants = testing::tenants(&dir);
        let state = Arc::clone(&tenants.get("acme").expect("a tenant").state);
        let holder = Holder {
            user_id: 1,
            key_id: 1,
            ends_at: None,
        };
        let conn = state.conns.register(holder, None).expect("the first one");
        state.standing.store(Arc::new(Standing {
            ends_at: Some(0),
            ..Standing::service()
        }));
        let closed = conn.close.run_until_cancelled(keep_house(tenants));
        let closed = timeout(Duration::from_secs(10), closed).await;
        closed.expect("the connection is closed");
    }

    #[tokio::test]
    async fn nothing_starts_without_init() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut config = Config::new("gate.example:2222".parse().expect("valid"));
        config.data_dir = dir.path().to_owned();
        let error = start(config.clone()).await.err().expect("no database");
        assert!(error.to_string().contains("gatekeeper init"), "{error}");
        let count = || fs::read_dir(dir.path()).expect("readable").count();
        assert_eq!(count(), 0, "it must not create a database");

        fs::write(dir.path().join("gatekeeper.db"), "").expect("writable");
        let error = start(config).await.err().expect("of another version");
        assert!(error.to_string().contains("set up a new"), "{error}");
        assert_eq!(count(), 1, "it must not create a database");

        // `init` would refuse too: only its backup helps.
        let dir = tempfile::tempdir().expect("temp dir");
        let config = testing::config(&dir);
        fs::remove_file(files::database_path(&config, Realm::Tenant(1))).expect("created");
        let error = start(config)
            .await
            .err()
            .expect("no database of the tenant");
        let error = format!("{error:#}");
        assert!(error.contains("database of acme"), "{error}");
        assert!(!error.contains("init"), "{error}");
    }
}
