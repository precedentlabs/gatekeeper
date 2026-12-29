//! `/admin/usage`, and the report it shares with `/me/usage`.

use std::sync::Arc;

use axum::{Json, Router, extract::State, routing::get};
use jiff::tz::TimeZone;
use serde::Deserialize;

use super::QueryString;
use crate::{
    error::ApiError,
    state::AppState,
    store::usage_report::{self, Bucket, Group, Range},
};

#[derive(Deserialize)]
struct Grouping {
    group_by: Option<Group>,
}

pub(super) fn routes() -> Router<Arc<AppState>> {
    Router::new().route("/usage", get(usage))
}

/// Cut into hours or days of the server's time zone.
pub(super) async fn report(
    state: &AppState,
    range: Range,
    user_id: Option<i64>,
    group: Option<Group>,
) -> Result<Vec<Bucket>, ApiError> {
    let zone = TimeZone::get(&state.config.timezone).map_err(anyhow::Error::from)?;
    let permit = Arc::clone(&state.reports).acquire_owned().await;
    let permit = permit.map_err(anyhow::Error::from)?;
    let report = state.db.read(move |conn| {
        // Not held by the request: when its client leaves, the read still runs.
        let _permit = permit;
        usage_report::read(conn, &zone, &range, user_id, group)
    });
    report.await
}

async fn usage(
    State(state): State<Arc<AppState>>,
    QueryString(range): QueryString<Range>,
    QueryString(Grouping { group_by }): QueryString<Grouping>,
) -> Result<Json<Vec<Bucket>>, ApiError> {
    report(&state, range, None, group_by).await.map(Json)
}
