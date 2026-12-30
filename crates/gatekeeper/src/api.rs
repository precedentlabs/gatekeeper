//! The management API under `/gatekeeper/api`; `ui/shared/src/api.ts` with its golden fixtures is
//! the wire contract.
//!
//! Every audited change goes through [`Commit`]. Every body, query string and path is read by an
//! extractor of [`extract`], so that what these refuse has the shape of all other errors.

mod access_review;
mod assigned;
mod audit;
mod commit;
mod extract;
mod groups;
mod limits;
mod me;
mod models;
mod policies;
mod prices;
mod providers;
mod seats;
mod service;
mod settings;
mod tokens;
mod usage;
mod users;

use std::sync::Arc;

use axum::{
    Router,
    extract::{Request, State},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::any,
};
use foldhash::HashMap;
use gk_policy::PathAccess;
use http::{
    HeaderValue, Method,
    header::{CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_TYPE, X_CONTENT_TYPE_OPTIONS},
};
use jiff::Timestamp;
use serde_json::Map;
use tower_http::set_header::SetResponseHeaderLayer;

use self::{
    commit::{Commit, Cut, Own, Right},
    extract::{Caller, Ids, JsonBody, QueryString},
};
use crate::{
    audit::{Audit, Event, Kind, Severity},
    catalog::{self, Catalog},
    discovery::user_lists,
    error::ApiError,
    realm::Realm,
    ssh::Identity,
    state::{AppState, Snapshot},
};

/// A tenant has its admin routes under `/admin`, the service its own under `/service`.
pub fn routes(state: &Arc<AppState>) -> Router<Arc<AppState>> {
    let routes = match state.realm {
        Realm::Service => Router::new()
            .nest("/gatekeeper/api", me::account_routes())
            .nest("/gatekeeper/api/service", service::routes()),
        Realm::Tenant(_) => Router::new()
            .nest("/gatekeeper/api", me::routes())
            .nest("/gatekeeper/api/admin", admin_routes(state))
            .nest("/gatekeeper/api/service", service::refused_routes()),
    };
    routes
        .layer(SetResponseHeaderLayer::overriding(
            X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        ))
        // Who has access and from where is not for the browser's disk.
        .layer(SetResponseHeaderLayer::overriding(
            CACHE_CONTROL,
            HeaderValue::from_static("no-store"),
        ))
}

/// Each of them needs an admin key.
fn admin_routes(state: &Arc<AppState>) -> Router<Arc<AppState>> {
    Router::new()
        .merge(access_review::routes())
        .merge(assigned::routes())
        .merge(audit::routes())
        .merge(groups::routes())
        .merge(models::routes())
        .merge(policies::routes())
        .merge(prices::routes())
        .merge(providers::routes())
        .merge(seats::routes())
        .merge(settings::routes())
        .merge(tokens::routes())
        .merge(usage::routes())
        .merge(users::routes())
        // So that the check also covers paths that do not exist, except `/admin/` itself. A fallback
        // would lose them to the web UI, which answers every path below `/gatekeeper/`.
        .route("/{*path}", any(async || ApiError::NotFound))
        .layer(middleware::from_fn_with_state(
            Arc::clone(state),
            require_admin_key,
        ))
}

async fn require_admin_key(
    State(state): State<Arc<AppState>>,
    caller: Caller,
    request: Request,
    next: Next,
) -> Response {
    if caller.identity.is_admin_key {
        return next.run(request).await;
    }
    caller.note_denied(&state.audit);
    ApiError::AdminKeyRequired.into_response()
}

/// Records that a key asked for something that only an admin or service admin may.
pub(crate) fn note_denied(audit: &Audit, identity: &Identity, method: &Method, path: &str) {
    audit.note(&Event {
        kind: Kind::AdminDenied,
        severity: Severity::Warning,
        actor: identity.into(),
        target: None,
        detail: Map::from_iter([
            ("method".to_owned(), method.as_str().into()),
            ("path".to_owned(), path.into()),
        ]),
    });
}

/// An answer that a browser saves as a file.
fn attachment(
    content_type: &'static str,
    disposition: &'static str,
    body: impl IntoResponse,
) -> Response {
    let headers = [
        (CONTENT_TYPE, content_type),
        (CONTENT_DISPOSITION, disposition),
    ];
    (headers, body).into_response()
}

/// The models that the user has a path to and is shown, each with what its paths allow now.
pub(crate) async fn shown_models<'a>(
    state: &Arc<AppState>,
    live: &'a Snapshot,
    user: i64,
) -> Vec<(&'a catalog::Model, Vec<PathAccess<'a>>)> {
    // It may take seconds, so it comes before the look at the clock and the counters.
    let shown = user_lists::shown(state, live, user).await;
    let published = by_id(&live.catalog);
    let access = live
        .policy
        .describe(&state.counters, user, Timestamp::now());
    let models = access.into_iter().filter_map(|access| {
        // A policy grants published models only.
        let model = *published.get(&access.model)?;
        shown.shows(model).then_some((model, access.paths))
    });
    models.collect()
}

/// The published models by their id.
fn by_id(catalog: &Catalog) -> HashMap<i64, &catalog::Model> {
    let models = catalog.models();
    models.map(|model| (model.id, &**model)).collect()
}
