//! `/admin/settings`.

use std::sync::Arc;

use axum::{Json, Router, extract::State, routing::get};
use jiff::Timestamp;
use serde::Deserialize;

use super::{Commit, JsonBody, QueryString};
use crate::{
    error::ApiError,
    state::AppState,
    store::settings::{self, Periods, Settings, SettingsUpdate},
};

/// Other periods than the stored ones, to see what they would remove.
#[derive(Deserialize)]
struct Preview {
    audit_retention_days: Option<i64>,
    usage_retention_days: Option<i64>,
}

pub(super) fn routes() -> Router<Arc<AppState>> {
    Router::new().route("/settings", get(show).put(update))
}

/// The settings, or how they would look with the periods of `preview`; nothing is saved.
async fn read(state: Arc<AppState>, preview: Option<Periods>) -> Result<Json<Settings>, ApiError> {
    let db = Arc::clone(&state.db);
    let settings =
        db.read(move |conn| settings::read(conn, &state.shared.config, Timestamp::now(), preview));
    settings.await.map(Json)
}

async fn show(
    State(state): State<Arc<AppState>>,
    QueryString(preview): QueryString<Preview>,
) -> Result<Json<Settings>, ApiError> {
    let preview = match (preview.audit_retention_days, preview.usage_retention_days) {
        (None, None) => None,
        (Some(audit_retention_days), Some(usage_retention_days)) => Some(Periods {
            audit_retention_days,
            usage_retention_days,
        }),
        _ => return Err(ApiError::InvalidRequest("A preview needs both periods.")),
    };
    read(state, preview).await
}

async fn update(
    commit: Commit,
    JsonBody(update): JsonBody<SettingsUpdate>,
) -> Result<Json<Settings>, ApiError> {
    let state = Arc::clone(&commit.state);
    let saved = commit.run(move |t, now, actor| settings::update(t, now, actor, &update));
    saved.await?;
    read(state, None).await
}
