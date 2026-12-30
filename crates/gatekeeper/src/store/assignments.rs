//! Which global providers and models each tenant may use and how much of them, in the service's
//! database.

use std::{
    collections::BTreeSet,
    num::{NonZeroI64, NonZeroU64},
    sync::Arc,
};

use foldhash::HashMap;
use gk_policy::{Assigned, Limit, Monthly, Qos, counted_budget};
use jiff::{Timestamp, tz::TimeZone};
use rusqlite::{Connection, OptionalExtension as _, Row, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Change, column, providers, settings::valid_warn_percent, tenants};
use crate::{audit::Actor, catalog::Model, error::ApiError};

/// A provider that is assigned to a tenant.
#[derive(Serialize)]
pub struct Assignment {
    #[serde(skip)]
    pub tenant_id: i64,
    pub provider_id: i64,
    /// Its name.
    pub provider: String,
    #[serde(flatten)]
    pub terms: AssignmentUpdate,
    /// The terms as requests are counted against them.
    #[serde(skip)]
    pub limits: Assigned,
}

impl Assignment {
    /// Whether the tenant may use this model of the service.
    pub fn covers(&self, model: &Model) -> bool {
        model.provider_id == self.provider_id && self.terms.models.contains(model.id)
    }
}

/// Everything about an assignment that can change.
#[derive(Serialize, Deserialize)]
pub struct AssignmentUpdate {
    pub models: Models,
    pub rpm: Limit,
    pub concurrency: Limit,
    /// Micro-USD per calendar month.
    pub budget: Limit<NonZeroU64>,
    pub tokens_in: Limit<NonZeroU64>,
    pub tokens_out: Limit<NonZeroU64>,
    /// Which tenant goes first when an endpoint has no free slot.
    pub class: Qos,
    pub warn_percent: u8,
}

/// `"all"` or a list of ids. Only published ones can be used.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Models {
    All,
    #[serde(untagged)]
    Only(BTreeSet<i64>),
}

impl Models {
    /// Whether the model of the assigned provider is assigned too.
    pub fn contains(&self, model_id: i64) -> bool {
        match self {
            Self::All => true,
            Self::Only(ids) => ids.contains(&model_id),
        }
    }
}

impl AssignmentUpdate {
    const COLUMNS: &str = "all_models, rpm, concurrency, budget, tokens_in, tokens_out, class, \
                           warn_percent, tenant_id, provider_id";

    fn from_row(conn: &Connection, row: &Row<'_>) -> rusqlite::Result<Self> {
        let requests = |column| row.get(column).map(Option::into);
        let amount = |column| {
            let max: Option<NonZeroI64> = row.get(column)?;
            Ok::<_, rusqlite::Error>(max.map(NonZeroI64::unsigned_abs).into())
        };
        let ids: [i64; 2] = [row.get(8)?, row.get(9)?];
        Ok(Self {
            models: if row.get(0)? {
                Models::All
            } else {
                let models = conn
                    .prepare_cached(
                        "SELECT model_id FROM assignment_model \
                         WHERE tenant_id = ?1 AND provider_id = ?2",
                    )?
                    .query_map(ids, |row| row.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                Models::Only(models)
            },
            rpm: requests(1)?,
            concurrency: requests(2)?,
            budget: amount(3)?,
            tokens_in: amount(4)?,
            tokens_out: amount(5)?,
            class: column::variant(row, 6)?,
            warn_percent: row.get(7)?,
        })
    }

    fn limits(&self, provider: i64, zone: TimeZone) -> Assigned {
        let budget = self.budget.max();
        Assigned {
            provider,
            rpm: self.rpm.max(),
            concurrency: self.concurrency.max(),
            monthly: Monthly {
                budget: budget.map(counted_budget),
                tokens_in: self.tokens_in.max(),
                tokens_out: self.tokens_out.max(),
            },
            zone,
            warn_percent: self.warn_percent,
        }
    }
}

/// Every assignment, by tenant and then by the provider's id. Months begin in `zone`.
pub fn all(
    conn: &Connection,
    zone: &TimeZone,
) -> rusqlite::Result<HashMap<i64, Vec<Arc<Assignment>>>> {
    let mut assignments = HashMap::<_, Vec<_>>::default();
    let mut rows = conn.prepare_cached(&format!(
        "SELECT {}, provider.name FROM assignment JOIN provider ON provider.id = provider_id \
         ORDER BY tenant_id, provider_id",
        AssignmentUpdate::COLUMNS
    ))?;
    let mut rows = rows.query([])?;
    while let Some(row) = rows.next()? {
        let terms = AssignmentUpdate::from_row(conn, row)?;
        let (tenant_id, provider_id) = (row.get(8)?, row.get(9)?);
        let assignment = Assignment {
            tenant_id,
            provider_id,
            provider: row.get(10)?,
            limits: terms.limits(provider_id, zone.clone()),
            terms,
        };
        let of_tenant = assignments.entry(tenant_id).or_default();
        of_tenant.push(Arc::new(assignment));
    }
    Ok(assignments)
}

fn get(conn: &Connection, ids: [i64; 2]) -> rusqlite::Result<Option<AssignmentUpdate>> {
    conn.prepare_cached(&format!(
        "SELECT {} FROM assignment WHERE tenant_id = ?1 AND provider_id = ?2",
        AssignmentUpdate::COLUMNS
    ))?
    .query_row(ids, |row| AssignmentUpdate::from_row(conn, row))
    .optional()
}

/// The ids of the tenant and the provider, and what the audit log calls the assignment.
fn find(conn: &Connection, slug: &str, provider_id: i64) -> Result<([i64; 2], String), ApiError> {
    let tenant_id = tenants::by_slug(conn, slug)?;
    let provider = providers::provider_name(conn, provider_id)?;
    Ok(([tenant_id, provider_id], format!("{slug}/{provider}")))
}

/// Assigns the provider to the tenant or changes the terms.
pub fn put(
    transaction: &Transaction<'_>,
    now: Timestamp,
    actor: Actor<'_>,
    (slug, provider_id): (&str, i64),
    terms: &AssignmentUpdate,
) -> Result<(), ApiError> {
    let (ids, target) = find(transaction, slug, provider_id)?;
    valid_warn_percent(terms.warn_percent)?;
    let old = get(transaction, ids)?;
    let old = old.map_or(Ok(Value::Null), |old| audited(transaction, &old))?;
    remove(transaction, ids)?;
    let [tenant_id, provider_id] = ids;
    transaction
        .prepare_cached(&format!(
            "INSERT INTO assignment ({}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            AssignmentUpdate::COLUMNS
        ))?
        .execute(params![
            matches!(terms.models, Models::All),
            terms.rpm.max(),
            terms.concurrency.max(),
            amount(terms.budget)?,
            amount(terms.tokens_in)?,
            amount(terms.tokens_out)?,
            json!(terms.class).as_str(),
            terms.warn_percent,
            tenant_id,
            provider_id,
        ])?;
    if let Models::Only(models) = &terms.models {
        let ids = json!(models).to_string();
        let found = transaction
            .prepare_cached(
                "INSERT INTO assignment_model (tenant_id, provider_id, model_id) \
                 SELECT ?1, provider_id, id FROM model \
                 WHERE provider_id = ?2 AND id IN (SELECT value FROM json_each(?3))",
            )?
            .execute(params![tenant_id, provider_id, ids])?;
        if found < models.len() {
            return Err(ApiError::InvalidRequest(
                "Only models of the assigned provider can be chosen.",
            ));
        }
    }
    let new = audited(transaction, terms)?;
    Change::edited("assignment", &target, old, new).append(transaction, now, actor)
}

/// Withdraws the provider from the tenant.
pub fn delete(
    transaction: &Transaction<'_>,
    now: Timestamp,
    actor: Actor<'_>,
    (slug, provider_id): (&str, i64),
) -> Result<(), ApiError> {
    let (ids, target) = find(transaction, slug, provider_id)?;
    let old = get(transaction, ids)?.ok_or(ApiError::NotFound)?;
    let old = audited(transaction, &old)?;
    remove(transaction, ids)?;
    Change::deleted("assignment", &target, old).append(transaction, now, actor)
}

/// The chosen models go with it.
fn remove(transaction: &Transaction<'_>, ids: [i64; 2]) -> rusqlite::Result<usize> {
    transaction
        .prepare_cached("DELETE FROM assignment WHERE tenant_id = ?1 AND provider_id = ?2")?
        .execute(ids)
}

/// As stored; `None` is unlimited.
fn amount(limit: Limit<NonZeroU64>) -> Result<Option<i64>, ApiError> {
    let max = limit.max().map(|max| i64::try_from(max.get()));
    max.transpose()
        .map_err(|_| ApiError::InvalidRequest("A monthly limit is too large."))
}

/// The terms with the names of the chosen models.
fn audited(conn: &Connection, terms: &AssignmentUpdate) -> rusqlite::Result<Value> {
    let mut fields = json!(terms);
    if let Models::Only(models) = &terms.models {
        let mut name = conn.prepare_cached("SELECT public_name FROM model WHERE id = ?1")?;
        let names = models
            .iter()
            .map(|id| name.query_row([id], |row| row.get(0)));
        fields["models"] = names.collect::<rusqlite::Result<Vec<String>>>()?.into();
    }
    Ok(fields)
}

#[cfg(test)]
pub mod testing {
    use super::*;

    /// All models of the provider for the tenant, without a limit.
    pub fn unlimited(tenant_id: i64, provider_id: i64) -> Arc<Assignment> {
        let terms = AssignmentUpdate {
            models: Models::All,
            rpm: Limit::Unlimited,
            concurrency: Limit::Unlimited,
            budget: Limit::Unlimited,
            tokens_in: Limit::Unlimited,
            tokens_out: Limit::Unlimited,
            class: Qos::Normal,
            warn_percent: 80,
        };
        Arc::new(Assignment {
            tenant_id,
            provider_id,
            provider: "p".to_owned(),
            limits: terms.limits(provider_id, TimeZone::UTC),
            terms,
        })
    }
}
