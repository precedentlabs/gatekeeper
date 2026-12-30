//! `/admin/prices`, the only way to set prices.

use std::sync::Arc;

use axum::{Json, Router, routing::put};
use serde::Deserialize;
use serde_json::Number;

use super::{Commit, JsonBody};
use crate::{
    error::ApiError,
    prices::Prices,
    state::AppState,
    store::{
        models::{self, Model},
        prices::{self, PriceRow},
    },
};

/// All four prices are required: a missing one must not clear the stored price. They are read as
/// any number, so that a refusal can name the row.
#[derive(Deserialize)]
struct PriceInput {
    model_id: i64,
    #[serde(deserialize_with = "Option::deserialize")] // a plain `Option` may be missing
    price_in: Option<Number>,
    #[serde(deserialize_with = "Option::deserialize")]
    price_cache_read: Option<Number>,
    #[serde(deserialize_with = "Option::deserialize")]
    price_cache_write: Option<Number>,
    #[serde(deserialize_with = "Option::deserialize")]
    price_out: Option<Number>,
}

pub(super) fn routes() -> Router<Arc<AppState>> {
    Router::new().route("/prices", put(replace))
}

impl TryFrom<PriceInput> for PriceRow {
    type Error = ApiError;

    fn try_from(input: PriceInput) -> Result<Self, ApiError> {
        let model_id = input.model_id;
        // The store refuses negative ones.
        let whole = |price: Option<Number>| {
            let invalid = ApiError::InvalidPrice { model_id };
            price.map(|price| price.as_i64().ok_or(invalid)).transpose()
        };
        Ok(Self {
            model_id,
            prices: Prices {
                input: whole(input.price_in)?,
                cache_read: whole(input.price_cache_read)?,
                cache_write: whole(input.price_cache_write)?,
                output: whole(input.price_out)?,
            },
        })
    }
}

async fn replace(
    commit: Commit,
    JsonBody(inputs): JsonBody<Vec<PriceInput>>,
) -> Result<Json<Vec<Model>>, ApiError> {
    let rows: Vec<PriceRow> = inputs
        .into_iter()
        .map(PriceRow::try_from)
        .collect::<Result<_, _>>()?;
    let realm = commit.state.realm;
    let models = commit.run(move |t, now, actor| {
        prices::put(t, now, actor, &rows)?;
        models::check_priced(t, realm)?;
        Ok(models::list(t)?)
    });
    models.await.map(Json)
}
