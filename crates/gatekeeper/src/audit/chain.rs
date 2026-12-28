//! The hash chain: `hash` = SHA-384, in hex, over the previous entry's `hash` and this entry's
//! canonical JSON. It starts at the anchor and proves edits and gaps.

use std::fmt::Write as _;

use aws_lc_rs::digest::{Context, SHA384};
use rusqlite::{Connection, OptionalExtension as _, Row, Transaction, params};

use super::Record;

/// The first entry that does not follow from the one before it: it was changed, or an entry
/// between the two is missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Broken {
    pub id: i64,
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
        let json = serde_json::to_vec(record)
            .map_err(|error| rusqlite::Error::ToSqlConversionFailure(error.into()))?;
        context.update(&json);
        let digest = context.finish();
        let mut hex = String::with_capacity(2 * digest.as_ref().len());
        for byte in digest.as_ref() {
            // Writing to a string cannot fail.
            let _ = write!(hex, "{byte:02x}");
        }
        Ok(hex)
    }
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

/// Walks the chain from the anchor. Returns how many entries it checked, or the first broken one.
pub fn verify(conn: &Connection) -> rusqlite::Result<Result<u64, Broken>> {
    let mut last = Link::anchor(conn)?;
    let mut checked = 0;
    let mut statement = conn.prepare(&format!(
        "SELECT {}, hash FROM audit_event ORDER BY id",
        Record::COLUMNS
    ))?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let id = row.get("id")?;
        let stored = row.get_ref("hash")?;
        // A row that cannot be read back was not written by `append`.
        match Record::from_row(row).and_then(|record| last.next_hash(&record)) {
            Ok(hash) if stored.as_str().is_ok_and(|stored| stored == hash) => {
                last = Link { id, hash };
            }
            _ => return Ok(Err(Broken { id })),
        }
        checked += 1;
    }
    Ok(Ok(checked))
}
