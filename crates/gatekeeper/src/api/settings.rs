//! `/admin/settings` and, for those of the service, `/service/settings`.

use std::sync::Arc;

use axum::{Json, Router, extract::State, routing::get};
use jiff::Timestamp;

use super::{Commit, JsonBody, QueryString};
use crate::{
    error::ApiError,
    state::AppState,
    store::settings::{self, Preview, Settings, SettingsUpdate},
};

pub(super) fn routes() -> Router<Arc<AppState>> {
    Router::new().route("/settings", get(show).put(update))
}

/// The settings, or how they would look with the periods of `preview`; nothing is saved.
async fn read(state: Arc<AppState>, preview: Preview) -> Result<Json<Settings>, ApiError> {
    let db = Arc::clone(&state.db);
    let settings = db.read(move |conn| {
        let config = &state.shared.config;
        settings::read(conn, state.realm, config, Timestamp::now(), preview)
    });
    settings.await.map(Json)
}

async fn show(
    State(state): State<Arc<AppState>>,
    QueryString(preview): QueryString<Preview>,
) -> Result<Json<Settings>, ApiError> {
    read(state, preview).await
}

async fn update(
    commit: Commit,
    JsonBody(update): JsonBody<SettingsUpdate>,
) -> Result<Json<Settings>, ApiError> {
    let state = Arc::clone(&commit.state);
    let realm = state.realm;
    let saved = commit.run(move |t, now, actor| settings::update(t, now, actor, realm, &update));
    saved.await?;
    read(state, Preview::default()).await
}
