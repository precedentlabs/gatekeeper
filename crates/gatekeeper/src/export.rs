//! Copies audit entries and requests to a file of JSON lines for log collectors.
//!
//! A cursor per table is stored after the lines are on disk, so a crash repeats lines but never
//! skips any. The file is opened anew for every write: another program may rotate, truncate or
//! delete it. When it reaches `audit_file_max_mib` it becomes `<name>.1`, the one before that
//! `<name>.2`, and so on; `audit_file_keep` of these older files are kept.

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
use gk_proto::private_file;
use tokio::{
    task::spawn_blocking,
    time::{Instant, sleep},
};
use tokio_util::sync::CancellationToken;

use crate::{
    config::Config,
    db::Db,
    state::AppState,
    store::audit::{CHUNK, Chunk, Stream},
};

/// How often to look for new rows.
const INTERVAL: Duration = Duration::from_secs(1);

/// The pause after an error, such as a full disk.
const RETRY: Duration = Duration::from_secs(10);

/// How long the shutdown waits for what is not exported yet; the next start goes on from there.
const FINISH_WITHIN: Duration = Duration::from_secs(5);

/// Exports until `stop` is cancelled, if the export is on. Dropping it could leave a write running
/// beside the one of [`finish`].
pub async fn run(state: Arc<AppState>, stop: CancellationToken) {
    let Some(mut exporter) = Exporter::new(&state) else {
        return;
    };
    let mut is_failing = false;
    while !stop.is_cancelled() {
        let result = exporter.step().await;
        let was_failing = mem::replace(&mut is_failing, result.is_err());
        if was_failing && result.is_ok() {
            tracing::info!("the audit export works again");
        }
        let pause = match result {
            Ok(true) => continue,
            Ok(false) => INTERVAL,
            Err(error) => {
                if !was_failing {
                    let error = format!("{error:#}");
                    tracing::error!(
                        error,
                        "the audit export failed, trying again until it works"
                    );
                }
                RETRY
            }
        };
        // Cancelled or not, the loop looks at `stop`.
        let _ = stop.run_until_cancelled(sleep(pause)).await;
    }
}

/// Exports what is queued or written when the server stops.
pub async fn finish(state: &AppState) {
    let Some(mut exporter) = Exporter::new(state) else {
        return;
    };
    let deadline = Instant::now() + FINISH_WITHIN;
    let export = async {
        // Runs after everything that was queued before it.
        exporter.db.write(|_| Ok::<_, rusqlite::Error>(())).await?;
        while exporter.step().await? && Instant::now() < deadline {}
        anyhow::Ok(())
    };
    if let Err(error) = export.await {
        tracing::error!(error = format!("{error:#}"), "the last audit export failed");
    }
}

struct Exporter {
    db: Arc<Db>,
    files: Arc<Files>,
    /// The id of the last row that this exporter wrote, per stream. Ahead of the stored cursor when
    /// that could not be stored, so that a retry does not fill the file with the same lines.
    written: [(Stream, i64); 2],
}

impl Exporter {
    /// `None` when the export is off.
    fn new(state: &AppState) -> Option<Self> {
        Some(Self {
            db: Arc::clone(&state.db),
            files: Arc::new(Files::new(&state.config)?),
            written: Stream::ALL.map(|stream| (stream, 0)),
        })
    }

    /// Exports the next rows of each stream. Returns whether there may be more.
    async fn step(&mut self) -> anyhow::Result<bool> {
        let mut has_more = false;
        for (stream, written) in &mut self.written {
            let (stream, last) = (*stream, *written);
            let (stored, chunk) = self
                .db
                .read(move |conn| -> rusqlite::Result<_> {
                    let stored = stream.exported(conn)?;
                    Ok((stored, stream.lines_after(conn, stored.max(last))?))
                })
                .await
                .context("reading new entries")?;
            if let Some(Chunk { lines, last_id }) = chunk {
                has_more |= lines.len() >= CHUNK;
                let files = Arc::clone(&self.files);
                spawn_blocking(move || files.append(&lines))
                    .await?
                    .with_context(|| format!("writing {}", self.files.path.display()))?;
                *written = last_id;
            }
            let last = *written;
            if last > stored {
                self.db
                    .write(move |transaction| stream.set_exported(transaction, last))
                    .await
                    .context("storing how far the export is")?;
            }
        }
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

    /// Moves the full file at `path` out of the way. After an error the next call goes on where this one
    /// stopped, without removing more than one full rotation would.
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
    use std::{sync::mpsc, time::Instant as RealInstant};

    use serde_json::{Map, Value};

    use super::*;
    use crate::{
        audit::{Actor, Event, Kind, Severity},
        server,
        store::testing::{add_entries, add_requests, ids, write},
    };

    fn exporter(state: &AppState) -> Exporter {
        Exporter::new(state).expect("the export is on")
    }

    /// Exports everything as a server that has just started.
    async fn export(state: &AppState) -> anyhow::Result<()> {
        let mut exporter = exporter(state);
        while exporter.step().await? {}
        Ok(())
    }

    fn path(state: &AppState) -> &Path {
        state
            .config
            .audit_file
            .as_deref()
            .expect("the export is on")
    }

    /// The exported ids of a stream.
    fn exported(path: &Path, stream: &str) -> Vec<i64> {
        let lines = fs::read_to_string(path).expect("the export file");
        assert!(lines.ends_with('\n'));
        let lines = lines
            .lines()
            .map(|line| -> Value { serde_json::from_str(line).expect("JSON") });
        let lines = lines.filter(|line| line["stream"] == stream);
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
        let state = server::testing::state(&dir);
        // More than one chunk.
        add_entries(&state.db, 0..2000).await;
        add_requests(&state.db, 0..3).await;
        export(&state).await.expect("exports");
        export(&state).await.expect("nothing is left");
        add_entries(&state.db, 0..1).await;
        add_requests(&state.db, 0..1).await;
        export(&state).await.expect("exports");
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
        export(&state).await.expect("exports");
        assert_eq!(exported(path(&state), "usage"), [1, 2, 3, 4, 3, 4, 5]);
    }

    #[tokio::test]
    async fn the_export_survives_what_other_programs_do_to_the_file() {
        let dir = tempfile::tempdir().expect("temp dir");
        let state = server::testing::state(&dir);
        let mut exporter = exporter(&state);
        let moved = dir.path().join("moved");
        for (id, disturb) in (1..).zip([
            |_: &Path, _: &Path| Ok(()),
            |path: &Path, _: &Path| fs::remove_file(path),
            |path: &Path, moved: &Path| fs::rename(path, moved),
            |path: &Path, _: &Path| fs::File::create(path).map(drop),
        ]) {
            disturb(path(&state), &moved).expect("the file is not locked");
            add_entries(&state.db, [id]).await;
            assert!(!exporter.step().await.expect("exports"), "a small chunk");
            assert_eq!(exported(path(&state), "audit"), [id]);
        }
        assert_eq!(exported(&moved, "audit"), [2]);
    }

    #[tokio::test]
    async fn a_cursor_that_cannot_be_stored_does_not_repeat_lines_without_end() {
        let dir = tempfile::tempdir().expect("temp dir");
        let state = server::testing::state(&dir);
        add_entries(&state.db, 0..3).await;
        write(&state.db, |t| {
            Ok(t.execute_batch(
                "CREATE TRIGGER full BEFORE INSERT ON export_cursor \
                 BEGIN SELECT RAISE (ABORT, 'full'); END",
            )?)
        })
        .await
        .expect("valid SQL");
        let mut exporter = exporter(&state);
        for _ in 0..3 {
            exporter.step().await.expect_err("the cursor is not stored");
        }
        write(&state.db, |t| Ok(t.execute_batch("DROP TRIGGER full")?))
            .await
            .expect("valid SQL");
        exporter.step().await.expect("stores the cursor");
        assert_eq!(exported(path(&state), "audit"), [1, 2, 3]);
        assert_eq!(
            state.db.read(|conn| Stream::Audit.exported(conn)).await,
            Ok(3)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn each_failure_and_each_recovery_is_logged_once() {
        let dir = tempfile::tempdir().expect("temp dir");
        let state = server::testing::state(&dir);
        let log = dir.path().join("server.log");
        let subscriber = tracing_subscriber::fmt()
            .with_writer(fs::File::create(&log).expect("a new file"))
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);
        fs::create_dir(path(&state)).expect("a folder in the way of the file");
        add_entries(&state.db, 0..4999).await;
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
        let count = |text| {
            let log = fs::read_to_string(&log).expect("readable");
            log.matches(text).count()
        };

        let stop = CancellationToken::new();
        let task = tokio::spawn(run(Arc::clone(&state), stop.clone()));
        sleep(RETRY * 5).await;
        add_entries(&state.db, 0..1).await;
        assert_eq!(ids(&state.db, "audit_event").await.len(), 5000);
        assert_eq!(count("ERROR"), 1);
        fs::remove_dir(path(&state)).expect("an empty folder");
        // The clock of tokio is paused, the disk is not.
        let deadline = RealInstant::now() + Duration::from_secs(10);
        while count("ERROR") < 2 {
            assert!(RealInstant::now() < deadline, "no second failure");
            sleep(INTERVAL).await;
        }
        assert_eq!(count("works again"), 1);
        write(&state.db, |t| Ok(t.execute_batch("DROP TRIGGER full")?))
            .await
            .expect("valid SQL");
        while state.db.read(|conn| Stream::Audit.exported(conn)).await != Ok(5000) {
            assert!(RealInstant::now() < deadline, "the export does not recover");
            sleep(INTERVAL).await;
        }
        stop.cancel();
        task.await.expect("ends");
        assert_eq!(exported(path(&state), "audit"), Vec::from_iter(1..=5000));
        assert_eq!((count("ERROR"), count("works again")), (2, 2));
    }

    #[tokio::test]
    async fn the_shutdown_exports_what_is_still_queued() {
        let dir = tempfile::tempdir().expect("temp dir");
        let state = server::testing::state(&dir);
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
        finish(&state).await;
        assert_eq!(exported(path(&state), "audit"), [1]);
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
