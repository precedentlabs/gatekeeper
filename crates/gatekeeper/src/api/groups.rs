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
    store::groups::{self, Group, GroupUpdate, NewGroup},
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
    JsonBody(new): JsonBody<NewGroup>,
) -> Result<Json<Group>, ApiError> {
    commit
        .save(
            move |t, now, actor| groups::create(t, now, actor, &new),
            groups::get,
        )
        .await
}

async fn update(
    commit: Commit,
    Ids(id): Ids<i64>,
    JsonBody(changed): JsonBody<GroupUpdate>,
) -> Result<Json<Group>, ApiError> {
    commit
        .save(
            move |t, now, actor| groups::update(t, now, actor, id, &changed).map(|()| id),
            groups::get,
        )
        .await
}

async fn delete(commit: Commit, Ids(id): Ids<i64>) -> Result<StatusCode, ApiError> {
    commit.delete(id, Cut::Nothing, groups::delete).await
}
