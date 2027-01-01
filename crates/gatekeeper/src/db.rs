//! The SQLite database: one writer thread, pooled readers, the schema.

use std::{
    panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use anyhow::Context as _;
use gk_proto::private_file;
use parking_lot::Mutex;
use rusqlite::{Connection, OpenFlags, Transaction, TransactionBehavior, ffi};
use tokio::{
    sync::{Semaphore, oneshot},
    task::spawn_blocking,
    time::timeout,
};
use tracing::Span;

/// What every database starts with.
const BASE_SCHEMA: &str = include_str!("schema/base.sql");
/// What the service's has besides.
const SERVICE_SCHEMA: &str = include_str!("schema/service.sql");
/// The oldest `user_version` that [`MIGRATIONS`] can upgrade from. No release used it before
/// tenants.
const MIN_SCHEMA_VERSION: u32 = 3;
/// The `user_version` of a database with these schemas and all migrations applied.
const SCHEMA_VERSION: u32 = 4;
/// Numbered migrations in order; each `(to, sql)` upgrades to version `to`.
const MIGRATIONS: &[(u32, &str)] = &[(4, include_str!("schema/0004_policy_indexes.sql"))];

/// How long to wait for another process, such as `gatekeeper invite` beside `serve`.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// How long to wait for one read or write of a realm. They take milliseconds unless the realm keeps
/// its database busy, and the others wait meanwhile.
pub(crate) const DATABASE_WITHIN: Duration = Duration::from_secs(2);

/// Reads at once. With one database per tenant, no tenant can take all threads of the blocking pool,
/// which logins need too.
const MAX_READS: usize = 16;
const MAX_IDLE_READERS: usize = 8;
/// How long a reader stays open unused.
pub const READER_IDLE: Duration = Duration::from_mins(1);

type Job = Box<dyn FnOnce(&mut Connection, &mut bool) + Send>;

/// Which database a file holds.
#[derive(Clone, Copy)]
pub enum Schema {
    /// The one of the whole installation: tenants and what is assigned to them.
    Service,
    Tenant,
}

/// Dropping it, like [`Db::close`], runs every queued write and then ends the writer thread.
pub struct Db {
    /// `None` once closed. The thread ends when the sender is gone and its queue is empty.
    writer: Mutex<Option<(mpsc::Sender<Job>, JoinHandle<()>)>>,
    writes: Arc<AtomicU64>,
    readers: Arc<Readers>,
    reads: Arc<Semaphore>,
}

struct Readers {
    path: PathBuf,
    /// Each with the end of its last read, the latest last. `None` once closed: a read that still
    /// runs then drops its connection.
    idle: Mutex<Option<Vec<(Connection, Instant)>>>,
}

impl Db {
    /// Opens the database that [`Db::create`] made at `path`, migrating it forward when needed.
    /// Refuses one of another version of `GateKeeper` and one without tables.
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        let open = || {
            let conn = connect(path)?;
            let version = user_version(&conn)?;
            check_version(version)?;
            let mut conn = for_writing(conn)?;
            if version < SCHEMA_VERSION {
                migrate(&mut conn, path)?;
            }
            Ok::<_, anyhow::Error>(conn)
        };
        let context = || format!("opening the database {}", path.display());
        let mut conn = open().with_context(context)?;

        let writes = Arc::<AtomicU64>::default();
        let counted = Arc::clone(&writes);
        let (jobs, queue) = mpsc::channel::<Job>();
        let writer = thread::Builder::new()
            .name("db-writer".to_owned())
            .spawn(move || {
                let mut normal_sync = false;
                for job in queue {
                    let before = conn.total_changes();
                    job(&mut conn, &mut normal_sync);
                    let is_changed = conn.total_changes() != before;
                    counted.fetch_add(is_changed.into(), Relaxed);
                }
            })
            .context("starting the database writer")?;
        Ok(Self {
            writer: Mutex::new(Some((jobs, writer))),
            writes,
            readers: Arc::new(Readers {
                path: path.to_owned(),
                idle: Mutex::new(Some(Vec::new())),
            }),
            reads: Arc::new(Semaphore::new(MAX_READS)),
        })
    }

    /// Creates the database at `path` with the tables of `schema` and what `fill` writes, all or
    /// nothing but an empty file. Never replaces one.
    pub fn create(
        path: &Path,
        schema: Schema,
        fill: impl FnOnce(&Transaction<'_>) -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        let context = || format!("creating the database {}", path.display());
        private_file::create(path, &[]).with_context(context)?;
        let create = || {
            transact(
                &mut for_writing(connect(path)?)?,
                false,
                &mut false,
                |transaction| {
                    set_up(transaction, schema)?;
                    fill(transaction)
                },
            )
        };
        create().with_context(context)
    }

    /// Runs `f` on the blocking pool, at most [`MAX_READS`] at once. All its queries see the same
    /// state of the database, and SQLite refuses to change anything.
    pub async fn read<T, E>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T, E> + Send + 'static,
    ) -> Result<T, E>
    where
        T: Send + 'static,
        E: From<rusqlite::Error> + Send + 'static,
    {
        // It is never closed. The read keeps it: it runs on when its caller stops waiting.
        let permit = Arc::clone(&self.reads).acquire_owned().await;
        let (readers, span) = (Arc::clone(&self.readers), Span::current());
        let run = move || {
            let _permit = permit;
            span.in_scope(|| readers.run(f))
        };
        match spawn_blocking(run).await {
            Ok(result) => result,
            Err(error) if error.is_panic() => resume_unwind(error.into_panic()),
            Err(_) => Err(interrupted().into()),
        }
    }

    /// [`Db::read`] on this thread, which it blocks: for the start, the command line and the writer
    /// thread of another database.
    pub fn read_blocking<T, E: From<rusqlite::Error>>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T, E>,
    ) -> Result<T, E> {
        self.readers.run(f)
    }

    /// Counts the writes through this `Db` that changed a row: while it stands still, only another
    /// process can have changed anything.
    pub fn writes(&self) -> u64 {
        self.writes.load(Relaxed)
    }

    /// Closes the readers whose last read ended at `time` or before. Blocks.
    pub fn close_readers_unused_since(&self, time: Instant) {
        let unused: Vec<_> = match self.readers.idle.lock().as_mut() {
            Some(idle) => {
                let count = idle.partition_point(|(_, used)| *used <= time);
                idle.drain(..count).collect()
            }
            None => return,
        };
        drop(unused); // not under the lock
    }

    /// Runs `f` in one `BEGIN IMMEDIATE` transaction, committed only when `f` succeeds. It runs
    /// even if the caller stops waiting.
    pub async fn write<T, E>(
        &self,
        f: impl FnOnce(&Transaction<'_>) -> Result<T, E> + Send + 'static,
    ) -> Result<T, E>
    where
        T: Send + 'static,
        E: From<rusqlite::Error> + Send + 'static,
    {
        self.write_with_sync(false, f).await
    }

    /// Like [`Db::write`], but runs this transaction with WAL `PRAGMA synchronous = NORMAL`
    /// (power-loss rollback window until the next checkpoint or `FULL` write). Only for
    /// reconstructible or batched telemetry such as usage records; subsequent [`Db::write`] and
    /// [`Db::write_detached`] calls switch back to `FULL`, flushing prior frames too.
    pub async fn write_normal<T, E>(
        &self,
        f: impl FnOnce(&Transaction<'_>) -> Result<T, E> + Send + 'static,
    ) -> Result<T, E>
    where
        T: Send + 'static,
        E: From<rusqlite::Error> + Send + 'static,
    {
        self.write_with_sync(true, f).await
    }

    async fn write_with_sync<T, E>(
        &self,
        use_normal: bool,
        f: impl FnOnce(&Transaction<'_>) -> Result<T, E> + Send + 'static,
    ) -> Result<T, E>
    where
        T: Send + 'static,
        E: From<rusqlite::Error> + Send + 'static,
    {
        let (answer, result) = oneshot::channel();
        self.queue(move |conn, normal_sync| {
            let result = catch_unwind(AssertUnwindSafe(|| {
                transact(conn, use_normal, normal_sync, f)
            }));
            // The caller may have stopped waiting.
            let _ = answer.send(result);
        });
        match result.await {
            Ok(Ok(result)) => result,
            Ok(Err(panic)) => resume_unwind(panic),
            Err(_) => Err(interrupted().into()),
        }
    }

    /// Like [`Db::write`] for a `Drop`: never waits; a failure is logged with `what`.
    pub fn write_detached(
        &self,
        what: &'static str,
        f: impl FnOnce(&Transaction<'_>) -> rusqlite::Result<()> + Send + 'static,
    ) {
        let is_queued = self.queue(move |conn, normal_sync| {
            match catch_unwind(AssertUnwindSafe(|| transact(conn, false, normal_sync, f))) {
                Ok(Ok(())) => {}
                Ok(Err(error)) => tracing::error!(what, %error, "database write failed"),
                Err(_) => tracing::error!(what, "database write panicked"),
            }
        });
        if !is_queued {
            tracing::error!(what, "database write refused: the database is closed");
        }
    }

    /// Runs every queued write, then ends the writer thread; later writes fail. Blocks. No unused
    /// connection stays open: on Windows it would keep the file from being deleted or replaced.
    pub fn close(&self) {
        let writer = self.writer.lock().take();
        let Some((jobs, writer)) = writer else { return };
        // Before the writer's: of two that close at once, neither would remove the write-ahead log.
        self.readers.idle.lock().take();
        drop(jobs);
        if writer.join().is_err() {
            tracing::error!("the database writer panicked");
        }
    }

    /// Whether `job` will run; if not, it is dropped. What it logs is in the caller's span.
    fn queue(&self, job: impl FnOnce(&mut Connection, &mut bool) + Send + 'static) -> bool {
        let span = Span::current();
        let job = move |conn: &mut Connection, normal_sync: &mut bool| {
            span.in_scope(|| job(conn, normal_sync));
        };
        let jobs = self.writer.lock().as_ref().map(|(jobs, _)| jobs.clone());
        jobs.is_some_and(|jobs| jobs.send(Box::new(job)).is_ok())
    }

    /// Takes the places of all reads: the next ones wait until it is dropped.
    #[cfg(test)]
    pub fn hold_reads(&self) -> tokio::sync::OwnedSemaphorePermit {
        let reads = u32::try_from(MAX_READS).expect("small");
        let held = Arc::clone(&self.reads).try_acquire_many_owned(reads);
        held.expect("no read runs")
    }

    /// Queues a write that ends when the returned sender is dropped: later ones wait for it.
    #[cfg(test)]
    pub fn hold_writes(&self) -> mpsc::Sender<()> {
        let (release, held) = mpsc::channel();
        self.write_detached("a test", move |_| {
            // Fails when the sender is dropped.
            let _ = held.recv();
            Ok(())
        });
        release
    }
}

impl Drop for Db {
    fn drop(&mut self) {
        self.close();
    }
}

impl Readers {
    fn run<T, E: From<rusqlite::Error>>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T, E>,
    ) -> Result<T, E> {
        let idle = self.idle.lock().as_mut().and_then(Vec::pop);
        let mut conn = if let Some((conn, _)) = idle {
            conn
        } else {
            let conn = connect(&self.path)?;
            conn.pragma_update(None, "query_only", true)?;
            conn
        };
        let result = f(&*conn.transaction()?);
        if let Some(idle) = self.idle.lock().as_mut()
            && idle.len() < MAX_IDLE_READERS
        {
            idle.push((conn, Instant::now()));
        }
        result
    }
}

/// Waits for a read or write of a realm, or for work of a few of them, but not longer than
/// [`DATABASE_WITHIN`]. A write still runs when its turn comes.
pub(crate) async fn in_time<T, E: Into<anyhow::Error>>(
    work: impl Future<Output = Result<T, E>>,
) -> anyhow::Result<T> {
    let done = timeout(DATABASE_WITHIN, work).await;
    done.context("the database is busy")?.map_err(Into::into)
}

fn for_writing(conn: Connection) -> rusqlite::Result<Connection> {
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "FULL")?;
    conn.pragma_update(None, "foreign_keys", true)?;
    Ok(conn)
}

fn connect(path: &Path) -> rusqlite::Result<Connection> {
    // Without SQLITE_OPEN_CREATE: only `Db::create` creates the file, with private permissions.
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(BUSY_TIMEOUT)?;
    Ok(conn)
}

fn transact<T, E: From<rusqlite::Error>>(
    conn: &mut Connection,
    use_normal: bool,
    normal_sync: &mut bool,
    f: impl FnOnce(&Transaction<'_>) -> Result<T, E>,
) -> Result<T, E> {
    if use_normal != *normal_sync {
        let mode = if use_normal { "NORMAL" } else { "FULL" };
        conn.pragma_update(None, "synchronous", mode)?;
        *normal_sync = use_normal;
    }
    let transaction = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let value = f(&transaction)?;
    transaction.commit()?;
    Ok(value)
}

fn user_version(conn: &Connection) -> rusqlite::Result<u32> {
    conn.pragma_query_value(None, "user_version", |row| row.get(0))
}

fn check_version(version: u32) -> anyhow::Result<()> {
    anyhow::ensure!(
        version >= MIN_SCHEMA_VERSION,
        "this database is from another version of GateKeeper; set up a new data folder \
         with `gatekeeper init`"
    );
    anyhow::ensure!(
        version <= SCHEMA_VERSION,
        "this database was written by a newer version of GateKeeper; use that version or \
         restore a backup made before the update"
    );
    Ok(())
}

/// Runs every pending migration in one `BEGIN IMMEDIATE` transaction together with `user_version`,
/// re-reading the version under the write lock so concurrent openers serialize.
fn migrate(conn: &mut Connection, path: &Path) -> anyhow::Result<()> {
    let from = transact(conn, false, &mut false, |transaction| {
        let from = user_version(transaction)?;
        check_version(from)?;
        if from < SCHEMA_VERSION {
            for (_, sql) in MIGRATIONS.iter().filter(|(to, _)| *to > from) {
                transaction.execute_batch(sql)?;
            }
            transaction.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        }
        Ok::<_, anyhow::Error>(from)
    })
    .context("migrating the database")?;
    if from < SCHEMA_VERSION {
        tracing::info!(
            path = %path.display(),
            from,
            to = SCHEMA_VERSION,
            "migrated database schema"
        );
    }
    Ok(())
}

/// Writes the tables of `schema` and every migration into a new database.
fn set_up(transaction: &Transaction<'_>, schema: Schema) -> rusqlite::Result<()> {
    transaction.execute_batch(BASE_SCHEMA)?;
    if matches!(schema, Schema::Service) {
        transaction.execute_batch(SERVICE_SCHEMA)?;
    }
    for (_, sql) in MIGRATIONS {
        transaction.execute_batch(sql)?;
    }
    transaction.pragma_update(None, "user_version", SCHEMA_VERSION)
}

/// The runtime is shutting down and dropped the work.
fn interrupted() -> rusqlite::Error {
    rusqlite::Error::SqliteFailure(ffi::Error::new(ffi::SQLITE_INTERRUPT), None)
}

#[cfg(test)]
#[expect(
    clippy::disallowed_types,
    clippy::disallowed_methods,
    reason = "a test writes and reads its log file on its own runtime"
)]
mod tests {
    use std::{
        fs::{self, File},
        pin::pin,
    };

    use futures_util::FutureExt as _;
    use tracing::{Dispatch, Instrument as _, dispatcher};

    use super::*;
    use crate::{server::testing::Log, store::testing};

    const ADD_GROUP: &str = "INSERT INTO grp (name) VALUES (?1)";
    const ADD_USER: &str =
        "INSERT INTO user (username, display_name, enabled, created_at) VALUES (?1, '', 1, 0)";

    fn add_group(n: u8) -> impl FnOnce(&Transaction<'_>) -> rusqlite::Result<()> + Send {
        move |transaction| transaction.execute(ADD_GROUP, [n.to_string()]).map(drop)
    }

    async fn groups(db: &Db) -> Vec<String> {
        db.read(|conn| {
            conn.prepare("SELECT name FROM grp ORDER BY name")?
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()
        })
        .await
        .expect("a valid query")
    }

    #[tokio::test]
    async fn a_failed_write_leaves_nothing_behind() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = testing::open(&dir);
        let failed: anyhow::Result<()> = db
            .write(|transaction| {
                transaction.execute(ADD_GROUP, ["a"])?;
                anyhow::bail!("refused")
            })
            .await;
        assert_eq!(failed.expect_err("refused").to_string(), "refused");
        db.write_detached("test", |transaction| {
            transaction.execute(ADD_GROUP, ["b"])?;
            panic!("the writer must survive this")
        });
        db.write(|transaction| transaction.execute(ADD_GROUP, ["c"]))
            .await
            .expect("the writer still works");
        assert_eq!(groups(&db).await, ["c"]);
    }

    #[tokio::test]
    async fn writer_uses_wal_and_switches_synchronous_for_write_normal() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = testing::open(&dir);
        let read_pragmas = |transaction: &Transaction<'_>| {
            Ok::<_, rusqlite::Error>((
                transaction
                    .pragma_query_value(None, "journal_mode", |row| row.get::<_, String>(0))?,
                transaction.pragma_query_value(None, "synchronous", |row| row.get::<_, i64>(0))?,
            ))
        };
        assert_eq!(db.write(read_pragmas).await, Ok(("wal".to_owned(), 2)));
        assert_eq!(
            db.write_normal(read_pragmas).await,
            Ok(("wal".to_owned(), 1))
        );
        assert_eq!(
            db.write_normal(read_pragmas).await,
            Ok(("wal".to_owned(), 1))
        );
        assert_eq!(db.write(read_pragmas).await, Ok(("wal".to_owned(), 2)));
    }

    /// The ids of two rows that `add` inserts, with all of them deleted in between.
    fn ids_around_a_delete(
        transaction: &Transaction<'_>,
        add: &str,
        clear: &str,
    ) -> rusqlite::Result<(i64, i64)> {
        transaction.execute(add, ["old"])?;
        let old = transaction.last_insert_rowid();
        transaction.execute(clear, [])?;
        transaction.execute(add, ["new"])?;
        Ok((old, transaction.last_insert_rowid()))
    }

    #[tokio::test]
    async fn foreign_keys_are_enforced_and_ids_are_never_reused() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = testing::open(&dir);
        db.write(|transaction| transaction.execute("INSERT INTO grp_member VALUES (1, 1)", []))
            .await
            .expect_err("neither the group nor the user exists");
        for (add, clear) in [
            (ADD_USER, "DELETE FROM user"),
            (ADD_GROUP, "DELETE FROM grp"),
            (
                "INSERT INTO provider (name) VALUES (?1)",
                "DELETE FROM provider",
            ),
            // The user and the provider named "new" are left from the rows above.
            (
                "INSERT INTO user_token (user_id, provider_id, token_enc, set_at) \
                 VALUES ((SELECT id FROM user), (SELECT id FROM provider), ?1, 0)",
                "DELETE FROM user_token",
            ),
        ] {
            let ids = db.write(move |transaction| ids_around_a_delete(transaction, add, clear));
            let (old, new) = ids.await.expect("valid statements");
            assert_ne!(old, new, "{add}");
        }
    }

    #[tokio::test]
    async fn close_runs_queued_writes_and_the_data_survives_reopening() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("db");
        let db = Arc::new(testing::open(&dir));
        assert_eq!(groups(&db).await.len(), 0); // leaves an unused connection
        let (end_read, is_read_ended) = mpsc::channel::<()>();
        let (started, is_started) = mpsc::channel::<()>();
        let readers = Arc::clone(&db.readers);
        let read = move |_: &Connection| {
            let _ = started.send(());
            let _ = is_read_ended.recv();
            Ok::<_, rusqlite::Error>(())
        };
        let reading = thread::spawn(move || readers.run(read));
        is_started.recv().expect("the read runs");
        for n in 0..100 {
            db.write_detached("test", add_group(n));
        }
        let log = dir.path().join("log");
        let subscriber = tracing_subscriber::fmt()
            .with_writer(File::create(&log).expect("new file"))
            .finish();
        let release = db.hold_writes();
        let closing = thread::spawn({
            let db = Arc::clone(&db);
            move || db.close()
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while db.writer.lock().is_some() {
            assert!(Instant::now() < deadline, "close has not started");
            thread::yield_now();
        }
        tracing::subscriber::with_default(subscriber, || {
            db.write_detached("too late", add_group(101));
        });
        drop(release);
        closing.join().expect("closes");
        let log = fs::read_to_string(log).expect("readable");
        assert!(log.contains("too late"), "lost without a trace: {log:?}");

        let reopened = Db::open(&path).expect("opens again");
        assert_eq!(groups(&reopened).await.len(), 100);
        db.write(add_group(100))
            .await
            .expect_err("nothing would run it");
        drop(reopened);
        drop(end_read);
        let read = reading.join().expect("no panic");
        read.expect("a read goes on after close");
        fs::remove_file(&path).expect("no connection is open"); // Windows refuses otherwise
    }

    /// Logs `what` where this thread does: in a server all threads have the same log.
    fn log(what: &'static str) -> impl FnOnce(&Connection) -> rusqlite::Result<()> {
        let here = dispatcher::get_default(Dispatch::clone);
        move |_| {
            dispatcher::with_default(&here, || tracing::error!("{what}"));
            Ok(())
        }
    }

    #[tokio::test]
    async fn what_a_read_or_write_logs_is_in_the_span_of_its_caller() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = testing::open(&dir);
        let (logged, _logging) = Log::capture();
        let (read, write) = (log("a read"), log("a write"));
        let jobs = async {
            db.read(read).await.expect("no query");
            db.write(move |t| write(t)).await.expect("no query");
        };
        jobs.instrument(tracing::error_span!("realm", name = 1))
            .await;
        let log = logged.text();
        for what in ["a read", "a write"] {
            let line = log.lines().find(|line| line.contains(what));
            let line = line.expect("logged");
            assert!(line.contains("realm{name=1}"), "{line}");
        }
    }

    #[tokio::test]
    async fn a_read_sees_one_state_and_changes_nothing() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = testing::open(&dir);
        let (reading, is_reading) = oneshot::channel();
        let (written, is_written) = mpsc::channel();
        let read = db.read(move |conn| {
            let count = || conn.query_row("SELECT count(*) FROM grp", [], |row| row.get(0));
            let before: i64 = count()?;
            let _ = reading.send(());
            is_written.recv().expect("the write runs meanwhile");
            Ok::<_, rusqlite::Error>((before, count()?))
        });
        let write = async {
            is_reading.await.expect("the first query runs");
            db.write(add_group(1)).await.expect("a valid statement");
            written.send(()).expect("the read is waiting");
        };
        assert_eq!(tokio::join!(read, write).0, Ok((0, 0)));

        db.read(|conn| conn.execute(ADD_GROUP, ["lost"]))
            .await
            .expect_err("a write through `read` would be lost");
        assert_eq!(groups(&db).await, ["1"]);
    }

    #[tokio::test]
    async fn reads_beyond_sixteen_wait_and_unused_readers_are_closed() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = testing::open(&dir);
        let (ends, held): (Vec<_>, Vec<_>) = (0..16).map(|_| mpsc::channel::<()>()).unzip();
        let (started, is_started) = mpsc::channel();
        let mut reads = Vec::new();
        for held in held {
            let started = started.clone();
            // Until its end is dropped.
            let hold = move || started.send(()).is_ok() && held.recv().is_err();
            let read = move |_: &Connection| Ok::<_, rusqlite::Error>(hold());
            reads.push(Box::pin(db.read(read)));
        }
        for read in &mut reads {
            assert!(read.as_mut().now_or_never().is_none());
        }
        let mut next = pin!(groups(&db));
        assert!(next.as_mut().now_or_never().is_none());
        assert_eq!(db.reads.available_permits(), 0);
        // One that starts after another has ended would use its connection.
        for _ in 0..16 {
            let is_started = is_started.recv_timeout(Duration::from_secs(10));
            is_started.expect("sixteen run at once");
        }
        drop(ends);
        next.await;
        for read in reads {
            assert_eq!(read.await, Ok(true));
        }

        let idle = || db.readers.idle.lock().as_ref().map_or(0, Vec::len);
        assert_eq!(idle(), MAX_IDLE_READERS);
        let before = Instant::now();
        groups(&db).await;
        db.close_readers_unused_since(before);
        assert_eq!(idle(), 1, "the one used since");
        db.close_readers_unused_since(Instant::now());
        assert_eq!(idle(), 0);
        groups(&db).await; // opens a new one
    }

    #[tokio::test]
    async fn a_second_connection_waits_for_the_first_to_finish_writing() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("db");
        let first = testing::open(&dir);
        let second = Db::open(&path).expect("opens beside the first");
        let (locked, is_locked) = oneshot::channel();
        let (_hold, held) = mpsc::channel::<()>();
        first.write_detached("test", move |transaction| {
            transaction.execute(ADD_GROUP, ["first"])?;
            let _ = locked.send(());
            // Nothing is ever sent: the lock is held for the whole time.
            let _ = held.recv_timeout(Duration::from_millis(100));
            Ok(())
        });
        is_locked.await.expect("the first write runs");
        let seen: i64 = second
            .write(|transaction| {
                let seen =
                    transaction.query_row("SELECT count(*) FROM grp", [], |row| row.get(0))?;
                transaction.execute(ADD_GROUP, ["second"])?;
                Ok::<_, rusqlite::Error>(seen)
            })
            .await
            .expect("waits instead of failing as busy");
        assert_eq!(seen, 1, "it reads what the first one wrote");
        assert_eq!(groups(&first).await, ["first", "second"]);
    }

    #[test]
    fn a_database_of_another_version_is_refused() {
        let dir = tempfile::tempdir().expect("temp dir");
        let older = "this database is from another version of GateKeeper; set up a new data \
                     folder with `gatekeeper init`";
        let newer = "this database was written by a newer version of GateKeeper; use that version \
                     or restore a backup made before the update";
        // 0: also a file that was cut to nothing.
        for (version, expected) in [
            (0, older),
            (1, older),
            (2, older),
            (SCHEMA_VERSION + 1, newer),
        ] {
            let path = dir.path().join(version.to_string());
            Connection::open(&path)
                .and_then(|conn| conn.pragma_update(None, "user_version", version))
                .expect("a database of that version");
            let before = fs::read(&path).expect("readable");
            let Err(error) = Db::open(&path) else {
                panic!("version {version} was opened");
            };
            assert_eq!(
                error.root_cause().to_string(),
                expected,
                "version {version}"
            );
            assert_eq!(fs::read(&path).expect("readable"), before, "left as it is");
        }
        let missing = dir.path().join("missing");
        assert!(Db::open(&missing).is_err());
        assert!(!missing.exists(), "it creates nothing");
    }

    /// The names of what the schema has of `kind`, such as `table`.
    async fn names(db: &Db, kind: &'static str) -> Vec<String> {
        db.read(move |conn| {
            conn.prepare(
                "SELECT name FROM sqlite_schema \
                 WHERE type = ?1 AND name NOT LIKE 'sqlite_%' ORDER BY name",
            )?
            .query_map([kind], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()
        })
        .await
        .expect("a valid query")
    }

    #[tokio::test]
    async fn each_schema_has_exactly_its_tables() {
        const BASE: &[&str] = &[
            "audit_anchor",
            "audit_event",
            "discovered_model",
            "endpoint",
            "export_cursor",
            "grp",
            "grp_member",
            "invite",
            "model",
            "model_endpoint",
            "monthly_use",
            "policy",
            "policy_block",
            "policy_edge",
            "provider",
            "seat",
            "seat_invite",
            "seat_invite_group",
            "setting",
            "usage",
            "user",
            "user_key",
            "user_token",
        ];
        let dir = tempfile::tempdir().expect("temp dir");
        for (schema, name, besides) in [
            (Schema::Tenant, "tenant", &[][..]),
            (
                Schema::Service,
                "service",
                &["assignment", "assignment_model", "ledger", "tenant"],
            ),
        ] {
            let path = dir.path().join(name);
            Db::create(&path, schema, |_| Ok(())).expect("a new file");
            let db = Db::open(&path).expect("opens what it created");
            let mut expected = [BASE, besides].concat();
            expected.sort_unstable();
            assert_eq!(names(&db, "table").await, expected, "{name}");
        }
    }

    const DOWNGRADE_030: &str = "DROP INDEX policy_block_policy; DROP INDEX policy_edge_policy; \
                                 DROP INDEX policy_edge_to; PRAGMA user_version = 3;";

    async fn indexes(db: &Db) -> Vec<(String, String)> {
        db.read(|conn| {
            conn.prepare(
                "SELECT name, sql FROM sqlite_schema \
                 WHERE type = 'index' AND name NOT LIKE 'sqlite_%' ORDER BY name",
            )?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()
        })
        .await
        .expect("a valid query")
    }

    #[tokio::test]
    async fn a_database_of_version_3_gets_the_policy_indexes_and_keeps_its_rows() {
        let dir = tempfile::tempdir().expect("temp dir");
        for (schema, name) in [(Schema::Tenant, "tenant"), (Schema::Service, "service")] {
            for (release, downgrade) in [
                ("0.3.0", DOWNGRADE_030),
                ("0.3.5", "PRAGMA user_version = 3;"),
            ] {
                let case = format!("{name}-{release}");
                let path = dir.path().join(&case);
                Db::create(&path, schema, |_| Ok(())).expect("a new file");
                let new = Db::open(&path).expect("opens what it created");
                let expected = indexes(&new).await;
                new.write(add_group(1)).await.expect("a valid statement");
                drop(new);
                let old = Connection::open(&path).expect("opens beside no other");
                old.execute_batch(downgrade).expect("valid statements");
                drop(old);

                let (logged, _logging) = Log::capture();
                drop(Db::open(&path).expect("opens version 3"));
                let upgrade_lines: Vec<_> = logged
                    .text()
                    .lines()
                    .filter(|line| line.contains("migrated database schema"))
                    .map(ToOwned::to_owned)
                    .collect();
                assert_eq!(upgrade_lines.len(), 1, "{case}: {upgrade_lines:?}");
                let db = Db::open(&path).expect("opens it again");
                assert_eq!(
                    db.read(user_version).await.expect("version"),
                    SCHEMA_VERSION,
                    "{case}"
                );
                assert_eq!(indexes(&db).await, expected, "{case}");
                assert_eq!(groups(&db).await, ["1"], "{case}");
            }
        }
    }

    #[test]
    fn late_opener_skips_migration_and_failed_step_rolls_back() {
        let dir = tempfile::tempdir().expect("temp dir");

        // Second opener entering `migrate` after another already upgraded: re-reads under the
        // write lock, skips cleanly, and logs nothing.
        let raced = dir.path().join("raced");
        Db::create(&raced, Schema::Tenant, |_| Ok(())).expect("new db");
        Connection::open(&raced)
            .and_then(|conn| conn.execute_batch(DOWNGRADE_030))
            .expect("downgrade to 3");
        let mut first = for_writing(connect(&raced).expect("first")).expect("wal");
        let mut second = for_writing(connect(&raced).expect("second")).expect("wal");
        let (logged, _logging) = Log::capture();
        migrate(&mut first, &raced).expect("first migrates");
        migrate(&mut second, &raced).expect("second sees upgraded version");
        assert_eq!(user_version(&second).expect("version"), SCHEMA_VERSION);
        let upgrade_count = logged
            .text()
            .lines()
            .filter(|line| line.contains("migrated database schema"))
            .count();
        assert_eq!(
            upgrade_count,
            1,
            "only one opener migrates: {}",
            logged.text()
        );

        // Failure mid-migration rolls back earlier statements in the step and keeps version 3.
        let broken = dir.path().join("broken");
        Db::create(&broken, Schema::Tenant, |_| Ok(())).expect("new db");
        Connection::open(&broken)
            .and_then(|conn| {
                conn.execute_batch(
                    "DROP INDEX policy_block_policy; DROP TABLE policy_edge; \
                     PRAGMA user_version = 3;",
                )
            })
            .expect("break policy_edge at version 3");
        assert!(Db::open(&broken).is_err(), "migration must fail");
        let check = Connection::open(&broken).expect("opens raw");
        assert_eq!(user_version(&check).expect("version"), 3);
        let has_block_idx: i64 = check
            .query_row(
                "SELECT count(*) FROM sqlite_schema \
                 WHERE type = 'index' AND name = 'policy_block_policy'",
                [],
                |row| row.get(0),
            )
            .expect("query");
        assert_eq!(has_block_idx, 0, "rolled back first index in failed step");
    }

    /// `add` inserts a row named `a` with the `service_id` it is given.
    async fn only_own_rows_need_a_free_name(db: &Db, add: &'static str) {
        for (service_id, is_accepted) in [
            (None, true),
            (Some(1), true),
            (Some(2), true),
            (None, false),
            (Some(1), false),
        ] {
            let added = db.write(move |transaction| transaction.execute(add, [service_id]));
            assert_eq!(added.await.is_ok(), is_accepted, "{add}: {service_id:?}");
        }
    }

    #[tokio::test]
    async fn only_own_providers_and_models_need_a_free_name() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = testing::open(&dir);
        let provider = "INSERT INTO provider (name, service_id) VALUES ('a', ?1)";
        only_own_rows_need_a_free_name(&db, provider).await;
        let model = "INSERT INTO model \
                       (provider_id, public_name, display_name, description, published, service_id) \
                     VALUES (1, 'a', '', '', 0, ?1)";
        only_own_rows_need_a_free_name(&db, model).await;
    }
}
