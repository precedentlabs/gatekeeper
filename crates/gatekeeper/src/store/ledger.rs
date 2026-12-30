//! What the tenants used of the service's models, per day, in the service's database: invoices come
//! from it, and the month of an assignment goes on from it after a restart. No row is ever removed.

use std::sync::Arc;

use foldhash::HashMap;
use gk_policy::{Counted, Month, Spent};
use jiff::{civil::Date, tz::TimeZone};
use rusqlite::{Connection, Transaction, params};
use serde::{Deserialize, Serialize};

use super::{
    usage::{Completion, saturated},
    usage_report::{Bucket, Range, SUMS},
};
use crate::{catalog::Model, error::ApiError, prices::Usage};

/// The addition stops at the largest number that SQLite has.
const ADD: &str = "INSERT INTO ledger (tenant_id, day, provider_id, model_id, provider_name, \
    model_name, requests, estimated, tok_in, tok_cache_read, tok_cache_write, tok_out, cost_nusd) \
    VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13) \
    ON CONFLICT (tenant_id, day, provider_id, model_id) DO UPDATE SET \
    provider_name = excluded.provider_name, model_name = excluded.model_name, \
    requests = requests + excluded.requests, estimated = estimated + excluded.estimated, \
    tok_in = tok_in + min(excluded.tok_in, 9223372036854775807 - tok_in), \
    tok_cache_read = \
        tok_cache_read + min(excluded.tok_cache_read, 9223372036854775807 - tok_cache_read), \
    tok_cache_write = \
        tok_cache_write + min(excluded.tok_cache_write, 9223372036854775807 - tok_cache_write), \
    tok_out = tok_out + min(excluded.tok_out, 9223372036854775807 - tok_out), \
    cost_nusd = cost_nusd + min(excluded.cost_nusd, 9223372036854775807 - cost_nusd)";

/// The days of the month `?1`, each as text like the month.
const IN_MONTH: &str = "day BETWEEN ?1 || '-01' AND ?1 || '-31'";

/// The rows with their tenants, which stay when they are deleted. In this order each tenant's days
/// are found by the primary key, however old the ledger is.
const WITH_TENANT: &str = "tenant CROSS JOIN ledger ON tenant_id = tenant.id";

/// What is added up in one row. The ids are those of the service.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Key {
    pub tenant: i64,
    /// In the server's timezone.
    pub day: Date,
    pub provider: i64,
    pub model: i64,
}

#[derive(Clone)]
pub struct Used {
    /// Of one of the requests, for the names.
    pub model: Arc<Model>,
    pub amounts: Amounts,
}

/// Requests, those of them that are estimated, input tokens, those read from the cache, those written
/// to it, output tokens and nano-USD.
pub type Amounts = [i64; 7];

/// What is written together.
pub type Batch = HashMap<Key, Used>;

/// A line of an invoice: what a tenant used of one model in a month.
#[derive(Serialize)]
pub struct InvoiceRow {
    pub tenant_id: i64,
    /// The slug, which a later tenant may have too.
    pub tenant: String,
    /// The last one the tenant had, whatever it was in that month.
    pub name: String,
    /// The names of the provider and the model at that time.
    pub provider: String,
    pub model: String,
    pub requests: i64,
    pub estimated: i64,
    pub tok_in: i64,
    pub tok_cache_read: i64,
    pub tok_cache_write: i64,
    pub tok_out: i64,
    pub cost_nusd: i64,
}

/// What the sums of all tenants are split by.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Group {
    /// The slug, with ` (deleted)` after that of a deleted tenant. Several of these may share it, but
    /// not their sums.
    Tenant,
    Provider,
    Model,
}

/// What one request adds.
pub fn amounts(completion: &Completion) -> Amounts {
    let usage = &completion.usage;
    [
        1,
        completion.estimated.into(),
        saturated(usage.input_uncached),
        saturated(usage.cache_read),
        saturated(usage.cache_write),
        saturated(usage.output),
        completion.cost_nusd,
    ]
}

pub fn add(transaction: &Transaction<'_>, batch: &Batch) -> rusqlite::Result<()> {
    let mut statement = transaction.prepare_cached(ADD)?;
    for (key, Used { model, amounts }) in batch {
        let [
            requests,
            estimated,
            input,
            cache_read,
            cache_write,
            output,
            cost,
        ] = amounts;
        statement.execute(params![
            key.tenant,
            key.day.to_string(),
            key.provider,
            key.model,
            model.provider,
            model.public_name,
            requests,
            estimated,
            input,
            cache_read,
            cache_write,
            output,
            cost,
        ])?;
    }
    Ok(())
}

/// What the tenant used in the month of each provider that is or was assigned to it, as
/// [`gk_policy::Counters::restore`] takes it.
pub fn spent(
    conn: &Connection,
    tenant: i64,
    month: Month,
) -> rusqlite::Result<Vec<(Counted, Month, Spent)>> {
    conn.prepare_cached(&format!(
        "SELECT provider_id, {SUMS} FROM ledger WHERE {IN_MONTH} AND tenant_id = ?2 \
         GROUP BY provider_id"
    ))?
    .query_map(params![month.to_string(), tenant], |row| {
        // Never negative: they are sums of counts.
        let amount = |column| row.get::<_, i64>(column).map(i64::unsigned_abs);
        let usage = Usage {
            input_uncached: amount(1)?,
            cache_read: amount(2)?,
            cache_write: amount(3)?,
            output: amount(4)?,
        };
        let provider = row.get(0)?;
        Ok((
            Counted::Assigned { provider },
            month,
            usage.spent(row.get(5)?),
        ))
    })?
    .collect()
}

/// The invoices of all tenants, also of deleted ones, or of those that have or had the slug.
pub fn invoices(
    conn: &Connection,
    month: Month,
    slug: Option<&str>,
) -> rusqlite::Result<Vec<InvoiceRow>> {
    conn.prepare_cached(&format!(
        "SELECT tenant_id, slug, name, provider_name, model_name, sum(requests), sum(estimated), \
           {SUMS} \
         FROM {WITH_TENANT} WHERE {IN_MONTH} AND slug = coalesce(?2, slug) \
         GROUP BY tenant_id, provider_name, model_name \
         ORDER BY tenant_id, provider_name, model_name"
    ))?
    .query_map(params![month.to_string(), slug], |row| {
        Ok(InvoiceRow {
            tenant_id: row.get(0)?,
            tenant: row.get(1)?,
            name: row.get(2)?,
            provider: row.get(3)?,
            model: row.get(4)?,
            requests: row.get(5)?,
            estimated: row.get(6)?,
            tok_in: row.get(7)?,
            tok_cache_read: row.get(8)?,
            tok_cache_write: row.get(9)?,
            tok_out: row.get(10)?,
            cost_nusd: row.get(11)?,
        })
    })?
    .collect()
}

/// The sums of all tenants for each day of `zone` that the range touches, always of the whole day.
pub fn report(
    conn: &Connection,
    zone: &TimeZone,
    range: &Range,
    group: Group,
) -> Result<Vec<Bucket>, ApiError> {
    let (key, id) = match group {
        Group::Tenant => (
            "slug || iif(deleted_at IS NULL, '', ' (deleted)')",
            "tenant_id",
        ),
        Group::Provider => ("provider_name", "provider_name"),
        Group::Model => ("model_name", "model_name"),
    };
    let mut statement = conn.prepare_cached(&format!(
        "SELECT {key}, sum(requests), {SUMS}, 0 FROM {WITH_TENANT} WHERE day = ?1 \
         GROUP BY {id} ORDER BY 1, {id}"
    ))?;
    let mut buckets = Vec::new();
    for span in range.spans(zone)? {
        let mut rows = statement.query([span.day.to_string()])?;
        while let Some(row) = rows.next()? {
            buckets.push(Bucket::from_row(span.ts, row)?);
        }
    }
    Ok(buckets)
}
