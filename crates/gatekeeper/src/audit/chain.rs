//! The hash chain: `hash` = SHA-384, in hex, over the previous entry's `hash` and this entry's
//! canonical JSON. It starts at the anchor and proves edits and gaps.

use std::fmt::Write as _;

use aws_lc_rs::digest::{Context, SHA384};
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension as _, Row, Transaction, params};
use serde_json::Map;

use super::{Actor, Event, Kind, Record, Severity, to_json};

/// Where the chain is broken, by entry id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Broken {
    /// The first entry that does not follow from the one before it.
    #[error("entry {0} was changed, or entries just before it are missing")]
    Entry(i64),
    /// The anchor was moved by something else than retention.
    #[error("the entries up to {0} are missing, and no entry says that retention removed them")]
    Anchor(i64),
}

/// Entries at the start of the log that retention may remove.
#[derive(Debug, Clone, Copy)]
pub struct Expired {
    pub entries: i64,
    /// The earliest time, in unix milliseconds.
    pub from: i64,
    /// The latest time.
    pub to: i64,
    pub last_id: i64,
}

/// An entry's place in the chain.
struct Link {
    id: i64,
    hash: String,
}

impl Link {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            hash: row.get(1)?,
        })
    }

    fn anchor(conn: &Connection) -> rusqlite::Result<Self> {
        conn.query_row("SELECT id, hash FROM audit_anchor", [], Self::from_row)
    }

    /// The hash of `record` as the next entry.
    fn next_hash(&self, record: &Record) -> rusqlite::Result<String> {
        let mut context = Context::new(&SHA384);
        context.update(self.hash.as_bytes());
        context.update(to_json(record)?.as_bytes());
        let digest = context.finish();
        let mut hex = String::with_capacity(2 * digest.as_ref().len());
        for byte in digest.as_ref() {
            // Writing to a string cannot fail.
            let _ = write!(hex, "{byte:02x}");
        }
        Ok(hex)
    }
}

/// Removes `expired`, lets the chain start after it and records that. Changes nothing when the chain
/// is broken there: the new start would hide it.
pub fn remove_start(
    transaction: &Transaction<'_>,
    now: Timestamp,
    expired: &Expired,
) -> rusqlite::Result<Result<(), Broken>> {
    let last = match check(transaction, expired.last_id)? {
        Ok((_, last)) => last,
        Err(broken) => return Ok(Err(broken)),
    };
    transaction
        .prepare_cached("UPDATE audit_anchor SET id = ?1, hash = ?2")?
        .execute(params![last.id, last.hash])?;
    transaction
        .prepare_cached("DELETE FROM audit_event WHERE id <= ?1")?
        .execute([last.id])?;
    let event = Event {
        kind: Kind::AuditPurged,
        severity: Severity::Info,
        actor: Actor::default(),
        target: None,
        detail: Map::from_iter([
            ("entries".to_owned(), expired.entries.into()),
            ("from".to_owned(), expired.from.into()),
            ("to".to_owned(), expired.to.into()),
            ("anchor".to_owned(), last.id.into()),
        ]),
    };
    append(transaction, Record::new(now, &event, 1))?;
    Ok(Ok(()))
}

pub(super) fn append(transaction: &Transaction<'_>, mut record: Record) -> rusqlite::Result<i64> {
    let last = transaction
        .prepare_cached("SELECT id, hash FROM audit_event ORDER BY id DESC LIMIT 1")?
        .query_row([], Link::from_row)
        .optional()?;
    let last = match last {
        Some(last) => last,
        None => Link::anchor(transaction)?,
    };
    record.id = last.id + 1;
    let hash = last.next_hash(&record)?;
    transaction
        .prepare_cached(&format!(
            "INSERT INTO audit_event ({}, hash) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            Record::COLUMNS
        ))?
        .execute(params![
            record.id,
            record.ts,
            record.severity,
            record.kind,
            record.user_id,
            record.username,
            record.key_fingerprint,
            record.conn_id,
            record.ip,
            record.target,
            record.detail,
            record.count,
            hash,
        ])?;
    Ok(record.id)
}

/// Checks the whole chain. Returns how many entries it has, or where it is broken.
pub fn verify(conn: &Connection) -> rusqlite::Result<Result<u64, Broken>> {
    Ok(check(conn, i64::MAX)?.map(|(checked, _)| checked))
}

/// Walks the chain from the anchor to the entry `last_id`, then looks for the entry that explains
/// where the anchor is. Returns how many entries it checked and the last of them.
fn check(conn: &Connection, last_id: i64) -> rusqlite::Result<Result<(u64, Link), Broken>> {
    let mut last = Link::anchor(conn)?;
    let anchor = last.id;
    let mut checked = 0;
    let mut statement = conn.prepare_cached(&format!(
        "SELECT {}, hash FROM audit_event WHERE id <= ?1 ORDER BY id",
        Record::COLUMNS
    ))?;
    let mut rows = statement.query([last_id])?;
    while let Some(row) = rows.next()? {
        let id = row.get("id")?;
        let stored = row.get_ref("hash")?;
        // A row that cannot be read back was not written by `append`.
        match Record::from_row(row).and_then(|record| last.next_hash(&record)) {
            Ok(hash) if stored.as_str().is_ok_and(|stored| stored == hash) => {
                last = Link { id, hash };
            }
            _ => return Ok(Err(Broken::Entry(id))),
        }
        checked += 1;
    }
    // An entry after `last_id` may have been edited until its `detail` is not JSON.
    let is_explained = anchor == 0
        || conn
            .prepare_cached(
                "SELECT EXISTS (SELECT 1 FROM audit_event WHERE kind = ?1 \
                 AND iif(json_valid(detail), detail ->> 'anchor', NULL) = ?2)",
            )?
            .query_row(params![Kind::AuditPurged.as_str(), anchor], |row| {
                row.get(0)
            })?;
    Ok(if is_explained {
        Ok((checked, last))
    } else {
        Err(Broken::Anchor(anchor))
    })
}
