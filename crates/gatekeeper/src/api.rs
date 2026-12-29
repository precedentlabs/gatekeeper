//! The management API under `/gatekeeper/api`; `ui/shared/src/api.ts` with its golden fixtures is
//! the wire contract.
//!
//! Every audited change goes through [`Commit`]. Every body, query string and path is read by an
//! extractor of this module, so that what these refuse has the shape of all other errors.

mod access_review;
mod audit;
mod groups;
mod me;
mod models;
mod policies;
mod prices;
mod providers;
mod settings;
mod tokens;
mod usage;
mod users;

use std::{future::ready, marker::PhantomData, sync::Arc, time::Duration};

use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::{
        FromRequest, FromRequestParts, NestedPath, Path, Query, Request, State,
        rejection::BytesRejection,
    },
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::any,
};
use foldhash::HashMap;
use gk_policy::PathAccess;
use http::{
    HeaderValue, Method, StatusCode,
    header::{CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_TYPE, X_CONTENT_TYPE_OPTIONS},
    request::Parts,
};
use jiff::Timestamp;
use rusqlite::{Connection, Transaction};
use serde::de::DeserializeOwned;
use serde_json::{Map, error::Category};
use tokio::time::sleep;
use tower_http::set_header::SetResponseHeaderLayer;

use crate::{
    audit::{Actor, Audit, Event, Kind, Severity},
    catalog::{self, Catalog},
    conns::Conns,
    discovery::user_lists,
    error::ApiError,
    ssh::Identity,
    state::{AppState, Snapshot},
    store::{self, keys::UserKey},
};

/// How long the connection that a change came through stays open when the change ends it. The
/// answer must reach the client first, and nothing tells when it has.
const LAST_ANSWER: Duration = Duration::from_millis(500);

/// Every route under `/admin` needs an admin key.
pub fn routes(state: &Arc<AppState>) -> Router<Arc<AppState>> {
    let admin = Router::new()
        .merge(access_review::routes())
        .merge(audit::routes())
        .merge(groups::routes())
        .merge(models::routes())
        .merge(policies::routes())
        .merge(prices::routes())
        .merge(providers::routes())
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
        ));
    Router::new()
        .nest("/gatekeeper/api", me::routes())
        .nest("/gatekeeper/api/admin", admin)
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

/// Records that an everyday key asked for something of an admin.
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

/// Who asks for what.
struct Caller {
    identity: Identity,
    method: Method,
    path: String,
}

impl<S: Send + Sync> FromRequestParts<S> for Caller {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Response> {
        let identity = Extension::from_request_parts(parts, state).await;
        let Extension(identity) = identity.map_err(IntoResponse::into_response)?;
        let nested = NestedPath::from_request_parts(parts, state).await;
        let nested = nested.map_err(IntoResponse::into_response)?;
        Ok(Self {
            identity,
            method: parts.method.clone(),
            // The request's own path has lost the prefix it is nested under.
            path: [nested.as_str(), parts.uri.path()].concat(),
        })
    }
}

impl Caller {
    fn note_denied(&self, audit: &Audit) {
        note_denied(audit, &self.identity, &self.method, &self.path);
    }
}

/// The connections that a change ends.
#[derive(PartialEq, Eq)]
enum Cut {
    Nothing,
    User(i64),
    Key(i64),
}

/// What the key that asks for a change must still be allowed when it is made. The [`Identity`] is
/// from the login, and a change that took the right away may have been committed since.
trait Right: Send + 'static {
    fn check(transaction: &Transaction<'_>, identity: &Identity) -> Result<(), ApiError>;
}

/// To change everything: an admin key.
struct Admin;

/// To change what belongs to the user of the [`Identity`]: any key.
struct Own;

/// What a changing request needs: the state and who asks. Only an admin may make the change unless
/// the handler names another right.
struct Commit<R: Right = Admin> {
    state: Arc<AppState>,
    caller: Caller,
    right: PhantomData<R>,
}

impl<R: Right> FromRequestParts<Arc<AppState>> for Commit<R> {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Response> {
        Ok(Self {
            state: Arc::clone(state),
            caller: Caller::from_request_parts(parts, state).await?,
            right: PhantomData,
        })
    }
}

impl<R: Right> Commit<R> {
    /// [`Self::run_and_cut`] for a change that ends no connection.
    async fn run<T: Send + 'static>(
        self,
        change: impl FnOnce(&Transaction<'_>, Timestamp, Actor<'_>) -> Result<T, ApiError>
        + Send
        + 'static,
    ) -> Result<T, ApiError> {
        self.run_and_cut(move |t, now, actor| Ok((change(t, now, actor)?, Cut::Nothing)))
            .await
    }

    /// Runs `write`, which returns the id of what it wrote, and answers with that as stored.
    async fn save<I: 'static, T: Send + 'static>(
        self,
        write: impl FnOnce(&Transaction<'_>, Timestamp, Actor<'_>) -> Result<I, ApiError>
        + Send
        + 'static,
        read: fn(&Connection, I) -> Result<T, ApiError>,
    ) -> Result<Json<T>, ApiError> {
        self.run(move |t, now, actor| read(t, write(t, now, actor)?))
            .await
            .map(Json)
    }

    async fn delete<I: Send + 'static>(
        self,
        id: I,
        cut: Cut,
        delete: fn(&Transaction<'_>, Timestamp, Actor<'_>, I) -> Result<(), ApiError>,
    ) -> Result<StatusCode, ApiError> {
        self.run_and_cut(move |t, now, actor| {
            delete(t, now, actor, id)?;
            Ok((StatusCode::NO_CONTENT, cut))
        })
        .await
    }

    /// Commits `change`, closes the connections it ends and puts it into force, then returns its
    /// answer. All of it runs in a task of its own: the request is dropped when its client goes
    /// away, and what is committed must take effect nevertheless.
    async fn run_and_cut<T: Send + 'static>(
        self,
        change: impl FnOnce(&Transaction<'_>, Timestamp, Actor<'_>) -> Result<(T, Cut), ApiError>
        + Send
        + 'static,
    ) -> Result<T, ApiError> {
        let Self { state, caller, .. } = self;
        let caller = Arc::new(caller);
        // Detached when the request goes away; it ends by itself.
        let task = tokio::spawn(async move {
            let asking = Arc::clone(&caller);
            let write = move |transaction: &Transaction<'_>| {
                R::check(transaction, &asking.identity)?;
                change(transaction, Timestamp::now(), (&asking.identity).into())
            };
            let written = state.db.write(write).await;
            let (answer, cut) = written.inspect_err(|error| match error {
                // Here, because the connection is being closed, and the request goes with it.
                ApiError::AdminKeyRequired => caller.note_denied(&state.audit),
                _ => log("a change failed", error),
            })?;
            let Identity {
                conn_id,
                user_id,
                key_id,
                ..
            } = caller.identity;
            // Before the reload, which waits for a thread and may fail: a login asks the database.
            match cut {
                Cut::Nothing => {}
                Cut::User(id) => state.conns.close_user(id, Some(conn_id)),
                Cut::Key(id) => state.conns.close_key(id, Some(conn_id)),
            }
            if cut == Cut::User(user_id) || cut == Cut::Key(key_id) {
                // Detached: it ends by itself, whether or not anyone still waits for the answer.
                tokio::spawn(close_later(Arc::clone(&state.conns), conn_id));
            }
            let reloaded = state.reload().await;
            reloaded.inspect_err(|error| log("a change is stored but not in force", error))?;
            Ok(answer)
        });
        task.await.map_err(anyhow::Error::from)?
    }
}

async fn close_later(conns: Arc<Conns>, conn_id: u64) {
    sleep(LAST_ANSWER).await;
    conns.close_conn(conn_id);
}

impl Right for Admin {
    fn check(transaction: &Transaction<'_>, identity: &Identity) -> Result<(), ApiError> {
        match usable_key(transaction, identity) {
            Ok(key) if key.is_admin => Ok(()),
            Ok(_) | Err(ApiError::NotFound) => Err(ApiError::AdminKeyRequired),
            Err(error) => Err(error),
        }
    }
}

impl Right for Own {
    fn check(transaction: &Transaction<'_>, identity: &Identity) -> Result<(), ApiError> {
        usable_key(transaction, identity).map(drop)
    }
}

/// The key of the connection as stored now; `NotFound` once it is deleted or its user disabled.
fn usable_key(transaction: &Transaction<'_>, identity: &Identity) -> Result<UserKey, ApiError> {
    let key = store::keys::get(transaction, identity.key_id)?;
    if store::users::get(transaction, key.user_id)?.enabled {
        Ok(key)
    } else {
        Err(ApiError::NotFound)
    }
}

/// For a task whose request may be gone, and with it the answer that would log the error.
fn log(what: &'static str, error: &ApiError) {
    if let ApiError::Internal(error) = error {
        tracing::error!(error = format!("{error:#}"), "{what}");
    }
}

/// A JSON body. A refusal never quotes it, because it may hold an API key or token.
struct JsonBody<T>(T);

impl<T: DeserializeOwned, S: Send + Sync> FromRequest<S> for JsonBody<T> {
    type Rejection = ApiError;

    async fn from_request(request: Request, state: &S) -> Result<Self, ApiError> {
        let body = Bytes::from_request(request, state).await;
        let body = body.map_err(|rejection: BytesRejection| {
            if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
                ApiError::TooLarge
            } else {
                ApiError::InvalidRequest("The request body could not be read.")
            }
        })?;
        serde_json::from_slice(&body).map(Self).map_err(|error| {
            ApiError::InvalidRequest(match error.classify() {
                Category::Data => "A field of the request is missing or has a value of no use.",
                Category::Io | Category::Syntax | Category::Eof => {
                    "The request body is not valid JSON."
                }
            })
        })
    }
}

struct QueryString<T>(T);

impl<T: DeserializeOwned + Send, S: Send + Sync> FromRequestParts<S> for QueryString<T> {
    type Rejection = ApiError;

    fn from_request_parts(
        parts: &mut Parts,
        _state: &S,
    ) -> impl Future<Output = Result<Self, ApiError>> + Send {
        let query = Query::try_from_uri(&parts.uri);
        ready(query.map(|Query(query)| Self(query)).map_err(|_| {
            ApiError::InvalidRequest("A query parameter is missing or has a value of no use.")
        }))
    }
}

/// The ids in a path. A path with something else in their place names nothing.
struct Ids<T>(T);

impl<T: DeserializeOwned + Send, S: Send + Sync> FromRequestParts<S> for Ids<T> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        let path = Path::from_request_parts(parts, state).await;
        path.map(|Path(ids)| Self(ids))
            .map_err(|_| ApiError::NotFound)
    }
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
