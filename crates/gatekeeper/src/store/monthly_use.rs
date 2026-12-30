//! What the policies have counted in each month: added up in the transaction of the usage rows, so
//! that the counts go on after a restart, and audited where a limit is reached.

use foldhash::HashMap;
use gk_policy::{Counted, Crossed, Month, Monthly, MonthlyKind, Scope, Spent};
use gk_proto::limits::Source;
use jiff::{Timestamp, ToSpan as _, tz::TimeZone};
use rusqlite::{Connection, Transaction, params};
use serde_json::{Map, json};
use uuid::Uuid;

use super::{
    column, policies,
    usage::{Completion, saturated},
};
use crate::audit::{self, Event, Kind, Severity};

const USER: &str = "user";
const GROUP: &str = "group";

/// The addition stops at the largest number that SQLite has.
const ADD: &str = "INSERT INTO monthly_use \
    (block_id, scope, scope_id, month, cost_nusd, tokens_in, tokens_out) \
    VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
    ON CONFLICT (block_id, scope, scope_id, month) DO UPDATE SET \
    cost_nusd = cost_nusd + min(excluded.cost_nusd, 9223372036854775807 - cost_nusd), \
    tokens_in = tokens_in + min(excluded.tokens_in, 9223372036854775807 - tokens_in), \
    tokens_out = tokens_out + min(excluded.tokens_out, 9223372036854775807 - tokens_out)";

/// What a request counted toward the monthly limits.
#[derive(Debug, Default)]
pub struct Charged {
    pub spent: Spent,
    /// [`gk_policy::Permit::charges`].
    pub of: Monthly<Option<(Counted, Month)>>,
    /// What [`gk_policy::Permit::charge`] returned.
    pub crossed: Vec<Crossed>,
}

/// How [`Scope`] is named, in the database and in the ids of `GET /me/budgets`.
pub const fn scope_name(scope: Scope) -> (&'static str, i64) {
    match scope {
        Scope::User(id) => (USER, id),
        Scope::Group(id) => (GROUP, id),
    }
}

/// Who sets the limit that this counts for.
pub const fn source(of: Counted) -> Source {
    match of {
        Counted::Block { .. } => Source::Policy,
        Counted::Assigned { .. } => Source::Assignment,
    }
}

/// What requests add to the months of the limits of their paths, each to be written once.
#[derive(Default)]
pub struct Additions(HashMap<(Counted, Month), Spent>);

impl Additions {
    pub fn add(&mut self, charged: &Charged) {
        for kind in MonthlyKind::ALL {
            let amount = *charged.spent.get(kind);
            if let Some(counter) = *charged.of.get(kind)
                && amount > 0
            {
                let sum = self.0.entry(counter).or_default().get_mut(kind);
                *sum = sum.saturating_add(amount);
            }
        }
    }

    pub fn write(&self, transaction: &Transaction<'_>) -> rusqlite::Result<()> {
        let mut add = transaction.prepare_cached(ADD)?;
        for (&(of, month), spent) in &self.0 {
            // What an assignment counts is not stored here.
            let Counted::Block { block, scope } = of else {
                continue;
            };
            let (scope, scope_id) = scope_name(scope);
            add.execute(params![
                block.to_string(),
                scope,
                scope_id,
                month.to_string(),
                saturated(spent.budget),
                saturated(spent.tokens_in),
                saturated(spent.tokens_out),
            ])?;
        }
        Ok(())
    }
}

/// Writes the audit entries of the limits that the request brought to their warning level or used
/// up, those of an assignment too.
pub fn audit_crossed(
    transaction: &Transaction<'_>,
    completion: &Completion,
) -> rusqlite::Result<()> {
    for crossed in &completion.charged.crossed {
        let target = match crossed.of {
            Counted::Block { block, .. } => policies::block_name(transaction, block)?,
            Counted::Assigned { .. } => Some(completion.model.provider.as_ref().to_owned()),
        };
        let kind = crossed.kind;
        let detail = [
            ("limit", json!(kind)),
            ("source", json!(source(crossed.of))),
            ("shared", crossed.of.is_shared().into()),
            ("amount", kind.in_api_units(crossed.limit).into()),
            ("used", kind.in_api_units(crossed.used).into()),
            ("month", crossed.month.to_string().into()),
        ];
        let event = Event {
            kind: if crossed.used_up {
                Kind::LimitUsedUp
            } else {
                Kind::LimitWarning
            },
            severity: Severity::Warning,
            actor: (&completion.identity).into(),
            target: target.map(Into::into),
            detail: Map::from_iter(detail.map(|(key, value)| (key.to_owned(), value))),
        };
        audit::append(transaction, Timestamp::now(), &event)?;
    }
    Ok(())
}

/// Everything that is stored, as [`gk_policy::Counters::restore`] takes it.
pub fn all(conn: &Connection) -> rusqlite::Result<Vec<(Counted, Month, Spent)>> {
    conn.prepare_cached(
        "SELECT block_id, scope, scope_id, month, cost_nusd, tokens_in, tokens_out \
         FROM monthly_use",
    )?
    .query_map([], |row| {
        let id = row.get(2)?;
        let scope = column::parse(row, 1, |scope| match scope {
            USER => Ok(Scope::User(id)),
            GROUP => Ok(Scope::Group(id)),
            _ => Err("an unknown scope"),
        })?;
        let block = column::parse(row, 0, Uuid::parse_str)?;
        let month = column::parse(row, 3, str::parse)?;
        // Never negative: they are sums of counts.
        let amount = |column| row.get::<_, i64>(column).map(i64::unsigned_abs);
        let spent = Monthly {
            budget: amount(4)?,
            tokens_in: amount(5)?,
            tokens_out: amount(6)?,
        };
        Ok((Counted::Block { block, scope }, month, spent))
    })?
    .collect()
}

/// Removes what is older than the month before that of `now`, so that two months are kept in every
/// timezone.
pub fn purge(transaction: &Transaction<'_>, now: Timestamp) -> rusqlite::Result<()> {
    let first = TimeZone::UTC.to_datetime(now).date().first_of_month();
    let previous = Month::from(first.saturating_sub(1.day()));
    transaction
        .prepare_cached("DELETE FROM monthly_use WHERE month < ?1")?
        .execute([previous.to_string()])
        .map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{
        testing::{NOW, open, write},
        usage::{self, Completion, testing::completion},
    };

    /// A request with 3 input tokens on a block that limits its budget and its output tokens.
    fn request(counted: Counted, month: Month, budget: u64, tokens_out: u64) -> Completion {
        Completion {
            charged: Charged {
                spent: Monthly {
                    budget,
                    tokens_in: 3,
                    tokens_out,
                },
                of: Monthly {
                    budget: Some((counted, month)),
                    tokens_in: None,
                    tokens_out: Some((counted, month)),
                },
                crossed: Vec::new(),
            },
            ..completion()
        }
    }

    #[tokio::test]
    async fn what_is_added_up_is_read_back_and_kept_for_two_months() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = open(&dir);
        let block = Uuid::from_u128(1);
        let of = |scope| Counted::Block { block, scope };
        let (user, group) = (of(Scope::User(1)), of(Scope::Group(1)));
        let month = |text: &str| text.parse::<Month>().expect("a month");
        let months = ["2026-11", "2026-12", "2027-01"].map(month);
        // Each twice, so that the sums pass the largest number.
        let requests: Vec<_> = months
            .into_iter()
            .flat_map(|month| [(user, month, 7, u64::MAX), (group, month, u64::MAX, 5)])
            .flat_map(|(counted, month, budget, tokens_out)| {
                [(); 2].map(|()| request(counted, month, budget, tokens_out))
            })
            .collect();
        write(&db, move |t| {
            usage::insert(t, &requests)?;
            usage::insert(t, &requests)?;
            Ok(purge(t, NOW)?)
        })
        .await
        .expect("stored");
        let mut stored = db.read(all).await.expect("read");
        stored.sort_by_key(|&(of, month, _)| (month, of == group));
        let most = i64::MAX.unsigned_abs();
        let spent = |budget, tokens_out| Monthly {
            budget,
            tokens_in: 0,
            tokens_out,
        };
        let kept = [months[1], months[2]].map(|month| {
            [
                (user, month, spent(28, most)),
                (group, month, spent(most, 20)),
            ]
        });
        assert_eq!(stored, kept.concat());
    }
}
