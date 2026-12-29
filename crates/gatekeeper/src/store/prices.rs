//! Prices of models at their endpoints. The only place that writes them.

use foldhash::{HashSet, HashSetExt as _};
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension as _, Row, Transaction, params};
use serde_json::{Value, json};

use super::Change;
use crate::{audit::Actor, error::ApiError, prices::Prices};

/// New prices for a model at one of its endpoints.
pub struct PriceRow {
    pub model_id: i64,
    pub endpoint_id: i64,
    pub prices: Prices,
}

pub struct PriceListing {
    pub model_id: i64,
    pub endpoint_id: i64,
    pub public_name: String,
    pub published: bool,
    pub provider_id: i64,
    /// Name of the provider.
    pub provider: String,
    pub endpoint_name: String,
    pub upstream_name: String,
    pub prices: Prices,
}

/// What [`from_row`] reads, in order.
pub(super) const COLUMNS: &str = "price_in, price_cache_read, price_cache_write, price_out";

/// The [`COLUMNS`] from column `first` on.
pub(super) fn from_row(row: &Row<'_>, first: usize) -> rusqlite::Result<Prices> {
    Ok(Prices {
        input: row.get(first)?,
        cache_read: row.get(first + 1)?,
        cache_write: row.get(first + 2)?,
        output: row.get(first + 3)?,
    })
}

/// Every model at each of its endpoints, also of models that are not published.
pub fn list(conn: &Connection) -> rusqlite::Result<Vec<PriceListing>> {
    conn.prepare_cached(&format!(
        "SELECT model_id, endpoint_id, public_name, published, provider.id, provider.name, \
                endpoint.name, upstream_name, {COLUMNS} \
         FROM model_endpoint \
         JOIN model ON model.id = model_id \
         JOIN endpoint ON endpoint.id = endpoint_id \
         JOIN provider ON provider.id = model.provider_id \
         ORDER BY model_id, endpoint_id"
    ))?
    .query_map([], |row| {
        Ok(PriceListing {
            model_id: row.get(0)?,
            endpoint_id: row.get(1)?,
            public_name: row.get(2)?,
            published: row.get(3)?,
            provider_id: row.get(4)?,
            provider: row.get(5)?,
            endpoint_name: row.get(6)?,
            upstream_name: row.get(7)?,
            prices: from_row(row, 8)?,
        })
    })?
    .collect()
}

/// Stores all `rows` or, after an error, none. The error names the first row that is negative,
/// repeated or not a model at one of its endpoints.
pub fn put(
    transaction: &Transaction<'_>,
    now: Timestamp,
    actor: Actor<'_>,
    rows: &[PriceRow],
) -> Result<(), ApiError> {
    let mut seen = HashSet::with_capacity(rows.len());
    for row in rows {
        let (model_id, endpoint_id, prices) = (row.model_id, row.endpoint_id, &row.prices);
        let invalid = || ApiError::InvalidPrice {
            model_id,
            endpoint_id,
        };
        let is_negative = [
            prices.input,
            prices.cache_read,
            prices.cache_write,
            prices.output,
        ]
        .into_iter()
        .flatten()
        .any(i64::is_negative);
        if is_negative || !seen.insert((model_id, endpoint_id)) {
            return Err(invalid());
        }
        let (target, old) = stored(transaction, model_id, endpoint_id)?.ok_or_else(invalid)?;
        transaction
            .prepare_cached(
                "UPDATE model_endpoint SET price_in = ?3, price_cache_read = ?4, \
                 price_cache_write = ?5, price_out = ?6 WHERE model_id = ?1 AND endpoint_id = ?2",
            )?
            .execute(params![
                model_id,
                endpoint_id,
                prices.input,
                prices.cache_read,
                prices.cache_write,
                prices.output
            ])?;
        Change::edited("price", &target, audited(&old), audited(prices)).append(
            transaction,
            now,
            actor,
        )?;
    }
    Ok(())
}

/// The name for the audit log and the present prices.
fn stored(
    conn: &Connection,
    model_id: i64,
    endpoint_id: i64,
) -> rusqlite::Result<Option<(String, Prices)>> {
    conn.prepare_cached(&format!(
        "SELECT public_name || ' at ' || endpoint.name, {COLUMNS} FROM model_endpoint \
         JOIN model ON model.id = model_id JOIN endpoint ON endpoint.id = endpoint_id \
         WHERE model_id = ?1 AND endpoint_id = ?2"
    ))?
    .query_row([model_id, endpoint_id], |row| {
        Ok((row.get(0)?, from_row(row, 1)?))
    })
    .optional()
}

/// The prices under their names in the API.
fn audited(prices: &Prices) -> Value {
    json!({
        "price_in": prices.input,
        "price_cache_read": prices.cache_read,
        "price_cache_write": prices.cache_write,
        "price_out": prices.output,
    })
}

#[cfg(test)]
mod tests {
    use super::{
        super::testing::{ADMIN, NOW, add_endpoint, add_model, add_provider, audit, open, write},
        *,
    };
    use crate::db::Db;

    async fn put_all(db: &Db, rows: &[(i64, i64, Option<i64>)]) -> Result<(), ApiError> {
        let rows: Vec<PriceRow> = rows
            .iter()
            .map(|&(model_id, endpoint_id, output)| PriceRow {
                model_id,
                endpoint_id,
                prices: Prices {
                    input: Some(7),
                    cache_read: Some(3),
                    cache_write: Some(5),
                    output,
                },
            })
            .collect();
        write(db, move |t| put(t, NOW, ADMIN, &rows)).await
    }

    #[tokio::test]
    async fn one_bad_row_leaves_every_price_unchanged() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = open(&dir);
        let local = add_provider(&db, "local").await;
        let gpu = add_endpoint(&db, local, "gpu").await;
        let [a, b] = [
            add_model(&db, local, "a", &[gpu]).await,
            add_model(&db, local, "b", &[gpu]).await,
        ];
        let entries = audit(&db).await.len();
        put_all(&db, &[(a, gpu, Some(0)), (b, gpu, None)])
            .await
            .expect("valid prices");
        put_all(&db, &[(a, gpu, Some(0)), (b, gpu, Some(9))])
            .await
            .expect("valid prices");
        for (case, bad) in [
            ("negative", (b, gpu, Some(-1))),
            ("repeated", (a, gpu, Some(1))),
            ("unknown pair", (b, 99, Some(1))),
        ] {
            let error = put_all(&db, &[(a, gpu, Some(1)), bad]).await;
            let error = error.expect_err(case);
            assert!(
                matches!(error, ApiError::InvalidPrice { model_id, endpoint_id }
                    if (model_id, endpoint_id) == (bad.0, bad.1)),
                "{case}: {error}"
            );
        }
        let prices = db.read(list).await.expect("a valid query");
        let prices: Vec<_> = prices
            .iter()
            .map(|row| {
                let Prices {
                    input,
                    cache_read,
                    cache_write,
                    output,
                } = row.prices;
                let columns = [input, cache_read, cache_write, output];
                (&*row.public_name, &*row.endpoint_name, columns)
            })
            .collect();
        let expected = |output| [Some(7), Some(3), Some(5), Some(output)];
        assert_eq!(
            prices,
            [("a", "gpu", expected(0)), ("b", "gpu", expected(9))]
        );
        assert_eq!(
            audit(&db).await[entries..],
            [
                r#"info admin.changed root a at gpu {"new":{"price_cache_read":3,"price_cache_write":5,"price_in":7,"price_out":0},"object":"price","old":{"price_cache_read":null,"price_cache_write":null,"price_in":null,"price_out":null}}"#,
                r#"info admin.changed root b at gpu {"new":{"price_cache_read":3,"price_cache_write":5,"price_in":7},"object":"price","old":{"price_cache_read":null,"price_cache_write":null,"price_in":null}}"#,
                r#"info admin.changed root b at gpu {"new":{"price_out":9},"object":"price","old":{"price_out":null}}"#,
            ]
        );
    }
}
