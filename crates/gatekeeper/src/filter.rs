//! Synchronous request filter middleware.

use std::{
    future::{self, Ready},
    task::{Context, Poll},
};

use axum::{extract::Request, response::Response};
use futures_util::future::Either;
use tower::{Layer, Service};

#[derive(Clone)]
pub(crate) struct FilterLayer<F>(F);

#[derive(Clone)]
pub(crate) struct FilterService<S, F> {
    inner: S,
    check: F,
}

pub(crate) const fn filter<F: Fn(&Request) -> Option<Response> + Clone>(
    check: F,
) -> FilterLayer<F> {
    FilterLayer(check)
}

impl<S, F: Clone> Layer<S> for FilterLayer<F> {
    type Service = FilterService<S, F>;

    fn layer(&self, inner: S) -> Self::Service {
        FilterService {
            inner,
            check: self.0.clone(),
        }
    }
}

impl<S, F> Service<Request> for FilterService<S, F>
where
    S: Service<Request, Response = Response>,
    F: Fn(&Request) -> Option<Response>,
{
    type Response = Response;
    type Error = S::Error;
    type Future = Either<Ready<Result<Response, S::Error>>, S::Future>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, request: Request) -> Self::Future {
        match (self.check)(&request) {
            Some(response) => Either::Left(future::ready(Ok(response))),
            None => Either::Right(self.inner.call(request)),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::SeqCst},
    };

    use axum::{Router, body::Body, response::IntoResponse as _, routing::get};
    use http::StatusCode;
    use tower::ServiceExt as _;

    use super::*;

    #[tokio::test]
    async fn filter_short_circuits_on_some_and_forwards_on_none() {
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&hits);
        let count = move || {
            counter.fetch_add(1, SeqCst);
            future::ready(())
        };
        let app = Router::new()
            .route("/test", get(count))
            .layer(filter(|req: &Request| {
                req.headers()
                    .contains_key("x-block")
                    .then(|| StatusCode::FORBIDDEN.into_response())
            }));

        let blocked = Request::get("/test")
            .header("x-block", "1")
            .body(Body::empty())
            .expect("valid");
        let status = app.clone().oneshot(blocked).await.expect("ok").status();
        assert_eq!((status, hits.load(SeqCst)), (StatusCode::FORBIDDEN, 0));

        let allowed = Request::get("/test").body(Body::empty()).expect("valid");
        let status = app.oneshot(allowed).await.expect("ok").status();
        assert_eq!((status, hits.load(SeqCst)), (StatusCode::OK, 1));
    }
}
