//! `/service`: what a service admin manages, and their way into the admin routes of every tenant.

mod assignments;
mod invoices;
mod tenants;

use std::sync::{Arc, Weak};

use axum::{
    Extension, Router,
    extract::{Request, State},
    response::Response,
    routing::any,
};
use http::Uri;
use serde_json::Map;
use tower::ServiceExt as _;
use tracing::Instrument as _;

use super::{
    Caller, Commit, Cut, Ids, JsonBody, QueryString, audit, models, prices, providers, settings,
    users,
};
use crate::{
    audit::{Event, Kind, Severity},
    error::ApiError,
    realm::Realm,
    ssh::Identity,
    state::AppState,
    tenants::Tenants,
};

/// Without a check of the key: the login lets only admin keys into the service.
pub(super) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .merge(assignments::routes())
        .merge(audit::routes())
        .merge(invoices::routes())
        .merge(models::routes())
        .merge(prices::routes())
        .merge(providers::routes())
        .merge(settings::routes())
        .merge(tenants::routes())
        .merge(users::routes())
        .route("/tenants/{slug}/admin/{*path}", any(in_tenant))
}

/// What a tenant has in the place of [`routes`].
pub(super) fn refused_routes() -> Router<Arc<AppState>> {
    Router::new().route("/{*path}", any(refuse))
}

async fn refuse(State(state): State<Arc<AppState>>, caller: Caller) -> ApiError {
    caller.note_denied(&state.audit);
    ApiError::ServiceAdminRequired
}

/// Those that the service serves.
fn served(state: &AppState) -> Result<Arc<Tenants>, ApiError> {
    let tenants = state.tenants.get().and_then(Weak::upgrade);
    tenants.ok_or(ApiError::NotFound)
}

/// Lets the tenant's own router answer, as if its admin had asked, but with the service admin's
/// [`Identity`].
async fn in_tenant(
    State(state): State<Arc<AppState>>,
    Extension(identity): Extension<Identity>,
    Ids((slug, _)): Ids<(String, String)>,
    request: Request,
) -> Result<Response, ApiError> {
    let tenant = served(&state)?.get(&slug).ok_or(ApiError::NotFound)?;
    if let Realm::Tenant(id) = tenant.state.realm
        && state.conns.first_visit(identity.conn_id, id)
    {
        tenant.state.note(&Event {
            kind: Kind::AdminOpened,
            severity: Severity::Info,
            actor: (&identity).into(),
            target: None,
            detail: Map::new(),
        });
    }

    let (asked, body) = request.into_parts();
    // Of `/tenants/{slug}/admin/{path}?{query}` as it was sent: decoded, the path could be another.
    let path = asked.uri.path_and_query().map_or("", |path| path.as_str());
    let path = path.splitn(5, '/').nth(4).ok_or(ApiError::NotFound)?;
    let uri =
        Uri::try_from(format!("/gatekeeper/api/admin/{path}")).map_err(anyhow::Error::from)?;
    // A new one: axum would add the slug to the ids that the tenant's routes read from their path.
    let mut request = Request::new(body);
    *request.method_mut() = asked.method;
    *request.uri_mut() = uri;
    *request.headers_mut() = asked.headers;
    request.extensions_mut().insert(identity);
    let router = tenant.router.clone();
    let Ok(response) = router
        .oneshot(request)
        .instrument(tenant.state.span())
        .await;
    Ok(response)
}
