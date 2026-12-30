//! Reading the audit log, in pages and as JSON lines, and what retention removes from it.
//!
//! A request is audited by its `usage` row, so export and retention cover both tables.

use std::{ops::RangeInclusive, sync::Arc};

use bytes::Bytes;
use foldhash::HashMap;
use futures_util::{Stream as Lines, stream::try_unfold};
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension as _, Row, Rows, ToSql, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    audit::{self, Broken, Expired, Kind, Record, to_json},
    db::Db,
};

const MAX_PAGE: usize = 200;

/// Lines are read until they have this many bytes.
pub const CHUNK: usize = 256 * 1024;

/// How many rows one transaction removes, so that other writes do not wait long.
const PURGE_BATCH: u32 = 5000;

/// The requests that are older than ?1.
const EXPIRED_USAGE: &str = "usage WHERE ts < ?1";

/// Every `usage` row as the line that goes into the export.
const USAGE_LINES: &str = "SELECT id, json_object(
    'stream', 'usage', 'tenant', ?2, 'id', id, 'ts', ts, 'user_id', user_id, 'username', username,
    'key_id', key_id, 'model_id', model_id, 'model_name', model_name,
    'provider_name', provider_name, 'endpoint_id', endpoint_id, 'endpoint_name', endpoint_name,
    'api', api, 'status', status, 'error_code', error_code, 'duration_ms', duration_ms,
    'ttfb_ms', ttfb_ms, 'queued_ms', queued_ms, 'tok_in', tok_in,
    'tok_cache_read', tok_cache_read, 'tok_cache_write', tok_cache_write, 'tok_out', tok_out,
    'cost_nusd', cost_nusd, 'estimated', json(iif(estimated, 'true', 'false')),
    'conn_id', conn_id, 'ip', ip, 'user_agent', user_agent, 'bytes_in', bytes_in,
    'bytes_out', bytes_out, 'global', json(iif(global, 'true', 'false')))
    FROM usage WHERE id > ?1 ORDER BY id";

/// An audit entry with its hash.
#[derive(Debug, Serialize)]
pub struct Entry {
    #[serde(flatten)]
    pub record: Record,
    pub hash: String,
}

/// Which entries to read; without a field, all.
#[derive(Default, Deserialize)]
pub struct Filter {
    /// Unix milliseconds.
    pub from: Option<i64>,
    /// Exclusive.
    pub to: Option<i64>,
    pub kind: Option<String>,
    pub severity: Option<String>,
    pub user_id: Option<i64>,
    pub ip: Option<String>,
}

/// Newest first.
#[derive(Debug, Serialize)]
pub struct Page {
    pub events: Vec<Entry>,
    /// `before` of the next older page.
    pub next_before: Option<i64>,
}

/// What the export says about whose a line is: the tenant's slug, `None` for the service.
#[derive(Clone, Copy, Serialize)]
struct Tenant<'a>(Option<&'a str>);

/// Lines of JSON, each ended by a line feed.
pub struct Chunk {
    pub lines: Vec<u8>,
    /// Of the last line.
    pub last_id: i64,
}

impl Entry {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            record: Record::from_row(row)?,
            hash: row.get("hash")?,
        })
    }
}

impl Filter {
    /// No older entry has a matching time. Entries are not strictly in the order of their times.
    fn first_id(&self, conn: &Connection) -> rusqlite::Result<i64> {
        let Some(from) = self.from else { return Ok(0) };
        // `+id`: by the index on `ts`, not by walking the log from its start.
        let first: Option<i64> = conn
            .prepare_cached("SELECT min(+id) FROM audit_event WHERE ts >= ?1")?
            .query_row([from], |row| row.get(0))?;
        Ok(first.unwrap_or(i64::MAX))
    }

    fn query(order: &str) -> String {
        format!(
            "SELECT {}, hash FROM audit_event WHERE id BETWEEN ?1 AND ?2 \
             AND (?3 IS NULL OR ts >= ?3) AND (?4 IS NULL OR ts < ?4) \
             AND (?5 IS NULL OR kind = ?5) AND (?6 IS NULL OR severity = ?6) \
             AND (?7 IS NULL OR user_id = ?7) AND (?8 IS NULL OR ip = ?8) ORDER BY id {order}",
            Record::COLUMNS
        )
    }

    fn params<'a>(&'a self, ids: &'a RangeInclusive<i64>) -> [&'a dyn ToSql; 8] {
        [
            ids.start(),
            ids.end(),
            &self.from,
            &self.to,
            &self.kind,
            &self.severity,
            &self.user_id,
            &self.ip,
        ]
    }

    /// The oldest matching entries of `ids`, each with its `tenant` if there is one to name.
    fn lines(
        &self,
        conn: &Connection,
        tenant: Option<Tenant<'_>>,
        ids: &RangeInclusive<i64>,
    ) -> rusqlite::Result<Option<Chunk>> {
        let mut statement = conn.prepare_cached(&Self::query("ASC"))?;
        let rows = statement.query(&self.params(ids)[..])?;
        collect(rows, |row, lines| write_entry(row, tenant, lines))
    }
}

/// The newest matching entries older than the entry `before`; `limit` is at most 200.
pub fn page(
    conn: &Connection,
    filter: &Filter,
    before: Option<i64>,
    limit: usize,
) -> rusqlite::Result<Page> {
    let ids = filter.first_id(conn)?..=before.map_or(i64::MAX, |id| id.saturating_sub(1));
    let limit = limit.clamp(1, MAX_PAGE);
    let mut page = Page {
        events: Vec::with_capacity(limit),
        next_before: None,
    };
    let mut statement = conn.prepare_cached(&Filter::query("DESC"))?;
    let mut rows = statement.query(&filter.params(&ids)[..])?;
    while let Some(row) = rows.next()? {
        if page.events.len() == limit {
            page.next_before = page.events.last().map(|entry| entry.record.id);
            break;
        }
        page.events.push(Entry::from_row(row)?);
    }
    Ok(page)
}

/// When each user last logged in, as far as the log goes back.
pub fn last_logins(conn: &Connection) -> rusqlite::Result<HashMap<i64, i64>> {
    conn.prepare_cached(
        "SELECT user_id, max(ts) FROM audit_event \
         WHERE kind = ?1 AND user_id IS NOT NULL GROUP BY user_id",
    )?
    .query_map([Kind::LoginAccepted.as_str()], |row| {
        Ok((row.get(0)?, row.get(1)?))
    })?
    .collect()
}

/// The matching entries that exist now, oldest first, as the export writes them but without the
/// tenant, whose admin asks. Holds one chunk at a time, and no database connection while the
/// receiver is slow.
pub fn download(
    db: Arc<Db>,
    filter: Filter,
) -> impl Lines<Item = rusqlite::Result<Bytes>> + Send + 'static {
    try_unfold((db, filter, None), async |(db, filter, ids)| {
        let (filter, ids, chunk) = db
            .read(move |conn| -> rusqlite::Result<_> {
                let ids = match ids {
                    Some(ids) => ids,
                    None => filter.first_id(conn)?..=newest_id(conn)?,
                };
                let chunk = filter.lines(conn, None, &ids)?;
                Ok((filter, ids, chunk))
            })
            .await?;
        Ok(chunk.map(|Chunk { lines, last_id }| {
            let rest = last_id + 1..=*ids.end();
            (Bytes::from(lines), (db, filter, Some(rest)))
        }))
    })
}

fn newest_id(conn: &Connection) -> rusqlite::Result<i64> {
    let newest: Option<i64> =
        conn.query_row("SELECT max(id) FROM audit_event", [], |row| row.get(0))?;
    Ok(newest.unwrap_or(0))
}

/// A table that is exported and purged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stream {
    Audit,
    Usage,
}

impl Stream {
    pub const ALL: [Self; 2] = [Self::Audit, Self::Usage];

    const fn as_str(self) -> &'static str {
        match self {
            Self::Audit => "audit",
            Self::Usage => "usage",
        }
    }

    /// The id of the last exported row, 0 when there is none.
    pub fn exported(self, conn: &Connection) -> rusqlite::Result<i64> {
        let id = conn
            .prepare_cached("SELECT last_id FROM export_cursor WHERE stream = ?1")?
            .query_row([self.as_str()], |row| row.get(0))
            .optional()?;
        Ok(id.unwrap_or(0))
    }

    pub fn set_exported(self, transaction: &Transaction<'_>, id: i64) -> rusqlite::Result<()> {
        transaction
            .prepare_cached(
                "INSERT OR REPLACE INTO export_cursor (stream, last_id) VALUES (?1, ?2)",
            )?
            .execute(params![self.as_str(), id])
            .map(drop)
    }

    /// The first rows after `id` as lines for the export; `None` when there are none. `tenant` is
    /// the slug of the one whose database this is.
    pub fn lines_after(
        self,
        conn: &Connection,
        tenant: Option<&str>,
        id: i64,
    ) -> rusqlite::Result<Option<Chunk>> {
        match self {
            Self::Audit => {
                Filter::default().lines(conn, Some(Tenant(tenant)), &(id + 1..=i64::MAX))
            }
            Self::Usage => {
                let mut statement = conn.prepare_cached(USAGE_LINES)?;
                collect(statement.query(params![id, tenant])?, |row, lines| {
                    lines.extend_from_slice(row.get_ref(1)?.as_bytes()?);
                    Ok(())
                })
            }
        }
    }

    /// How many rows are older than `before` at `now`: the most that [`Stream::purge`] removes in
    /// all its batches.
    pub fn count_expired(
        self,
        conn: &Connection,
        now: Timestamp,
        before: Timestamp,
    ) -> rusqlite::Result<i64> {
        match self {
            Self::Audit => {
                let expired = expired_start(conn, now, before, i64::MAX, i64::MAX)?;
                Ok(expired.map_or(0, |expired| expired.entries))
            }
            Self::Usage => conn
                .prepare_cached(&format!("SELECT count(*) FROM {EXPIRED_USAGE}"))?
                .query_row([before.as_millisecond()], |row| row.get(0)),
        }
    }

    /// Removes the oldest rows from before `before`, about one batch, and while the export is on
    /// only what it has written. Returns whether there may be more.
    pub fn purge(
        self,
        transaction: &Transaction<'_>,
        now: Timestamp,
        before: Timestamp,
        is_exporting: bool,
    ) -> rusqlite::Result<bool> {
        let end = if is_exporting {
            self.exported(transaction)? + 1
        } else {
            i64::MAX
        };
        match self {
            Self::Audit => purge_entries(transaction, now, before, end),
            Self::Usage => transaction
                .prepare_cached(&format!(
                    "DELETE FROM usage WHERE id IN (SELECT id FROM {EXPIRED_USAGE} \
                     AND id < ?2 ORDER BY ts LIMIT ?3)"
                ))?
                .execute(params![before.as_millisecond(), end, PURGE_BATCH])
                .map(|removed| removed == PURGE_BATCH as usize),
        }
    }
}

/// The entries before the id `end` that have expired, or the first of them once there are `limit`.
///
/// They are the start of the log up to the last entry older than `before`. The first entry that is
/// young enough ends them: a wrong clock must not take newer entries along. One from after `now`
/// does not, or a clock that was ahead once would stop retention; it goes with the entries around it.
fn expired_start(
    conn: &Connection,
    now: Timestamp,
    before: Timestamp,
    end: i64,
    limit: i64,
) -> rusqlite::Result<Option<Expired>> {
    let (now, before) = (now.as_millisecond(), before.as_millisecond());
    let mut seen = Expired {
        entries: 0,
        from: i64::MAX,
        to: i64::MIN,
        last_id: 0,
    };
    let mut expired = None;
    let mut statement =
        conn.prepare_cached("SELECT id, ts FROM audit_event WHERE id < ?1 ORDER BY id")?;
    let mut rows = statement.query([end])?;
    while let Some(row) = rows.next()? {
        let ts: i64 = row.get(1)?;
        seen = Expired {
            entries: seen.entries + 1,
            from: seen.from.min(ts),
            to: seen.to.max(ts),
            last_id: row.get(0)?,
        };
        if ts < before {
            expired = Some(seen);
            if seen.entries >= limit {
                break;
            }
        } else if ts <= now {
            break;
        }
    }
    Ok(expired)
}

/// Returns whether there may be more. An entry where the chain is broken stays, with all after it:
/// without it, `verify` would find nothing.
fn purge_entries(
    transaction: &Transaction<'_>,
    now: Timestamp,
    before: Timestamp,
    mut end: i64,
) -> rusqlite::Result<bool> {
    let limit = i64::from(PURGE_BATCH);
    while let Some(expired) = expired_start(transaction, now, before, end, limit)? {
        let Err(broken) = audit::remove_start(transaction, now, &expired)? else {
            return Ok(expired.entries >= limit);
        };
        tracing::error!(%broken, "expired audit entries are kept, the audit log is broken");
        match broken {
            Broken::Entry(id) => end = id,
            Broken::Anchor(_) => break,
        }
    }
    Ok(false)
}

/// Reads rows until [`CHUNK`] is reached. `write` appends the line of a row.
fn collect(
    mut rows: Rows<'_>,
    write: impl Fn(&Row<'_>, &mut Vec<u8>) -> rusqlite::Result<()>,
) -> rusqlite::Result<Option<Chunk>> {
    let mut lines = Vec::new();
    let mut last_id = None;
    while lines.len() < CHUNK
        && let Some(row) = rows.next()?
    {
        write(row, &mut lines)?;
        lines.push(b'\n');
        last_id = Some(row.get("id")?);
    }
    Ok(last_id.map(|last_id| Chunk { lines, last_id }))
}

/// An entry that someone edited until it cannot be read must not hold back those after it: its
/// line says so.
fn write_entry(
    row: &Row<'_>,
    tenant: Option<Tenant<'_>>,
    lines: &mut Vec<u8>,
) -> rusqlite::Result<()> {
    #[derive(Serialize)]
    struct Line<'a, T> {
        stream: &'static str,
        #[serde(skip_serializing_if = "Option::is_none")]
        tenant: Option<Tenant<'a>>,
        #[serde(flatten)]
        entry: T,
    }

    let stream = Stream::Audit.as_str();
    let line = Entry::from_row(row)
        .and_then(|entry| {
            to_json(&Line {
                stream,
                tenant,
                entry,
            })
        })
        .or_else(|error| {
            let id: i64 = row.get("id")?;
            let entry = json!({ "id": id, "error": error.to_string() });
            to_json(&Line {
                stream,
                tenant,
                entry,
            })
        })?;
    lines.extend_from_slice(line.as_bytes());
    Ok(())
}

#[cfg(test)]
mod tests {
    use futures_util::TryStreamExt as _;
    use serde_json::Value;
    use tracing::subscriber::with_default;

    use super::{
        super::testing::{NOW, add_entries, add_requests, ids, open, write},
        *,
    };

    const FIXTURE: &str = include_str!("../../../../ui/shared/fixtures/audit_page.json");

    /// The log that the web UI is tested with.
    async fn golden(db: &Db) -> Value {
        let page: Value = serde_json::from_str(FIXTURE).expect("JSON");
        write(db, |t| {
            t.execute(
                &format!(
                    "INSERT INTO audit_event ({columns}, hash) SELECT {values}, value ->> 'hash' \
                     FROM json_each(?1, '$.events')",
                    columns = Record::COLUMNS,
                    values = Record::COLUMNS
                        .split(", ")
                        .map(|column| match column {
                            "detail" => "value -> 'detail'".to_owned(),
                            column => format!("value ->> '{column}'"),
                        })
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                [FIXTURE],
            )?;
            Ok(())
        })
        .await
        .expect("a valid fixture");
        page
    }

    /// The ids of the matching entries, by following `next_before`.
    async fn pages(db: &Db, filter: &Value, limit: usize) -> Vec<i64> {
        let mut ids = Vec::new();
        let mut before = None;
        loop {
            let filter: Filter = serde_json::from_value(filter.clone()).expect("a filter");
            let page = db.read(move |conn| page(conn, &filter, before, limit));
            let page = page.await.expect("readable");
            assert!(page.events.len() <= limit);
            ids.extend(page.events.iter().map(|entry| entry.record.id));
            before = page.next_before;
            if before.is_none() {
                return ids;
            }
        }
    }

    async fn downloaded(db: &Arc<Db>, filter: Filter) -> Vec<Value> {
        let lines: Vec<Bytes> = download(Arc::clone(db), filter)
            .try_collect()
            .await
            .expect("readable");
        lines
            .concat()
            .split_inclusive(|&b| b == b'\n')
            .map(parse)
            .collect()
    }

    fn parse(line: &[u8]) -> Value {
        serde_json::from_slice(line).expect("a line of JSON")
    }

    #[tokio::test]
    async fn a_page_has_the_shape_that_the_web_ui_expects() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = open(&dir);
        let expected = golden(&db).await;
        let page = db.read(|conn| page(conn, &Filter::default(), None, 1000));
        let page = serde_json::to_value(page.await.expect("readable")).expect("serialises");
        assert_eq!(page, expected);
    }

    #[tokio::test]
    async fn filters_and_paging_return_every_match_once() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = Arc::new(open(&dir));
        let events = golden(&db).await;
        let events = events["events"].as_array().expect("events");
        // Entry 1049 is a second newer than the one after it: the clock was set back.
        write(&db, |t| {
            Ok(t.execute(
                "UPDATE audit_event SET ts = 1798494481000 WHERE id = 1049",
                [],
            )?)
        })
        .await
        .expect("an entry");
        let all = |filter: &dyn Fn(&Value) -> bool| -> Vec<i64> {
            let events = events.iter().filter(|event| filter(event));
            events
                .map(|event| event["id"].as_i64().expect("an id"))
                .collect()
        };
        for (filter, expected) in [
            (json!({}), all(&|_| true)),
            (json!({ "from": 1_798_494_481_000_i64 }), vec![1049]),
            (json!({ "from": 1_798_494_480_000_i64 }), vec![1050, 1049]),
            (
                json!({ "from": 1_798_494_480_001_i64, "kind": "login.accepted" }),
                vec![],
            ),
            (json!({ "from": i64::MAX }), vec![]),
            (json!({ "to": 1_797_631_200_000_i64 }), vec![1027]),
            (json!({ "kind": "invite.refused" }), vec![1031, 1027]),
            (
                json!({ "severity": "warning" }),
                all(&|event| event["severity"] == "warning"),
            ),
            (json!({ "user_id": 3 }), vec![1029]),
            (
                json!({ "ip": "10.20.0.40", "kind": "login.refused" }),
                vec![1029],
            ),
        ] {
            assert_eq!(pages(&db, &filter, 1).await, expected, "{filter} by 1");
            assert_eq!(pages(&db, &filter, 200).await, expected, "{filter} by 200");
            let filter_ = serde_json::from_value(filter.clone()).expect("a filter");
            let lines = downloaded(&db, filter_).await;
            let ids = lines
                .iter()
                .rev()
                .map(|line| line["id"].as_i64().expect("an id"));
            assert_eq!(ids.collect::<Vec<_>>(), expected, "download of {filter}");
        }
    }

    #[tokio::test]
    async fn a_download_is_a_snapshot_in_chunks() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = Arc::new(open(&dir));
        add_entries(&db, 0..3000).await;
        let lines = download(Arc::clone(&db), Filter::default());
        let mut lines = std::pin::pin!(lines);
        let mut chunks = vec![lines.try_next().await.expect("readable").expect("entries")];
        // No connection is held meanwhile: writes go on, and the download does not follow them.
        add_entries(&db, 0..3000).await;
        while let Some(chunk) = lines.try_next().await.expect("readable") {
            chunks.push(chunk);
        }
        assert!(chunks.len() > 2, "{} chunks", chunks.len());
        assert!(chunks.iter().all(|chunk| chunk.len() < CHUNK + 1000));
        let lines = chunks.concat();
        let ids = lines
            .split_inclusive(|&b| b == b'\n')
            .map(|line| parse(line)["id"].as_i64());
        assert!(ids.eq((1..=3000).map(Some)));
    }

    #[tokio::test]
    async fn an_entry_that_cannot_be_read_does_not_hide_the_next() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = Arc::new(open(&dir));
        add_entries(&db, 0..4).await;
        write(&db, |t| {
            t.execute("UPDATE audit_event SET detail = '{' WHERE id = 1", [])?;
            t.execute(
                "UPDATE audit_event SET kind = CAST(x'ff' AS TEXT) WHERE id = 2",
                [],
            )?;
            let forged = "{\"a\":\n{\"stream\":\"audit\",\"id\":99}\n}";
            t.execute("UPDATE audit_event SET detail = ?1 WHERE id = 3", [forged])?;
            Ok(())
        })
        .await
        .expect("entries");
        let lines = downloaded(&db, Filter::default()).await;
        let is_error: Vec<_> = lines.iter().map(|line| line["error"].is_string()).collect();
        assert_eq!(is_error, [true, true, true, false]);
        assert_eq!(lines[1]["id"], 2);
    }

    #[tokio::test]
    async fn a_request_line_has_every_column() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = open(&dir);
        add_requests(&db, [5]).await;
        let read = db.read(|conn| {
            let columns: Vec<String> = conn
                .prepare("SELECT name FROM pragma_table_info('usage')")?
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            Ok::<_, rusqlite::Error>((columns, Stream::Usage.lines_after(conn, Some("acme"), 0)?))
        });
        let (mut columns, chunk) = read.await.expect("readable");
        let line = parse(&chunk.expect("one record").lines);
        columns.extend(["stream", "tenant"].map(str::to_owned));
        columns.sort_unstable();
        let line = line.as_object().expect("an object");
        assert!(line.keys().eq(&columns), "{line:?}");
        assert_eq!(line["stream"], "usage");
        assert_eq!(line["tenant"], "acme");
        assert_eq!(line["estimated"], true);
        assert_eq!(line["endpoint_id"], Value::Null);
        assert_eq!(line["user_agent"], "a\"b");
    }

    /// Purges in all batches. Returns the count that was announced before.
    async fn purge(db: &Db, stream: Stream, before: i64, is_exporting: bool) -> i64 {
        let before = Timestamp::from_millisecond(before).expect("valid");
        let count = db.read(move |conn| stream.count_expired(conn, NOW, before));
        let count = count.await.expect("readable");
        while write(db, move |t| {
            Ok(stream.purge(t, NOW, before, is_exporting)?)
        })
        .await
        .expect("purges")
        {}
        count
    }

    async fn verified(db: &Db) -> Result<u64, Broken> {
        db.read(audit::verify).await.expect("readable")
    }

    #[tokio::test]
    async fn a_purge_removes_only_the_expired_start_of_the_log() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = open(&dir);
        // The clock was set back, was ahead for a moment, and was behind for the last one.
        let ahead = NOW.as_millisecond() + 1;
        add_entries(&db, [20, 10, ahead, 15, ahead, 30, 40, 5]).await;
        assert_eq!(purge(&db, Stream::Audit, 30, false).await, 4);
        assert_eq!(ids(&db, "audit_event").await, [5, 6, 7, 8, 9]);
        let detail = db.read(|conn| {
            let query = "SELECT detail FROM audit_event WHERE id = 9";
            conn.query_row(query, [], |row| row.get::<_, String>(0))
        });
        assert_eq!(
            detail.await.expect("the purge entry"),
            r#"{"anchor":4,"entries":4,"from":10,"to":1800000000001}"#
        );
        assert_eq!(verified(&db).await, Ok(5));

        // Again with nothing to do, then with the purge entry of the first time.
        assert_eq!(purge(&db, Stream::Audit, 30, false).await, 0);
        assert_eq!(ids(&db, "audit_event").await, [5, 6, 7, 8, 9]);
        assert_eq!(verified(&db).await, Ok(5));
        assert_eq!(purge(&db, Stream::Audit, ahead, false).await, 5);
        assert_eq!(ids(&db, "audit_event").await, [10]);
        assert_eq!(verified(&db).await, Ok(1));

        write(&db, |t| {
            Ok(t.execute("DELETE FROM audit_event WHERE id = 10", [])?)
        })
        .await
        .expect("an entry");
        assert_eq!(verified(&db).await, Err(Broken::Anchor(9)));
    }

    #[tokio::test]
    async fn a_purge_does_not_hide_where_the_log_is_broken() {
        for (case, tampering, left, broken) in [
            (
                "start deleted",
                "DELETE FROM audit_event WHERE id <= 3",
                &[4, 5, 6][..],
                Broken::Entry(4),
            ),
            (
                "edited",
                "UPDATE audit_event SET username = 'eve' WHERE id = 4",
                &[4, 5, 6, 7],
                Broken::Entry(4),
            ),
            (
                "start removed as if by retention",
                "UPDATE audit_anchor SET (id, hash) = \
                 (SELECT id, hash FROM audit_event WHERE id = 2); \
                 DELETE FROM audit_event WHERE id <= 2; \
                 UPDATE audit_event SET kind = 'audit.purged', detail = '{' WHERE id = 6",
                &[3, 4, 5, 6],
                Broken::Anchor(2),
            ),
        ] {
            let dir = tempfile::tempdir().expect("temp dir");
            let db = open(&dir);
            // All but the last have expired.
            add_entries(&db, [10, 20, 30, 40, 50, 100]).await;
            write(&db, move |t| Ok(t.execute_batch(tampering)?))
                .await
                .expect(case);
            let log = tempfile::NamedTempFile::new_in(&dir).expect("a new file");
            let subscriber = tracing_subscriber::fmt()
                .with_writer(log.reopen().expect("exists"))
                .finish();
            let before = Timestamp::from_millisecond(60).expect("valid");
            let purge = move |t: &Transaction<'_>| Stream::Audit.purge(t, NOW, before, false);
            // The writer has its own thread.
            let has_more = db.write(move |t| with_default(subscriber, || purge(t)));
            assert!(!has_more.await.expect("no failure"), "{case}");
            assert_eq!(ids(&db, "audit_event").await, left, "{case}");
            assert!(verified(&db).await.is_err(), "{case}");
            let log = tokio::fs::read_to_string(log.path()).await.expect(case);
            assert!(log.contains(&broken.to_string()), "{case}: {log}");
        }
    }

    #[tokio::test]
    async fn requests_expire_one_by_one() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = open(&dir);
        add_requests(&db, [10, 40, 20, 30]).await;
        assert_eq!(purge(&db, Stream::Usage, 30, false).await, 2);
        assert_eq!(ids(&db, "usage").await, [2, 4]);
        assert_eq!(ids(&db, "audit_event").await, [0; 0]);
    }

    #[tokio::test]
    async fn only_exported_rows_are_purged_while_the_export_is_on() {
        for (stream, table) in [(Stream::Audit, "audit_event"), (Stream::Usage, "usage")] {
            let dir = tempfile::tempdir().expect("temp dir");
            let db = open(&dir);
            add_entries(&db, [1, 2, 3]).await;
            add_requests(&db, [1, 2, 3]).await;
            assert_eq!(purge(&db, stream, 100, true).await, 3, "{table}");
            assert_eq!(ids(&db, table).await, [1, 2, 3]);
            write(&db, move |t| Ok(stream.set_exported(t, 2)?))
                .await
                .expect("stored");
            assert_eq!(purge(&db, stream, 100, true).await, 3, "{table}");
            assert_eq!(ids(&db, table).await[0], 3);
            assert_eq!(purge(&db, stream, 100, false).await, 1, "{table}, off");
        }
    }

    #[tokio::test]
    async fn a_large_purge_is_split() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = open(&dir);
        let count = i64::from(PURGE_BATCH) + 1;
        add_entries(&db, 0..count).await;
        add_requests(&db, 0..count).await;
        assert_eq!(purge(&db, Stream::Usage, count, false).await, count);
        assert_eq!(ids(&db, "usage").await, [0; 0]);
        assert_eq!(purge(&db, Stream::Audit, count, false).await, count);
        assert_eq!(ids(&db, "audit_event").await, [count + 1, count + 2]);
        assert_eq!(verified(&db).await, Ok(2));

        // More entries of a clock that was ahead than one batch has do not stop it.
        let dir = tempfile::tempdir().expect("temp dir");
        let db = open(&dir);
        let ahead = NOW.as_millisecond() + 1;
        add_entries(&db, (0..count).map(move |n| ahead + n).chain([1])).await;
        assert_eq!(purge(&db, Stream::Audit, 2, false).await, count + 1);
        assert_eq!(ids(&db, "audit_event").await, [count + 2]);
        assert_eq!(verified(&db).await, Ok(1));
    }
}
