//! `/admin/policies`: whole graphs in the serde shape of [`gk_policy::Policy`].

use std::sync::Arc;

use axum::{
    Json, Router,
    extract::State,
    routing::{get, put},
};
use gk_policy::{Block, Edge, Policy};
use http::StatusCode;
use serde::Deserialize;
use uuid::Uuid;

use super::{Commit, Cut, Ids, JsonBody};
use crate::{error::ApiError, state::AppState, store::policies};

/// A policy without the id and version, which the server gives it.
#[derive(Deserialize)]
struct NewPolicy {
    name: String,
    timezone: String,
    enabled: bool,
    sort: i64,
    blocks: Vec<Block>,
    edges: Vec<Edge>,
}

pub(super) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/policies", get(list).post(create))
        .route("/policies/{id}", put(update).delete(delete))
}

impl From<NewPolicy> for Policy {
    fn from(new: NewPolicy) -> Self {
        Self {
            id: Uuid::nil(),
            name: new.name,
            timezone: new.timezone,
            enabled: new.enabled,
            sort: new.sort,
            version: 0,
            blocks: new.blocks,
            edges: new.edges,
        }
    }
}

async fn list(State(state): State<Arc<AppState>>) -> Result<Json<Vec<Policy>>, ApiError> {
    Ok(Json(state.db.read(policies::list).await?))
}

async fn create(
    commit: Commit,
    JsonBody(new): JsonBody<NewPolicy>,
) -> Result<Json<Policy>, ApiError> {
    let policy = commit.run(move |t, now, actor| {
        let id = policies::create(t, now, actor, new.into())?;
        policies::get(t, id)
    });
    policy.await.map(Json)
}

/// The path names the policy; an id in the body is ignored.
async fn update(
    commit: Commit,
    Ids(id): Ids<Uuid>,
    JsonBody(mut edited): JsonBody<Policy>,
) -> Result<Json<Policy>, ApiError> {
    edited.id = id;
    let policy = commit.run(move |t, now, actor| {
        policies::update(t, now, actor, edited)?;
        policies::get(t, id)
    });
    policy.await.map(Json)
}

async fn delete(commit: Commit, Ids(id): Ids<Uuid>) -> Result<StatusCode, ApiError> {
    commit.delete(id, Cut::Nothing, policies::delete).await
}
