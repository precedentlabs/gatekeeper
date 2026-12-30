//! `/admin/assigned-providers`: the global providers as the admin of a tenant sees them. Nothing of
//! their endpoints but whether one works, and nothing of what the service keeps to itself.

use std::sync::Arc;

use axum::{Json, Router, extract::State, routing::get};
use gk_policy::LimitUse;
use gk_proto::limits::MonthlyLimit;
use jiff::Timestamp;
use serde::Serialize;

use super::{
    limits::{monthly_limits, used},
    providers::health,
};
use crate::{
    catalog::ApiSet, error::ApiError, realm::Realm, snapshot::Globals, state::AppState,
    store::mirror,
};

/// The ids are those of the tenant, as its policies use them.
#[derive(Serialize)]
struct Provider {
    id: i64,
    name: String,
    /// `false`: it was withdrawn. The names and prices are the last ones that the tenant had.
    assigned: bool,
    health: &'static str,
    /// What the whole tenant may use, and has used; `None` is unlimited.
    rpm: Option<LimitUse>,
    concurrency: Option<LimitUse>,
    monthly: Vec<MonthlyLimit>,
    models: Vec<Model>,
}

#[derive(Serialize)]
struct Model {
    #[serde(flatten)]
    stored: mirror::Model,
    /// Those that can be asked now; none of a model that is not assigned.
    apis: ApiSet,
    assigned: bool,
}

pub(super) fn routes() -> Router<Arc<AppState>> {
    Router::new().route("/assigned-providers", get(list))
}

async fn list(State(state): State<Arc<AppState>>) -> Result<Json<Vec<Provider>>, ApiError> {
    let Realm::Tenant(tenant) = state.realm else {
        return Err(ApiError::NotFound);
    };
    let mirrors = state.db.read(mirror::list).await?;
    let globals = state.shared.globals.load();
    let now = Timestamp::now();
    let shown = mirrors.into_iter();
    let shown = shown.map(|mirror| Provider::new(mirror, tenant, &globals, &state, now));
    Ok(Json(shown.collect()))
}

impl Provider {
    fn new(
        mirror: mirror::Provider,
        tenant: i64,
        globals: &Globals,
        state: &AppState,
        now: Timestamp,
    ) -> Self {
        let assignment = globals.assignment(tenant, mirror.service_id);
        let mut is_healthy = false;
        let mut models = Vec::with_capacity(mirror.models.len());
        for stored in mirror.models {
            let global = globals.models.get(&stored.service_id);
            let global = global.filter(|model| assignment.is_some_and(|a| a.covers(model)));
            let balancer = &state.shared.balancer;
            is_healthy =
                is_healthy || global.is_some_and(|global| balancer.is_healthy(global, tenant));
            models.push(Model {
                stored,
                apis: global.map(|global| global.apis()).unwrap_or_default(),
                assigned: global.is_some(),
            });
        }
        let (rpm, concurrency, monthly) = assignment
            .map(|assignment| {
                let used = used(assignment, mirror.id, state, now);
                let monthly = monthly_limits(assignment, &used.monthly);
                (used.rpm, used.concurrency, monthly)
            })
            .unwrap_or_default();
        Self {
            id: mirror.id,
            name: mirror.name,
            assigned: assignment.is_some(),
            health: health(is_healthy),
            rpm,
            concurrency,
            monthly,
            models,
        }
    }
}
