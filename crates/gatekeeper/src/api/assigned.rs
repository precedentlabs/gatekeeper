//! `/admin/assigned-providers`: the global providers as the admin of a tenant sees them. Nothing of
//! their endpoints but whether one works, and nothing of what the service keeps to itself.

use std::sync::Arc;

use axum::{Json, Router, extract::State, routing::get};
use gk_policy::{Counted, LimitUse, MonthlyUse};
use gk_proto::limits::MonthlyLimit;
use jiff::Timestamp;
use serde::Serialize;

use super::{me::monthly_limit, providers::health};
use crate::{
    catalog::ApiSet,
    error::ApiError,
    realm::Realm,
    snapshot::Globals,
    state::AppState,
    store::{assignments::Assignment, mirror},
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
    let shown = mirrors.into_iter().map(|mirror| {
        let assignment = globals.assignment(tenant, mirror.service_id);
        Provider::new(mirror, assignment, &globals, &state, now)
    });
    Ok(Json(shown.collect()))
}

impl Provider {
    fn new(
        mirror: mirror::Provider,
        assignment: Option<&Assignment>,
        globals: &Globals,
        state: &AppState,
        now: Timestamp,
    ) -> Self {
        let is_assigned =
            |id| assignment.is_some_and(|assigned| assigned.terms.models.contains(id));
        let mut is_healthy = false;
        let mut models = Vec::with_capacity(mirror.models.len());
        for stored in mirror.models {
            let id = stored.service_id;
            let global = globals.models.get(&id).filter(|_| is_assigned(id));
            is_healthy |= global.is_some_and(|global| state.shared.balancer.is_healthy(global));
            models.push(Model {
                stored,
                apis: global.map(|global| global.apis()).unwrap_or_default(),
                assigned: global.is_some(),
            });
        }
        let (rpm, concurrency, monthly) = assignment
            .map(|assignment| {
                let mut used = assignment.limits.describe(&state.counters, now);
                for limit in &mut used.monthly {
                    // The service's id would tell how many providers it has.
                    limit.of = Counted::Assigned {
                        provider: mirror.id,
                    };
                }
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

/// The monthly limits of an assignment, of which the tenant has used `used`.
pub(super) fn monthly_limits(assignment: &Assignment, used: &[MonthlyUse]) -> Vec<MonthlyLimit> {
    let warn_percent = assignment.terms.warn_percent;
    used.iter()
        .map(|limit| monthly_limit(limit, assignment.provider.clone(), warn_percent))
        .collect()
}
