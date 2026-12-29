//! What a logged-in connection can reach.

use std::sync::Arc;

use axum::{Router, middleware};

use crate::{api, error::ApiError, guard, proxy, skill, state::AppState, web};

pub fn new(state: Arc<AppState>) -> Router {
    let routes = Router::new()
        .merge(api::routes(&state))
        .merge(proxy::routes())
        .merge(skill::routes())
        .merge(web::routes());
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
