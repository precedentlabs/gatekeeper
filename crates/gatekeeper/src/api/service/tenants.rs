//! `/service/tenants`: tenants are created, changed and deleted while the server runs.

use std::{future::ready, sync::Arc, time::Duration};

use axum::{
    Json, Router,
    extract::State,
    routing::{get, put},
};
use futures_util::{StreamExt as _, stream};
use http::StatusCode;
use jiff::Timestamp;
use rusqlite::Transaction;
use serde::{Deserialize, Serialize};
use tokio::time::timeout;
use tracing::Instrument as _;

use super::{Commit, Ids, JsonBody, served};
use crate::{
    audit::Actor,
    db::in_time,
    error::ApiError,
    files,
    realm::{Realm, Refusal},
    state::AppState,
    store::{
        providers,
        tenants::{self, TenantUpdate},
        users,
    },
    tenants::Tenants,
};

/// How many tenants are counted at once for the list.
const AT_ONCE: usize = 16;

/// How long the answer to a deletion waits for the end of it. A failing export can hold that up for
/// days.
const REMOVED_WITHIN: Duration = Duration::from_secs(10);

#[derive(Serialize)]
struct Tenant {
    #[serde(flatten)]
    stored: tenants::Tenant,
    status: &'static str,
    /// `None`, like `providers`: not countable now.
    users: Option<u32>,
    connections: usize,
    providers: Option<u32>,
}

#[derive(Deserialize)]
struct TenantCreate {
    slug: String,
    #[serde(flatten)]
    terms: TenantUpdate,
}

#[derive(Deserialize)]
struct Suspension {
    suspended: bool,
}

pub(super) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/tenants", get(list).post(create))
        .route("/tenants/{slug}", put(update).delete(delete))
        .route("/tenants/{slug}/suspended", put(suspend))
}

impl Tenant {
    async fn new(tenants: &Tenants, stored: tenants::Tenant) -> Self {
        let served = tenants.get(&stored.slug);
        let Some(served) = served.filter(|served| served.state.realm == Realm::Tenant(stored.id))
        else {
            return Self {
                stored,
                status: "unavailable",
                users: None,
                connections: 0,
                providers: None,
            };
        };
        let counted = count(&served.state).instrument(served.state.span()).await;
        let (users, providers) = counted.unzip();
        Self {
            stored,
            status: match served.state.refusal(Timestamp::now()) {
                None => "active",
                Some(Refusal::Suspended) => "suspended",
                Some(Refusal::Ended) => "ended",
            },
            users,
            connections: served.state.conns.count(),
            providers,
        }
    }
}

/// The users and own providers of a tenant. An error is logged: neither it nor a busy tenant must
/// hide the other ones.
async fn count(state: &AppState) -> Option<(u32, u32)> {
    let read = state
        .db
        .read(|conn| -> rusqlite::Result<_> { Ok((users::count(conn)?, providers::count(conn)?)) });
    in_time(read)
        .await
        .inspect_err(|error| {
            let error = format!("{error:#}");
            tracing::error!(error, "a tenant cannot be counted");
        })
        .ok()
}

async fn list(State(state): State<Arc<AppState>>) -> Result<Json<Vec<Tenant>>, ApiError> {
    let tenants = served(&state)?;
    let stored = state.db.read(tenants::list).await?;
    // One that was just being created is served after this.
    drop(tenants.turn().await);
    let shown = stream::iter(stored).map(|stored| Tenant::new(&tenants, stored));
    Ok(Json(shown.buffered(AT_ONCE).collect().await))
}

async fn create(
    commit: Commit,
    JsonBody(TenantCreate { slug, terms }): JsonBody<TenantCreate>,
) -> Result<Json<Tenant>, ApiError> {
    let tenants = served(&commit.state)?;
    let turn = tenants.turn().await;
    let shared = Arc::clone(&commit.state.shared);
    let opening = Arc::clone(&tenants);
    let created = commit.run_and(
        move |t, now, actor| {
            let id = files::create_tenant(&shared.config, t, (now, actor), &slug, &terms)?;
            tenants::get(t, id)
        },
        async move |created| {
            opening.open(&created).await?;
            drop(turn);
            Ok(created)
        },
    );
    Ok(Json(Tenant::new(&tenants, created.await?).await))
}

async fn update(
    commit: Commit,
    Ids(slug): Ids<String>,
    JsonBody(terms): JsonBody<TenantUpdate>,
) -> Result<Json<Tenant>, ApiError> {
    change(commit, slug, move |t, now, actor, id| {
        tenants::update(t, now, actor, id, &terms)
    })
    .await
}

async fn suspend(
    commit: Commit,
    Ids(slug): Ids<String>,
    JsonBody(Suspension { suspended }): JsonBody<Suspension>,
) -> Result<Json<Tenant>, ApiError> {
    change(commit, slug, move |t, now, actor, id| {
        tenants::suspend(t, now, actor, id, suspended)
    })
    .await
}

/// Changes the tenant with this slug and answers with it as stored.
async fn change(
    commit: Commit,
    slug: String,
    change: impl FnOnce(&Transaction<'_>, Timestamp, Actor<'_>, i64) -> Result<(), ApiError>
    + Send
    + 'static,
) -> Result<Json<Tenant>, ApiError> {
    let tenants = served(&commit.state)?;
    let turn = tenants.turn().await;
    let applying = Arc::clone(&tenants);
    let changed = commit.run_and(
        move |t, now, actor| {
            let id = tenants::by_slug(t, &slug)?;
            change(t, now, actor, id)?;
            tenants::get(t, id)
        },
        move |changed| {
            applying.apply(&changed);
            drop(turn);
            ready(Ok(changed))
        },
    );
    Ok(Json(Tenant::new(&tenants, changed.await?).await))
}

/// Answers once the removal has ended, or after [`REMOVED_WITHIN`] while it goes on.
async fn delete(commit: Commit, Ids(slug): Ids<String>) -> Result<StatusCode, ApiError> {
    let tenants = served(&commit.state)?;
    let turn = tenants.turn().await;
    let closing = Arc::clone(&tenants);
    let closed = commit.run_and(
        move |t, now, actor| {
            let id = tenants::by_slug(t, &slug)?;
            // Without one that works the server would not start again.
            if !tenants.serves_another(id) {
                return Err(ApiError::LastTenant);
            }
            tenants::delete(t, now, actor, id)?;
            Ok(id)
        },
        move |id| {
            let closed = closing.close(id);
            drop(turn);
            ready(Ok(closed))
        },
    );
    if let Ok(closed) = timeout(REMOVED_WITHIN, closed.await?).await {
        closed.map_err(anyhow::Error::from)?;
    }
    Ok(StatusCode::NO_CONTENT)
}
