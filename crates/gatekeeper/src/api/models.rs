//! `/admin/models`. Prices are written only through `/admin/prices`.

use std::sync::Arc;

use axum::{
    Json, Router,
    extract::State,
    routing::{get, put},
};
use http::StatusCode;
use jiff::Timestamp;
use rusqlite::Transaction;
use serde::Deserialize;

use super::{Commit, Cut, Ids, JsonBody};
use crate::{
    audit::Actor,
    error::ApiError,
    state::AppState,
    store::models::{self, Model, ModelUpdate},
};

#[derive(Deserialize)]
struct NewModel {
    provider_id: i64,
    #[serde(flatten)]
    model: ModelUpdate,
}

pub(super) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/models", get(list).post(create))
        .route("/models/{id}", put(update).delete(delete))
}

async fn list(State(state): State<Arc<AppState>>) -> Result<Json<Vec<Model>>, ApiError> {
    Ok(Json(state.db.read(models::list).await?))
}

async fn create(
    commit: Commit,
    JsonBody(NewModel { provider_id, model }): JsonBody<NewModel>,
) -> Result<Json<Model>, ApiError> {
    save(commit, move |t, now, actor| {
        models::create(t, now, actor, provider_id, &model)
    })
    .await
}

async fn update(
    commit: Commit,
    Ids(id): Ids<i64>,
    JsonBody(changed): JsonBody<ModelUpdate>,
) -> Result<Json<Model>, ApiError> {
    save(commit, move |t, now, actor| {
        models::update(t, now, actor, id, &changed).map(|()| id)
    })
    .await
}

/// Runs `write`, which returns the id of the model, unless that leaves a published model without the
/// prices it needs.
async fn save(
    commit: Commit,
    write: impl FnOnce(&Transaction<'_>, Timestamp, Actor<'_>) -> Result<i64, ApiError> + Send + 'static,
) -> Result<Json<Model>, ApiError> {
    let realm = commit.state.realm;
    let write = commit.save(
        move |t, now, actor| {
            let id = write(t, now, actor)?;
            models::check_priced(t, realm).map(|()| id)
        },
        models::get,
    );
    write.await
}

async fn delete(commit: Commit, Ids(id): Ids<i64>) -> Result<StatusCode, ApiError> {
    commit.delete(id, Cut::Nothing, models::delete).await
}
