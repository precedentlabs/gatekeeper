//! What a logged-in connection can reach.

use std::sync::Arc;

use axum::{Router, middleware, routing::any};

use crate::{api, error::ApiError, guard, proxy, realm::Realm, skill, state::AppState, web};

pub fn new(state: Arc<AppState>) -> Router {
    let routes = Router::new()
        .merge(api::routes(&state))
        .merge(web::routes());
    let routes = match state.realm {
        // A service admin has no models. The web UI would answer the path of the skill.
        Realm::Service => routes.route(skill::PATH, any(async || ApiError::NotFound)),
        Realm::Tenant(_) => routes.merge(proxy::routes()).merge(skill::routes()),
    };
    guarded(routes, Arc::clone(&state)).with_state(state)
}

/// Puts the guard around every route and around the answer to unknown paths.
pub fn guarded<S: Clone + Send + Sync + 'static>(
    routes: Router<S>,
    state: Arc<AppState>,
) -> Router<S> {
    routes
        .fallback(async || ApiError::NotFound)
        .layer(middleware::from_fn_with_state(state, guard::check))
}
