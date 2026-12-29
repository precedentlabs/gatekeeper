//! Prices of models. The only place that writes them.

use foldhash::{HashSet, HashSetExt as _};
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension as _, Row, Transaction, params};
use serde_json::json;

use super::Change;
use crate::{audit::Actor, error::ApiError, prices::Prices};

/// New prices for a model.
pub struct PriceRow {
    pub model_id: i64,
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

/// Stores all `rows` or, after an error, none. The error names the first row that is negative,
/// repeated or not an own model.
pub fn put(
    transaction: &Transaction<'_>,
    now: Timestamp,
    actor: Actor<'_>,
    rows: &[PriceRow],
) -> Result<(), ApiError> {
    let mut seen = HashSet::with_capacity(rows.len());
    for &PriceRow { model_id, prices } in rows {
        let invalid = || ApiError::InvalidPrice { model_id };
        let is_negative = [
            prices.input,
            prices.cache_read,
            prices.cache_write,
            prices.output,
        ]
        .into_iter()
        .flatten()
        .any(i64::is_negative);
        if is_negative || !seen.insert(model_id) {
            return Err(invalid());
        }
        let (target, old) = stored(transaction, model_id)?.ok_or_else(invalid)?;
        transaction
            .prepare_cached(
                "UPDATE model SET price_in = ?2, price_cache_read = ?3, \
                 price_cache_write = ?4, price_out = ?5 WHERE id = ?1",
            )?
            .execute(params![
                model_id,
                prices.input,
                prices.cache_read,
                prices.cache_write,
                prices.output
            ])?;
        Change::edited("price", &target, json!(old), json!(prices)).append(
            transaction,
            now,
            actor,
        )?;
    }
    Ok(())
}

/// The name for the audit log and the present prices. A mirror takes its prices from the global
/// model only.
fn stored(conn: &Connection, model_id: i64) -> rusqlite::Result<Option<(String, Prices)>> {
    conn.prepare_cached(&format!(
        "SELECT public_name, {COLUMNS} FROM model WHERE id = ?1 AND service_id IS NULL"
    ))?
    .query_row([model_id], |row| Ok((row.get(0)?, from_row(row, 1)?)))
    .optional()
}

#[cfg(test)]
mod tests {
    use super::{
        super::{
            models,
            testing::{ADMIN, NOW, add_model, add_provider, audit, open, write},
        },
        *,
    };
    use crate::db::Db;

    async fn put_all(db: &Db, rows: &[(i64, Option<i64>)]) -> Result<(), ApiError> {
        let rows: Vec<PriceRow> = rows
            .iter()
            .map(|&(model_id, output)| PriceRow {
                model_id,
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
        let [a, b, mirror] = [
            add_model(&db, local, "a", &[]).await,
            add_model(&db, local, "b", &[]).await,
            add_model(&db, local, "mirror", &[]).await,
        ];
        write(&db, move |t| {
            t.execute("UPDATE model SET service_id = 1 WHERE id = ?1", [mirror])?;
            Ok(())
        })
        .await
        .expect("a valid statement");
        let entries = audit(&db).await.len();
        put_all(&db, &[(a, Some(0)), (b, None)])
            .await
            .expect("valid prices");
        put_all(&db, &[(a, Some(0)), (b, Some(9))])
            .await
            .expect("valid prices");
        for (case, bad) in [
            ("negative", (b, Some(-1))),
            ("repeated", (a, Some(1))),
            ("unknown model", (99, Some(1))),
            ("mirror", (mirror, Some(1))),
        ] {
            let error = put_all(&db, &[(a, Some(1)), bad]).await;
            let error = error.expect_err(case);
            assert!(
                matches!(error, ApiError::InvalidPrice { model_id } if model_id == bad.0),
                "{case}: {error}"
            );
        }
        let stored = db.read(models::list).await.expect("a valid query");
        let stored: Vec<_> = stored
            .iter()
            .filter(|model| model.id != mirror)
            .map(|model| {
                let Prices {
                    input,
                    cache_read,
                    cache_write,
                    output,
                } = model.prices;
                let columns = [input, cache_read, cache_write, output];
                (&*model.public_name, columns, model.unpriced)
            })
            .collect();
        let expected = |output| [Some(7), Some(3), Some(5), Some(output)];
        assert_eq!(
            stored,
            [("a", expected(0), false), ("b", expected(9), false),]
        );
        assert_eq!(
            audit(&db).await[entries..],
            [
                r#"info admin.changed root a {"new":{"price_cache_read":3,"price_cache_write":5,"price_in":7,"price_out":0},"object":"price","old":{"price_cache_read":null,"price_cache_write":null,"price_in":null,"price_out":null}}"#,
                r#"info admin.changed root b {"new":{"price_cache_read":3,"price_cache_write":5,"price_in":7},"object":"price","old":{"price_cache_read":null,"price_cache_write":null,"price_in":null}}"#,
                r#"info admin.changed root b {"new":{"price_out":9},"object":"price","old":{"price_out":null}}"#,
            ]
        );
    }
}
