//! What a logged-in connection can reach.

use std::sync::Arc;

use axum::{Router, extract::Request, routing::any};

use crate::{
    api, error::ApiError, filter, guard, proxy, realm::Realm, skill, state::AppState, web,
};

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
        .layer(filter::filter(move |request: &Request| {
            guard::check(&state, request)
        }))
}

#[cfg(test)]
mod tests {
    use std::{
        future::ready,
        sync::atomic::{AtomicUsize, Ordering::SeqCst},
    };

    use axum::{body::Body, routing::post};
    use http::{
        HeaderName, StatusCode,
        header::{HOST, ORIGIN},
    };
    use tower::ServiceExt as _;

    use super::*;
    use crate::{server::testing::state, store::testing::audit};

    async fn send(router: &Router, headers: &[(HeaderName, &str)]) -> StatusCode {
        let req = headers
            .iter()
            .fold(Request::post("/gatekeeper/api/ping"), |b, (k, v)| {
                b.header(k, *v)
            })
            .body(Body::empty())
            .expect("valid");
        router
            .clone()
            .oneshot(req)
            .await
            .expect("infallible")
            .status()
    }

    #[tokio::test]
    async fn guarded_short_circuits_blocked_without_calling_inner() {
        let dir = tempfile::tempdir().expect("temp dir");
        let state = state(&dir);
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&hits);
        let count = move || {
            counter.fetch_add(1, SeqCst);
            ready(())
        };
        let app = guarded(
            Router::new().route("/gatekeeper/api/ping", post(count)),
            Arc::clone(&state),
        );
        let csrf = HeaderName::from_static("x-gatekeeper-csrf");
        assert_eq!(
            (
                send(&app, &[(HOST, "localhost"), (csrf, "1")]).await,
                hits.load(SeqCst)
            ),
            (StatusCode::OK, 1)
        );

        let blocked = [
            ("host", &[(HOST, "evil.example")][..]),
            (
                "origin",
                &[(HOST, "localhost"), (ORIGIN, "http://evil.example")],
            ),
            ("csrf", &[(HOST, "localhost")]),
        ];
        for (i, (reason, headers)) in blocked.into_iter().enumerate() {
            assert_eq!(send(&app, headers).await, StatusCode::FORBIDDEN, "{reason}");
            assert_eq!(hits.load(SeqCst), 1, "{reason}");
            let entries = audit(&state.db).await;
            assert_eq!(entries.len(), i + 1, "{reason}: {entries:?}");
            assert!(
                entries[i].contains("guard.blocked")
                    && entries[i].contains(&format!(r#""reason":"{reason}""#)),
                "{reason}: {entries:?}"
            );
        }
    }
}
