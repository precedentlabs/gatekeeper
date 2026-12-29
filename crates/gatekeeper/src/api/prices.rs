//! `/admin/prices`, the only way to set prices.

use std::sync::Arc;

use axum::{Json, Router, extract::State, routing::get};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::Number;

use super::{Commit, JsonBody};
use crate::{
    error::ApiError,
    prices::Prices,
    state::AppState,
    store::prices::{self, PriceRow},
};

#[derive(Serialize)]
struct PriceListing {
    #[serde(flatten)]
    listing: prices::PriceListing,
    unpriced: bool,
}

/// All four prices are required: a missing one must not clear the stored price. They are read as
/// any number, so that a refusal can name the row.
#[derive(Deserialize)]
struct PriceInput {
    model_id: i64,
    endpoint_id: i64,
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
    Router::new().route("/prices", get(list).put(put))
}

impl PriceListing {
    fn read(conn: &Connection) -> Result<Vec<Self>, ApiError> {
        let listings = prices::list(conn)?.into_iter().map(|listing| Self {
            unpriced: listing.prices.unpriced(),
            listing,
        });
        Ok(listings.collect())
    }
}

impl TryFrom<PriceInput> for PriceRow {
    type Error = ApiError;

    fn try_from(input: PriceInput) -> Result<Self, ApiError> {
        let (model_id, endpoint_id) = (input.model_id, input.endpoint_id);
        // The store refuses negative ones.
        let whole = |price: Option<Number>| {
            let invalid = ApiError::InvalidPrice {
                model_id,
                endpoint_id,
            };
            price.map(|price| price.as_i64().ok_or(invalid)).transpose()
        };
        Ok(Self {
            model_id,
            endpoint_id,
            prices: Prices {
                input: whole(input.price_in)?,
                cache_read: whole(input.price_cache_read)?,
                cache_write: whole(input.price_cache_write)?,
                output: whole(input.price_out)?,
            },
        })
    }
}

async fn list(State(state): State<Arc<AppState>>) -> Result<Json<Vec<PriceListing>>, ApiError> {
    state.db.read(PriceListing::read).await.map(Json)
}

async fn put(
    commit: Commit,
    JsonBody(inputs): JsonBody<Vec<PriceInput>>,
) -> Result<Json<Vec<PriceListing>>, ApiError> {
    let rows: Vec<PriceRow> = inputs
        .into_iter()
        .map(PriceRow::try_from)
        .collect::<Result<_, _>>()?;
    let listings = commit.run(move |t, now, actor| {
        prices::put(t, now, actor, &rows)?;
        PriceListing::read(t)
    });
    listings.await.map(Json)
}
