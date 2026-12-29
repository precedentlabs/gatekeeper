//! `/admin/groups`.

use std::sync::Arc;

use axum::{
    Json, Router,
    extract::State,
    routing::{get, put},
};
use http::StatusCode;

use super::{Commit, Cut, Ids, JsonBody};
use crate::{
    error::ApiError,
    state::AppState,
    store::groups::{self, Group, GroupUpdate},
};

pub(super) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/groups", get(list).post(create))
        .route("/groups/{id}", put(update).delete(delete))
}

async fn list(State(state): State<Arc<AppState>>) -> Result<Json<Vec<Group>>, ApiError> {
    Ok(Json(state.db.read(groups::list).await?))
}

async fn create(
    commit: Commit,
    JsonBody(new): JsonBody<GroupUpdate>,
) -> Result<Json<Group>, ApiError> {
    let group = commit.run(move |t, now, actor| {
        let id = groups::create(t, now, actor, &new)?;
        groups::get(t, id)
    });
    group.await.map(Json)
}

async fn update(
    commit: Commit,
    Ids(id): Ids<i64>,
    JsonBody(changed): JsonBody<GroupUpdate>,
) -> Result<Json<Group>, ApiError> {
    let group = commit.run(move |t, now, actor| {
        groups::update(t, now, actor, id, &changed)?;
        groups::get(t, id)
    });
    group.await.map(Json)
}

async fn delete(commit: Commit, Ids(id): Ids<i64>) -> Result<StatusCode, ApiError> {
    commit.delete(id, Cut::Nothing, groups::delete).await
}
