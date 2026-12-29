//! `/admin/audit` in pages, and `/admin/audit.jsonl` as one download.

use std::sync::Arc;

use axum::{Json, Router, body::Body, extract::State, response::Response, routing::get};
use serde::Deserialize;

use super::{QueryString, attachment};
use crate::{
    error::ApiError,
    state::AppState,
    store::audit::{self, Filter, Page},
};

#[derive(Deserialize)]
struct Paging {
    before: Option<i64>,
    /// The store caps it.
    limit: Option<usize>,
}

pub(super) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/audit", get(page))
        .route("/audit.jsonl", get(download))
}

async fn page(
    State(state): State<Arc<AppState>>,
    QueryString(filter): QueryString<Filter>,
    QueryString(Paging { before, limit }): QueryString<Paging>,
) -> Result<Json<Page>, ApiError> {
    let limit = limit.unwrap_or(usize::MAX);
    let page = state
        .db
        .read(move |conn| audit::page(conn, &filter, before, limit));
    Ok(Json(page.await?))
}

/// Streamed: the log may be far larger than the memory.
async fn download(
    State(state): State<Arc<AppState>>,
    QueryString(filter): QueryString<Filter>,
) -> Response {
    let lines = audit::download(Arc::clone(&state.db), filter);
    attachment(
        "application/x-ndjson",
        r#"attachment; filename="audit.jsonl""#,
        Body::from_stream(lines),
    )
}
