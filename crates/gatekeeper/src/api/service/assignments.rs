//! `/service/tenants/{slug}/assignments`: which global providers a tenant may use, and how much.

use std::sync::Arc;

use axum::{
    Json, Router,
    extract::State,
    response::{IntoResponse as _, Response},
    routing::{get, put},
};
use gk_proto::limits::MonthlyLimit;
use http::StatusCode;
use jiff::Timestamp;
use serde::Serialize;

use super::{Commit, Cut, Ids, JsonBody, served};
use crate::{
    api::assigned::monthly_limits,
    error::ApiError,
    state::AppState,
    store::{
        assignments::{self, AssignmentUpdate},
        tenants,
    },
    tenants::Served,
};

#[derive(Serialize)]
struct Assignment<'a> {
    tenant: &'a str,
    #[serde(flatten)]
    stored: &'a assignments::Assignment,
    /// Empty while the tenant is unavailable.
    monthly: Vec<MonthlyLimit>,
}

pub(super) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/tenants/{slug}/assignments", get(list))
        .route(
            "/tenants/{slug}/assignments/{provider_id}",
            put(assign).delete(withdraw),
        )
}

impl<'a> Assignment<'a> {
    fn new(tenant: &'a str, stored: &'a assignments::Assignment, served: Option<&Served>) -> Self {
        let used = served.map(|served| {
            let counters = &served.state.counters;
            stored.limits.describe(counters, Timestamp::now()).monthly
        });
        Self {
            tenant,
            stored,
            monthly: monthly_limits(stored, &used.unwrap_or_default()),
        }
    }
}

/// The id of the tenant and, if its database is open, the tenant.
async fn find(state: &AppState, slug: &str) -> Result<(i64, Option<Arc<Served>>), ApiError> {
    let asked = slug.to_owned();
    let find = state.db.read(move |conn| tenants::by_slug(conn, &asked));
    let id = find.await?;
    Ok((id, served(state)?.stored(slug, id)))
}

/// Those that are in force.
async fn list(
    State(state): State<Arc<AppState>>,
    Ids(slug): Ids<String>,
) -> Result<Response, ApiError> {
    let (id, served) = find(&state, &slug).await?;
    let globals = state.shared.globals.load();
    let assignments = globals.assigned_to(id).iter();
    let shown: Vec<_> = assignments
        .map(|assignment| Assignment::new(&slug, assignment, served.as_deref()))
        .collect();
    Ok(Json(shown).into_response())
}

async fn assign(
    commit: Commit,
    Ids((slug, provider_id)): Ids<(String, i64)>,
    JsonBody(terms): JsonBody<AssignmentUpdate>,
) -> Result<Response, ApiError> {
    let state = Arc::clone(&commit.state);
    let tenant = slug.clone();
    commit
        .run(move |t, now, actor| assignments::put(t, now, actor, (&tenant, provider_id), &terms))
        .await?;
    let (id, served) = find(&state, &slug).await?;
    let globals = state.shared.globals.load();
    // Gone if it was withdrawn meanwhile.
    let stored = globals.assignment(id, provider_id);
    let stored = stored.ok_or(ApiError::NotFound)?;
    Ok(Json(Assignment::new(&slug, stored, served.as_deref())).into_response())
}

async fn withdraw(commit: Commit, Ids(ids): Ids<(String, i64)>) -> Result<StatusCode, ApiError> {
    commit
        .delete(ids, Cut::Nothing, |t, now, actor, (slug, provider_id)| {
            assignments::delete(t, now, actor, (&slug, provider_id))
        })
        .await
}
