//! `/me`: what a user may see and change of their own account, with any key.

use std::{sync::Arc, time::Duration};

use axum::{
    Extension, Json, Router,
    extract::{Request, State},
    middleware::{self, Next},
    response::{IntoResponse as _, Response},
    routing::get,
};
use gk_policy::{LimitUse, PathAccess, Qos};
use http::Method;
use jiff::Timestamp;
use serde::Serialize;
use tokio::time::Instant;

use super::{QueryString, by_id, tokens, usage};
use crate::{
    attempts::Attempts,
    error::ApiError,
    ssh::Identity,
    state::AppState,
    store::{
        keys::{self, UserKey},
        usage_report::{Bucket, Range},
        users,
    },
};

/// Changes and checks of one user within a minute.
const MAX_CHANGES: usize = 20;

#[derive(Serialize)]
struct Me {
    user_id: i64,
    username: String,
    display_name: String,
    is_admin_key: bool,
    key_id: i64,
}

#[derive(Serialize)]
struct MyModel<'a> {
    id: i64,
    public_name: &'a str,
    display_name: &'a str,
    description: &'a str,
    provider: &'a str,
    paths: Vec<PathLimits<'a>>,
}

#[derive(Serialize)]
struct PathLimits<'a> {
    policy: &'a str,
    rpm: Option<LimitUse>,
    concurrency: Option<LimitUse>,
    open_now: bool,
    opens_at: Option<i64>,
    qos: Qos,
}

pub(super) fn routes() -> Router<Arc<AppState>> {
    let changes = Arc::new(Attempts::new(MAX_CHANGES, Duration::from_mins(1)));
    Router::new()
        .route("/me", get(me))
        .route("/me/models", get(models))
        .route("/me/usage", get(my_usage))
        .route("/me/keys", get(my_keys))
        .merge(tokens::own_routes())
        .route_layer(middleware::from_fn_with_state(changes, limit_changes))
}

/// Lets each user make only so many requests that are not `GET`, whatever becomes of them.
async fn limit_changes(
    State(changes): State<Arc<Attempts<i64>>>,
    Extension(identity): Extension<Identity>,
    request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    if request.method() != Method::GET && !changes.allow(&identity.user_id, Instant::now()) {
        return Err(ApiError::TooManyChanges);
    }
    Ok(next.run(request).await)
}

impl<'a> From<PathAccess<'a>> for PathLimits<'a> {
    fn from(path: PathAccess<'a>) -> Self {
        Self {
            policy: path.policy,
            rpm: path.rpm,
            concurrency: path.concurrency,
            open_now: path.open_now,
            opens_at: path.opens.map(|at| at.timestamp().as_millisecond()),
            qos: path.qos,
        }
    }
}

async fn me(
    State(state): State<Arc<AppState>>,
    Extension(identity): Extension<Identity>,
) -> Result<Json<Me>, ApiError> {
    let user_id = identity.user_id;
    let user = state.db.read(move |conn| users::get(conn, user_id)).await?;
    Ok(Json(Me {
        user_id,
        username: user.username,
        display_name: user.display_name,
        is_admin_key: identity.is_admin_key,
        key_id: identity.key_id,
    }))
}

/// Answers from the models and policies that are in force, as the proxy sees them, without models
/// for which a required token is missing.
async fn models(
    State(state): State<Arc<AppState>>,
    Extension(identity): Extension<Identity>,
) -> Response {
    let live = state.live.load_full();
    let published = by_id(&live.catalog);
    let access = live
        .policy
        .describe(&state.counters, identity.user_id, Timestamp::now());
    let models = access.into_iter().filter_map(|access| {
        // A policy grants published models only.
        let model = published.get(&access.model)?;
        live.user_token(identity.user_id, model).ok()?;
        Some(MyModel {
            id: model.id,
            public_name: &model.public_name,
            display_name: &model.display_name,
            description: &model.description,
            provider: &model.provider,
            paths: access.paths.into_iter().map(PathLimits::from).collect(),
        })
    });
    Json(models.collect::<Vec<_>>()).into_response()
}

async fn my_usage(
    State(state): State<Arc<AppState>>,
    Extension(identity): Extension<Identity>,
    QueryString(range): QueryString<Range>,
) -> Result<Json<Vec<Bucket>>, ApiError> {
    let own = Some(identity.user_id);
    usage::report(&state, range, own, None).await.map(Json)
}

async fn my_keys(
    State(state): State<Arc<AppState>>,
    Extension(identity): Extension<Identity>,
) -> Result<Json<Vec<UserKey>>, ApiError> {
    let keys = state
        .db
        .read(move |conn| keys::list(conn, identity.user_id));
    Ok(Json(keys.await?))
}
