//! Copies audit entries and requests of all realms to one file of JSON lines for log collectors.
//!
//! A cursor per database and table is stored after the lines are on disk, so a crash repeats lines
//! but never skips any. The file is opened anew for every write: another program may rotate,
//! truncate or delete it. When it reaches `audit_file_max_mib` it becomes `<name>.1`, the one before
//! that `<name>.2`, and so on; `audit_file_keep` of these older files are kept.

use std::{
    ffi::OsString,
    fs::{self, OpenOptions},
    io::{self, Read as _, Seek as _, SeekFrom, Write as _},
    mem,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::Context as _;
use foldhash::HashMap;
use futures_util::future::join_all;
use gk_proto::private_file;
use rusqlite::{Connection, Transaction};
use tokio::{
    task::spawn_blocking,
    time::{Instant, sleep},
};
use tokio_util::sync::CancellationToken;

use crate::{
    config::Config,
    db::{Db, in_time},
    realm::Realm,
    state::AppState,
    store::audit::{CHUNK, Chunk, Stream},
    tenants::Tenants,
};

/// How often to look for new rows.
const INTERVAL: Duration = Duration::from_secs(1);

/// How often to look at a database that this process has not written to: the command line may have.
const FULL_LOOK: Duration = Duration::from_mins(1);

/// The pause of a realm after an error, such as a full disk.
const RETRY: Duration = Duration::from_secs(10);

/// How long the shutdown waits for what is not exported yet; the next start goes on from there.
const FINISH_WITHIN: Duration = Duration::from_secs(5);

/// Exports until `stop` is cancelled, if the export is on. Dropping it could leave a write running
/// beside the one of [`finish`].
pub async fn run(tenants: Arc<Tenants>, stop: CancellationToken) {
    let Some(mut exporter) = Exporter::new(tenants) else {
        return;
    };
    while !stop.is_cancelled() {
        if !exporter.step().await {
            // Cancelled or not, the loop looks at `stop`.
            let _ = stop.run_until_cancelled(sleep(INTERVAL)).await;
        }
    }
}

/// Exports what is queued or written when the server stops.
pub async fn finish(tenants: &Arc<Tenants>) {
    let Some(mut exporter) = Exporter::new(Arc::clone(tenants)) else {
        return;
    };
    let deadline = Instant::now() + FINISH_WITHIN;
    join_all(tenants.realms().iter().map(async |state| {
        // Runs after everything that was queued before it. An error shows in the step.
        let _ = in_time(state.db.write(|_| Ok::<_, rusqlite::Error>(()))).await;
    }))
    .await;
    // A realm that failed has no second turn before the deadline.
    while exporter.step().await && Instant::now() < deadline {}
}

/// Waits until [`run`] has exported all that a deleted tenant has queued or written, for as long as
/// the export fails: the log says so already.
pub async fn catch_up(state: &AppState) {
    if state.shared.config.audit_file.is_none() {
        return;
    }
    let is_behind = |transaction: &Transaction<'_>| -> rusqlite::Result<bool> {
        for stream in Stream::ALL {
            let exported = stream.exported(transaction)?;
            if stream.lines_after(transaction, None, exported)?.is_some() {
                return Ok(true);
            }
        }
        Ok(false)
    };
    let mut pause = INTERVAL / 10;
    // A write, because it runs after everything that was queued before it.
    while !matches!(state.db.write(is_behind).await, Ok(false)) {
        sleep(pause).await;
        pause = RETRY.min(pause * 2);
    }
}

struct Exporter {
    tenants: Arc<Tenants>,
    files: Arc<Files>,
    progress: HashMap<Realm, Progress>,
    /// When the realms that failed have their next turn, all in the same step: often the file is
    /// the cause, and then they fail and recover together.
    retry_at: Instant,
}

/// How far the export of a realm is.
#[derive(Default)]
struct Progress {
    /// The id of the last row that this exporter wrote, per stream. Ahead of the stored cursor when
    /// that could not be stored, so that a retry does not fill the file with the same lines.
    written: [i64; Stream::ALL.len()],
    /// When nothing was left, and what [`Db::writes`] said before that look.
    complete: Option<(Instant, u64)>,
    is_failing: bool,
}

impl Exporter {
    /// `None` when the export is off.
    fn new(tenants: Arc<Tenants>) -> Option<Self> {
        Some(Self {
            files: Arc::new(Files::new(&tenants.service.state.shared.config)?),
            tenants,
            progress: HashMap::default(),
            retry_at: Instant::now(),
        })
    }

    /// Exports the next rows of each realm that may have some. Returns whether there may be more. A
    /// realm that fails holds up no other one. Its first failure and its recovery are logged.
    async fn step(&mut self) -> bool {
        let (mut has_more, mut has_failed) = (false, false);
        let now = Instant::now();
        let is_retry = now >= self.retry_at;
        for state in self.tenants.realms() {
            let progress = self.progress.entry(state.realm).or_default();
            let is_due = if progress.is_failing {
                is_retry
            } else {
                progress.may_have_more(now, &state.db)
            };
            if !is_due {
                continue;
            }
            match progress.advance(&state, &self.files).await {
                Ok(more) => has_more |= more,
                Err(error) => {
                    progress.fail(&state, &error);
                    has_failed = true;
                }
            }
        }
        if has_failed && is_retry {
            self.retry_at = now + RETRY;
        }
        has_more
    }
}

impl Progress {
    fn may_have_more(&self, now: Instant, db: &Db) -> bool {
        let is_recent = self.complete.is_some_and(|(at, _)| now < at + FULL_LOOK);
        !is_recent || self.is_changed(db)
    }

    /// Whether this process has written since nothing was left.
    fn is_changed(&self, db: &Db) -> bool {
        self.complete
            .is_none_or(|(_, writes)| writes != db.writes())
    }

    /// Logs a failure unless the realm is failing already; [`Self::advance`] logs the recovery.
    fn fail(&mut self, state: &AppState, error: &anyhow::Error) {
        if !mem::replace(&mut self.is_failing, true) {
            state.span().in_scope(|| {
                tracing::error!(
                    error = format!("{error:#}"),
                    "the audit export failed, trying again until it works"
                );
            });
        }
    }

    /// Exports the next rows of each stream. Returns whether there may be more.
    async fn advance(&mut self, state: &AppState, files: &Arc<Files>) -> anyhow::Result<bool> {
        let look = (Instant::now(), state.db.writes());
        let is_changed = self.is_changed(&state.db);
        let mut has_more = false;
        for (stream, written) in Stream::ALL.into_iter().zip(&mut self.written) {
            let (tenant, last) = (state.tenant(), *written);
            let read = move |conn: &Connection| -> rusqlite::Result<_> {
                let stored = stream.exported(conn)?;
                let chunk = stream.lines_after(conn, tenant.as_deref(), stored.max(last))?;
                Ok((stored, chunk))
            };
            let found = if is_changed {
                in_time(state.db.read(read)).await
            } else {
                // On the writer's connection: a look each minute would keep a reader of every idle
                // tenant open.
                in_time(state.db.write(move |transaction| read(transaction))).await
            };
            let (stored, chunk) = found.context("reading new entries")?;
            if let Some(Chunk { lines, last_id }) = chunk {
                has_more |= lines.len() >= CHUNK;
                let file = Arc::clone(files);
                spawn_blocking(move || file.append(&lines))
                    .await?
                    .with_context(|| format!("writing {}", files.path.display()))?;
                *written = last_id;
            }
            let last = *written;
            if last > stored {
                let store =
                    move |transaction: &Transaction<'_>| stream.set_exported(transaction, last);
                in_time(state.db.write(store))
                    .await
                    .context("storing how far the export is")?;
            }
        }
        if mem::take(&mut self.is_failing) {
            state
                .span()
                .in_scope(|| tracing::info!("the audit export works again"));
        }
        self.complete = (!has_more).then_some(look);
        Ok(has_more)
    }
}

/// How many links in a row lead to the file at most, as for Linux.
const MAX_LINKS: usize = 40;

/// The export file and the older ones beside it. Its functions block.
struct Files {
    /// The file, or a link to it.
    path: PathBuf,
    max_bytes: u64,
    keep: u32,
}

impl Files {
    fn new(config: &Config) -> Option<Self> {
        Some(Self {
            path: config.audit_file.clone()?,
            max_bytes: u64::from(config.audit_file_max_mib.get()) * 1024 * 1024,
            keep: config.audit_file_keep.get(),
        })
    }

    /// Appends all `lines` and waits until they are on disk, or appends nothing.
    fn append(&self, lines: &[u8]) -> io::Result<()> {
        let path = self.target();
        let mut file = open(&path)?;
        let mut len = file.seek(SeekFrom::End(0))?;
        if len > 0 && len + lines.len() as u64 > self.max_bytes {
            drop(file);
            self.rotate(&path)?;
            file = open(&path)?;
            len = 0;
        }
        let written = (|| {
            // Without this a power loss could take the name of a new file, and the lines with it.
            #[cfg(unix)]
            if len == 0 {
                let folder = path.with_file_name(".");
                OpenOptions::new().read(true).open(folder)?.sync_all()?;
            }
            // A crash can leave half a line. The next one must not become part of it.
            let mut last = *b"\n";
            if len > 0 {
                file.seek(SeekFrom::End(-1))?;
                file.read_exact(&mut last)?;
            }
            if last != *b"\n" {
                file.write_all(b"\n")?;
            }
            file.write_all(lines)?;
            file.sync_data()
        })();
        if written.is_err() {
            // The write error is the one to report.
            let _ = file.set_len(len);
        }
        written
    }

    /// The file itself: a rotation must not move a link to it. Unlike `fs::canonicalize` this works
    /// while the file is missing.
    fn target(&self) -> PathBuf {
        let mut path = self.path.clone();
        for _ in 0..MAX_LINKS {
            let Ok(target) = fs::read_link(&path) else {
                break;
            };
            path.set_file_name(target);
        }
        path
    }

    /// Moves the full file at `path` out of the way. After an error the next call goes on where this
    /// one stopped, without removing more than one full rotation would.
    fn rotate(&self, path: &Path) -> io::Result<()> {
        // Left over from a time when more were kept.
        let mut surplus = u64::from(self.keep) + 1;
        while fs::remove_file(older(path, surplus)).is_ok() {
            surplus += 1;
        }
        let keep = u64::from(self.keep);
        let free = (1..keep).find(|&n| !older(path, n).exists());
        for n in (1..free.unwrap_or(keep)).rev() {
            fs::rename(older(path, n), older(path, n + 1))?;
        }
        fs::rename(path, older(path, 1))
    }
}

fn older(path: &Path, n: u64) -> PathBuf {
    let mut path = OsString::from(path);
    path.push(format!(".{n}"));
    path.into()
}

/// Opens the file for reading and writing, creating it for the owner only when it is missing.
#[expect(
    clippy::disallowed_types,
    reason = "blocking, called on the blocking pool"
)]
fn open(path: &Path) -> io::Result<fs::File> {
    let open = || OpenOptions::new().read(true).write(true).open(path);
    match open() {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            private_file::create(path, &[])?;
            open()
        }
        result => result,
    }
}

#[cfg(test)]
#[expect(
    clippy::disallowed_methods,
    clippy::disallowed_types,
    reason = "tests may block their own runtime"
)]
mod tests {
    use std::sync::mpsc;

    use serde_json::{Map, Value};
    use tokio::time::timeout;

    use super::*;
    use crate::{
        audit::{Actor, Event, Kind, Severity},
        db::DATABASE_WITHIN,
        files,
        server::{
            self,
            testing::{Log, pass},
        },
        store::testing::{add_entries, add_requests, write},
    };

    fn exporter(tenants: &Arc<Tenants>) -> Exporter {
        Exporter::new(Arc::clone(tenants)).expect("the export is on")
    }

    fn acme(tenants: &Tenants) -> Arc<AppState> {
        Arc::clone(&tenants.get("acme").expect("a tenant").state)
    }

    /// Exports everything as a server that has just started.
    async fn export(tenants: &Arc<Tenants>) {
        let mut exporter = exporter(tenants);
        while exporter.step().await {}
    }

    fn is_failing(exporter: &Exporter, realm: Realm) -> bool {
        exporter.progress[&realm].is_failing
    }

    /// How many errors and how many recoveries the log has of a realm.
    fn logged(log: &Log, realm: &str) -> (usize, usize) {
        let (log, span) = (log.text(), format!("realm{{name={realm}}}"));
        let lines = log.lines().filter(|line| line.contains(&span));
        let count = |text| lines.clone().filter(|line| line.contains(text)).count();
        (count("ERROR"), count("works again"))
    }

    fn path(state: &AppState) -> &Path {
        state
            .shared
            .config
            .audit_file
            .as_deref()
            .expect("the export is on")
    }

    /// The exported ids of a stream of the tenant.
    fn exported(path: &Path, stream: &str) -> Vec<i64> {
        let lines = fs::read_to_string(path).expect("the export file");
        assert!(lines.ends_with('\n'));
        let lines = lines
            .lines()
            .map(|line| -> Value { serde_json::from_str(line).expect("JSON") });
        let lines = lines.filter(|line| line["stream"] == stream && line["tenant"] == "acme");
        lines
            .map(|line| line["id"].as_i64().expect("an id"))
            .collect()
    }

    fn files(dir: &tempfile::TempDir, max_bytes: u64, keep: u32) -> Files {
        Files {
            path: dir.path().join("log"),
            max_bytes,
            keep,
        }
    }

    /// Name and content of every file, by name.
    fn contents(dir: &tempfile::TempDir) -> Vec<(String, String)> {
        let files = fs::read_dir(dir.path()).expect("readable");
        let mut files: Vec<_> = files
            .map(|file| {
                let file = file.expect("readable");
                let name = file.file_name().into_string().expect("UTF-8");
                (name, fs::read_to_string(file.path()).expect("readable"))
            })
            .collect();
        files.sort_unstable();
        files
    }

    fn named<const N: usize>(files: [(&str, &str); N]) -> Vec<(String, String)> {
        files
            .map(|(name, text)| (name.to_owned(), text.to_owned()))
            .into()
    }

    #[tokio::test]
    async fn a_restart_goes_on_where_the_export_was() {
        let dir = tempfile::tempdir().expect("temp dir");
        let tenants = server::testing::tenants(&dir);
        let state = acme(&tenants);
        // More than one chunk.
        add_entries(&state.db, 0..2000).await;
        add_requests(&state.db, 0..3).await;
        export(&tenants).await;
        export(&tenants).await; // nothing is left
        add_entries(&state.db, 0..1).await;
        add_requests(&state.db, 0..1).await;
        export(&tenants).await;
        assert_eq!(exported(path(&state), "audit"), Vec::from_iter(1..=2001));
        assert_eq!(exported(path(&state), "usage"), [1, 2, 3, 4]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(path(&state))
                .expect("a file")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        // As after a crash between writing the lines and storing the cursor.
        write(&state.db, |t| Ok(Stream::Usage.set_exported(t, 2)?))
            .await
            .expect("stored");
        add_requests(&state.db, 0..1).await;
        export(&tenants).await;
        assert_eq!(exported(path(&state), "usage"), [1, 2, 3, 4, 3, 4, 5]);
    }

    #[tokio::test]
    async fn the_export_survives_what_other_programs_do_to_the_file() {
        let dir = tempfile::tempdir().expect("temp dir");
        let tenants = server::testing::tenants(&dir);
        let state = acme(&tenants);
        let mut exporter = exporter(&tenants);
        let moved = dir.path().join("moved");
        for (id, disturb) in (1..).zip([
            |_: &Path, _: &Path| Ok(()),
            |path: &Path, _: &Path| fs::remove_file(path),
            |path: &Path, moved: &Path| fs::rename(path, moved),
            |path: &Path, _: &Path| fs::File::create(path).map(drop),
        ]) {
            disturb(path(&state), &moved).expect("the file is not locked");
            add_entries(&state.db, [id]).await;
            assert!(!exporter.step().await, "a small chunk");
            assert_eq!(exported(path(&state), "audit"), [id]);
        }
        assert_eq!(exported(&moved, "audit"), [2]);
    }

    #[tokio::test]
    async fn a_cursor_that_cannot_be_stored_does_not_repeat_lines_without_end() {
        let dir = tempfile::tempdir().expect("temp dir");
        let tenants = server::testing::tenants(&dir);
        let state = acme(&tenants);
        add_entries(&state.db, 0..3).await;
        write(&state.db, |t| {
            Ok(t.execute_batch(
                "CREATE TRIGGER full BEFORE INSERT ON export_cursor \
                 BEGIN SELECT RAISE (ABORT, 'full'); END",
            )?)
        })
        .await
        .expect("valid SQL");
        let mut exporter = exporter(&tenants);
        for _ in 0..3 {
            assert!(!exporter.step().await);
            assert!(is_failing(&exporter, state.realm), "no stored cursor");
            pass(RETRY).await;
        }
        write(&state.db, |t| Ok(t.execute_batch("DROP TRIGGER full")?))
            .await
            .expect("valid SQL");
        exporter.step().await;
        assert_eq!(exported(path(&state), "audit"), [1, 2, 3]);
        assert_eq!(
            state.db.read(|conn| Stream::Audit.exported(conn)).await,
            Ok(3)
        );
    }

    #[tokio::test]
    async fn each_failure_and_each_recovery_is_logged_once() {
        let dir = tempfile::tempdir().expect("temp dir");
        let tenants = server::testing::tenants(&dir);
        let state = acme(&tenants);
        let service = &tenants.service.state.db;
        let (log, _logging) = Log::capture();
        let count = |realm| logged(&log, realm);

        // The service fails first, for a reason of its own, and goes on failing.
        let damaged = "ALTER TABLE export_cursor RENAME TO gone";
        write(service, |t| Ok(t.execute_batch(damaged)?))
            .await
            .expect("valid SQL");
        let mut exporter = exporter(&tenants);
        assert!(!exporter.step().await);
        assert_eq!((count("service"), count("acme")), ((1, 0), (0, 0)));
        fs::create_dir(path(&state)).expect("a folder in the way of the file");
        add_entries(&state.db, 0..5000).await;
        // After the recovery the first chunk is exported and the second fails.
        write(&state.db, |t| {
            Ok(t.execute_batch(
                "CREATE TRIGGER full BEFORE INSERT ON export_cursor \
                 WHEN EXISTS (SELECT 1 FROM export_cursor) \
                 BEGIN SELECT RAISE (ABORT, 'full'); END",
            )?)
        })
        .await
        .expect("valid SQL");
        for _ in 0..3 {
            assert!(!exporter.step().await, "nothing to go on with");
            assert_eq!((count("service"), count("acme")), ((1, 0), (1, 0)));
            pass(RETRY).await;
        }
        fs::remove_dir(path(&state)).expect("an empty folder");
        assert!(exporter.step().await, "there are more chunks");
        assert_eq!(count("acme"), (1, 1));
        assert!(!exporter.step().await);
        assert_eq!(count("acme"), (2, 1));
        write(&state.db, |t| Ok(t.execute_batch("DROP TRIGGER full")?))
            .await
            .expect("valid SQL");
        pass(RETRY).await;
        while exporter.step().await {}
        assert_eq!(exported(path(&state), "audit"), Vec::from_iter(1..=5000));
        assert_eq!((count("service"), count("acme")), ((1, 0), (2, 2)));
    }

    #[tokio::test]
    async fn the_shutdown_exports_what_is_still_queued() {
        let dir = tempfile::tempdir().expect("temp dir");
        let tenants = server::testing::tenants(&dir);
        let state = acme(&tenants);
        let (_hold, held) = mpsc::channel::<()>();
        state.db.write_detached("test", move |_| {
            // Nothing is ever sent: the writer is busy for the whole time.
            let _ = held.recv_timeout(Duration::from_millis(100));
            Ok(())
        });
        state.audit.note(&Event {
            kind: Kind::ConnectionClosed,
            severity: Severity::Info,
            actor: Actor::default(),
            target: None,
            detail: Map::new(),
        });
        finish(&tenants).await;
        assert_eq!(exported(path(&state), "audit"), [1]);
    }

    #[tokio::test]
    async fn a_realm_that_fails_or_has_nothing_new_holds_up_no_other_one() {
        let dir = tempfile::tempdir().expect("temp dir");
        let tenants = server::testing::tenants(&dir);
        let (acme, service) = (acme(&tenants), &tenants.service.state);
        let mut exporter = exporter(&tenants);
        let damaged = "ALTER TABLE export_cursor RENAME TO gone";
        write(&service.db, |t| Ok(t.execute_batch(damaged)?))
            .await
            .expect("valid SQL");
        add_entries(&acme.db, 0..1).await;
        exporter.step().await;
        assert!(is_failing(&exporter, Realm::Service));
        assert_eq!(exported(path(&acme), "audit"), [1]);
        add_entries(&acme.db, 0..1).await;
        exporter.step().await;
        assert_eq!(exported(path(&acme), "audit"), [1, 2]);
        let repaired = "ALTER TABLE gone RENAME TO export_cursor";
        write(&service.db, |t| Ok(t.execute_batch(repaired)?))
            .await
            .expect("valid SQL");
        exporter.step().await;
        let is_waiting = is_failing(&exporter, Realm::Service);
        assert!(is_waiting, "it is not the service's turn yet");
        pass(RETRY).await;
        exporter.step().await;
        assert!(!is_failing(&exporter, Realm::Service));

        // As the command line does it. This process has written nothing meanwhile.
        exporter.step().await;
        let other = files::database(&acme.shared.config, acme.realm).expect("opens beside it");
        add_entries(&other, 0..1).await;
        exporter.step().await;
        assert_eq!(exported(path(&acme), "audit"), [1, 2], "it was not read");
        pass(FULL_LOOK).await;
        exporter.step().await;
        assert_eq!(exported(path(&acme), "audit"), [1, 2, 3]);
        let lines = fs::read_to_string(path(&acme)).expect("the export file");
        let created = lines
            .lines()
            .filter(|line| line.contains(r#""tenant":null"#));
        assert_eq!(created.count(), 1, "the service's one entry: {lines}");
    }

    #[tokio::test]
    async fn a_realm_whose_database_is_busy_holds_up_no_other_one() {
        let dir = tempfile::tempdir().expect("temp dir");
        let tenants = server::testing::tenants(&dir);
        let (acme, service) = (acme(&tenants), &tenants.service.state);
        add_entries(&acme.db, 0..1).await;
        let mut exporter = exporter(&tenants);
        let held = service.db.hold_reads();
        // The service has the first turn.
        let step = timeout(FINISH_WITHIN * 2, exporter.step());
        let (step, ()) = tokio::join!(step, pass(DATABASE_WITHIN));
        step.expect("it does not wait for the service");
        assert!(is_failing(&exporter, Realm::Service), "it is busy");
        assert_eq!(exported(path(&acme), "audit"), [1]);
        drop(held);
        pass(RETRY).await;
        exporter.step().await;
        assert!(!is_failing(&exporter, Realm::Service));

        // At the shutdown the service is busy and its cursor broken. More than one chunk is left.
        add_entries(&acme.db, 0..5000).await;
        let damaged = "ALTER TABLE export_cursor RENAME TO gone";
        write(&service.db, |t| Ok(t.execute_batch(damaged)?))
            .await
            .expect("valid SQL");
        let (_hold, held) = mpsc::channel::<()>();
        service.db.write_detached("test", move |_| {
            let _ = held.recv(); // until the end of the test
            Ok(())
        });
        let finish = timeout(DATABASE_WITHIN + FINISH_WITHIN, finish(&tenants));
        let (finished, ()) = tokio::join!(finish, pass(DATABASE_WITHIN));
        finished.expect("it does not wait for the service");
        assert_eq!(exported(path(&acme), "audit"), Vec::from_iter(1..=5001));
    }

    #[test]
    fn rotation_keeps_the_newest_files() {
        let dir = tempfile::tempdir().expect("temp dir");
        let log = files(&dir, 4, 2);
        for lines in ["1\n", "2\n", "3\n", "4\n", "too long\n", "5\n"] {
            log.append(lines.as_bytes()).expect("writable");
        }
        assert_eq!(
            contents(&dir),
            named([("log", "5\n"), ("log.1", "too long\n"), ("log.2", "3\n4\n")])
        );
        // A gap is filled before a file is given up.
        fs::remove_file(older(&log.path, 1)).expect("exists");
        log.append(b"6\n").expect("writable");
        log.append(b"7\n").expect("writable");
        assert_eq!(
            contents(&dir),
            named([("log", "7\n"), ("log.1", "5\n6\n"), ("log.2", "3\n4\n")])
        );
        // Fewer are kept from now on.
        let log = files(&dir, 4, 1);
        log.append(b"8\n").expect("writable");
        log.append(b"9\n").expect("writable");
        assert_eq!(contents(&dir), named([("log", "9\n"), ("log.1", "7\n8\n")]));
    }

    #[cfg(unix)]
    #[test]
    fn rotation_leaves_a_link_and_moves_the_file() {
        use std::os::unix::fs::symlink;

        let [dir, logs] = [(); 2].map(|()| tempfile::tempdir().expect("temp dir"));
        let log = files(&dir, 4, 2);
        symlink("second", &log.path).expect("a new link");
        symlink(logs.path().join("log"), dir.path().join("second")).expect("a new link");
        // The file is missing at first.
        for lines in ["1\n", "2\n", "3\n"] {
            log.append(lines.as_bytes()).expect("writable");
        }
        assert_eq!(
            contents(&logs),
            named([("log", "3\n"), ("log.1", "1\n2\n")])
        );
        assert_eq!(
            contents(&dir),
            named([("log", "3\n"), ("second", "3\n")]),
            "both still lead to it"
        );
    }

    #[test]
    fn half_a_line_does_not_spoil_the_next() {
        let dir = tempfile::tempdir().expect("temp dir");
        let log = files(&dir, 100, 1);
        fs::write(&log.path, "1\n{\"id\":").expect("writable");
        log.append(b"2\n").expect("writable");
        assert_eq!(contents(&dir), named([("log", "1\n{\"id\":\n2\n")]));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_full_disk_is_an_error() {
        let log = Files {
            path: "/dev/full".into(),
            max_bytes: 100,
            keep: 1,
        };
        let error = log.append(b"1\n").expect_err("nothing fits");
        assert_eq!(error.kind(), io::ErrorKind::StorageFull);
    }
}
