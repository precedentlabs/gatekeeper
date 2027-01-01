//! `/admin/usage`, the report it shares with `/me/usage`, and how many reports run at once.

use std::sync::Arc;

use axum::{Json, Router, extract::State, routing::get};
use rusqlite::Connection;
use serde::Deserialize;

use super::QueryString;
use crate::{
    error::ApiError,
    state::{AppState, both_permits},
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
    let zone = state.shared.zone.clone();
    read(state, move |conn| {
        usage_report::read(conn, &zone, &range, user_id, group)
    })
    .await
}

/// A place for work that may take long, to hold while it runs. There are only a few.
pub(super) async fn place(state: &AppState) -> Result<impl Send + use<>, ApiError> {
    let permits = both_permits(&state.reports, &state.shared.reports, 1).await;
    Ok(permits.map_err(anyhow::Error::from)?)
}

/// A read that may take long. Only a few run at once.
pub(super) async fn read<T: Send + 'static>(
    state: &AppState,
    report: impl FnOnce(&Connection) -> Result<T, ApiError> + Send + 'static,
) -> Result<T, ApiError> {
    let place = place(state).await?;
    let report = state.db.read(move |conn| {
        // Not held by the request: when its client leaves, the read still runs.
        let _place = place;
        report(conn)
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
