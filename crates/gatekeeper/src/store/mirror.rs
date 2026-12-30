//! The mirrors of what is assigned to a tenant, in its own database.
//!
//! They are rows of `provider` and `model` with the service's id beside their own, so that policies
//! and records name global providers and models by ids of the tenant. Only this module writes them.
//! They stay when an assignment ends, and with them the blocks of policies.

use foldhash::HashMap;
use rusqlite::{Connection, ToSql, Transaction, params};
use serde::Serialize;

use super::{assignments::Assignment, prices};
use crate::{catalog, prices::Prices};

pub struct Provider {
    pub id: i64,
    pub service_id: i64,
    pub name: String,
    pub models: Vec<Model>,
}

/// As it was when it was last assigned.
#[derive(Serialize)]
pub struct Model {
    pub id: i64,
    #[serde(skip)]
    pub service_id: i64,
    pub public_name: String,
    pub display_name: String,
    pub description: String,
    #[serde(flatten)]
    pub prices: Prices,
    /// An own published model has the same name, and requests for it go there.
    pub hidden_by_own: bool,
}

/// Every mirror, also of what is not assigned any more, in the order of the service: oldest first.
pub fn list(conn: &Connection) -> rusqlite::Result<Vec<Provider>> {
    let mut models = HashMap::<i64, Vec<Model>>::default();
    let mut rows = conn.prepare_cached(&format!(
        "SELECT provider_id, id, service_id, public_name, display_name, description, \
           EXISTS (SELECT 1 FROM model AS own WHERE own.public_name = model.public_name \
                   AND own.service_id IS NULL AND own.published), {} \
         FROM model WHERE service_id IS NOT NULL ORDER BY service_id",
        prices::COLUMNS
    ))?;
    let mut rows = rows.query([])?;
    while let Some(row) = rows.next()? {
        models.entry(row.get(0)?).or_default().push(Model {
            id: row.get(1)?,
            service_id: row.get(2)?,
            public_name: row.get(3)?,
            display_name: row.get(4)?,
            description: row.get(5)?,
            hidden_by_own: row.get(6)?,
            prices: prices::from_row(row, 7)?,
        });
    }
    conn.prepare_cached(
        "SELECT id, service_id, name FROM provider WHERE service_id IS NOT NULL ORDER BY service_id",
    )?
    .query_map([], |row| {
        let id = row.get(0)?;
        Ok(Provider {
            id,
            service_id: row.get(1)?,
            name: row.get(2)?,
            models: models.remove(&id).unwrap_or_default(),
        })
    })?
    .collect()
}

/// The columns that a mirror of the model has from it, in the order of the statements below.
fn columns(model: &catalog::Model) -> [&dyn ToSql; 9] {
    let prices = &model.prices;
    [
        &model.id,
        &model.provider_id,
        &model.public_name,
        &model.display_name,
        &model.description,
        &prices.input,
        &prices.cache_read,
        &prices.cache_write,
        &prices.output,
    ]
}

/// Whether [`write`] would change nothing.
pub fn is_current<'a>(
    conn: &Connection,
    offered: impl Iterator<Item = (&'a Assignment, impl Iterator<Item = &'a catalog::Model>)>,
) -> rusqlite::Result<bool> {
    let mut provider =
        conn.prepare_cached("SELECT 1 FROM provider WHERE service_id = ?1 AND name = ?2")?;
    let mut model = conn.prepare_cached(&format!(
        "SELECT 1 FROM model WHERE service_id = ?1 \
         AND (public_name, display_name, description, {}) IS (?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        prices::COLUMNS
    ))?;
    for (assignment, models) in offered {
        if !provider.exists(params![assignment.provider_id, assignment.provider])? {
            return Ok(false);
        }
        for assigned in models {
            if !model.exists(columns(assigned))? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// Adds the mirrors that are missing of what is `offered` to the tenant and brings the others up to
/// date. None is `published`: what serves the tenant's own models must not take one for such a model.
pub fn write<'a>(
    transaction: &Transaction<'_>,
    offered: impl Iterator<Item = (&'a Assignment, impl Iterator<Item = &'a catalog::Model>)>,
) -> rusqlite::Result<()> {
    let mut provider = transaction.prepare_cached(
        "INSERT INTO provider (service_id, name) VALUES (?1, ?2) \
         ON CONFLICT (service_id) DO UPDATE SET name = excluded.name",
    )?;
    let mut model = transaction.prepare_cached(&format!(
        "INSERT INTO model \
           (service_id, provider_id, public_name, display_name, description, {0}, published) \
         SELECT ?1, id, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0 FROM provider WHERE service_id = ?2 \
         ON CONFLICT (service_id) DO UPDATE SET (public_name, display_name, description, {0}) = \
           (excluded.public_name, excluded.display_name, excluded.description, \
            excluded.price_in, excluded.price_cache_read, excluded.price_cache_write, \
            excluded.price_out)",
        prices::COLUMNS
    ))?;
    for (assignment, models) in offered {
        provider.execute(params![assignment.provider_id, assignment.provider])?;
        for assigned in models {
            model.execute(columns(assigned))?;
        }
    }
    Ok(())
}
