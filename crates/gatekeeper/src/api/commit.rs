//! Changes: each one is committed in a transaction of its own and then put into force. The
//! connections that a change ends are closed.

use std::{future::ready, marker::PhantomData, sync::Arc, time::Duration};

use axum::{Json, extract::FromRequestParts, response::Response};
use http::{StatusCode, request::Parts};
use jiff::Timestamp;
use rusqlite::{Connection, Transaction};
use tokio::{runtime::Handle, time::sleep};
use tracing::Instrument as _;

use super::extract::Caller;
use crate::{
    audit::Actor,
    conns::Conns,
    error::ApiError,
    realm::Realm,
    ssh::Identity,
    state::AppState,
    store::{self, keys::UserKey},
};

/// How long the connection that a change came through stays open when the change ends it. The
/// answer must reach the client first, and nothing tells when it has.
const LAST_ANSWER: Duration = Duration::from_millis(500);

/// The connections that a change ends.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Cut {
    Nothing,
    User(i64),
    Key(i64),
}

/// What the key that asks for a change must still be allowed when it is made. The [`Identity`] is
/// from the login, and a change that took the right away may have been committed since.
pub(super) trait Right: Send + Sync + 'static {
    fn check(conn: &Connection, identity: &Identity) -> Result<(), ApiError>;
}

/// To change everything: an admin key.
pub(super) struct Admin;

/// To change what belongs to the user of the [`Identity`]: any key.
pub(super) struct Own;

/// What a changing request needs: the state and who asks. Only an admin may make the change unless
/// the handler names another right.
pub(super) struct Commit<R: Right = Admin> {
    pub(super) state: Arc<AppState>,
    pub(super) caller: Arc<Caller>,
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
            caller: Arc::new(Caller::from_request_parts(parts, state).await?),
            right: PhantomData,
        })
    }
}

impl<R: Right> Commit<R> {
    /// Fails without the right. For a request that changes nothing but sends an API key or a user's
    /// token out: that takes the same right as a change.
    pub(super) async fn check(&self) -> Result<(), ApiError> {
        let nothing = Self {
            state: Arc::clone(&self.state),
            caller: Arc::clone(&self.caller),
            right: PhantomData,
        };
        nothing.run(|_, _, _| Ok(())).await
    }

    /// [`Self::run_and`] for a change that ends no connection.
    pub(super) async fn run<T: Send + 'static>(
        self,
        change: impl FnOnce(&Transaction<'_>, Timestamp, Actor<'_>) -> Result<T, ApiError>
        + Send
        + 'static,
    ) -> Result<T, ApiError> {
        self.run_and(change, |answer| ready(Ok(answer))).await
    }

    /// Runs `write`, which returns the id of what it wrote, and answers with that as stored.
    pub(super) async fn save<I: 'static, T: Send + 'static>(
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

    pub(super) async fn delete<I: Send + 'static>(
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

    /// [`Self::run_and`] for a change that ends connections.
    pub(super) async fn run_and_cut<T: Send + 'static>(
        self,
        change: impl FnOnce(&Transaction<'_>, Timestamp, Actor<'_>) -> Result<(T, Cut), ApiError>
        + Send
        + 'static,
    ) -> Result<T, ApiError> {
        let (state, caller) = (Arc::clone(&self.state), Arc::clone(&self.caller));
        self.run_and(change, move |(answer, cut)| {
            close(&state.conns, &caller.identity, cut);
            ready(Ok(answer))
        })
        .await
    }

    /// Commits `change`, takes the `step` that follows from what it wrote, puts it into force and
    /// returns the answer of the step. All of it runs in a task of its own: the request is dropped
    /// when its client goes away, and what is committed must take effect nevertheless.
    pub(super) async fn run_and<W, T, F>(
        self,
        change: impl FnOnce(&Transaction<'_>, Timestamp, Actor<'_>) -> Result<W, ApiError>
        + Send
        + 'static,
        step: impl FnOnce(W) -> F + Send + 'static,
    ) -> Result<T, ApiError>
    where
        W: Send + 'static,
        T: Send + 'static,
        F: Future<Output = Result<T, ApiError>> + Send,
    {
        let Self { state, caller, .. } = self;
        let task = async move {
            let written = write::<R, _>(&state, &caller, change).await;
            let written = written.inspect_err(|error| match error {
                // Here, because the connection is being closed, and the request goes with it.
                ApiError::AdminKeyRequired => caller.note_denied(&state.audit),
                _ => log("a change failed", error),
            })?;
            // Before the reload, which waits for a thread and may fail.
            let answer = step(written).await;
            let reloaded = state.reload().await;
            let answer = answer.and_then(|answer| reloaded.map(|()| answer));
            answer.inspect_err(|error| log("a change is stored but not in force", error))
        };
        // Detached when the request goes away; it ends by itself.
        let task = tokio::spawn(task.in_current_span());
        task.await.map_err(anyhow::Error::from)?
    }
}

/// Closes the connections that a committed change ends. A login that comes now asks the database.
fn close(conns: &Arc<Conns>, asking: &Identity, cut: Cut) {
    let &Identity {
        conn_id,
        user_id,
        key_id,
        ..
    } = asking;
    match cut {
        Cut::Nothing => {}
        Cut::User(id) => conns.close_user(id, Some(conn_id)),
        Cut::Key(id) => conns.close_key(id, Some(conn_id)),
    }
    // In a tenant they are those of someone else when a service admin asks, but no connection there
    // has the id of the one to close.
    if cut == Cut::User(user_id) || cut == Cut::Key(key_id) {
        // Detached: it ends by itself, whether or not anyone still waits for the answer.
        tokio::spawn(close_later(Arc::clone(conns), conn_id));
    }
}

/// Commits `change` if the key that asks for it still has the right.
async fn write<R: Right, T: Send + 'static>(
    state: &AppState,
    caller: &Arc<Caller>,
    change: impl FnOnce(&Transaction<'_>, Timestamp, Actor<'_>) -> Result<T, ApiError> + Send + 'static,
) -> Result<T, ApiError> {
    let shared = &state.shared;
    let asking = Arc::clone(caller);
    if caller.identity.realm != state.realm {
        // A service admin in a tenant, whose key is in another database than the change.
        let (service_db, rights) = (Arc::clone(&shared.service_db), Arc::clone(&shared.rights));
        let runtime = Handle::current();
        let write = move |t: &Transaction<'_>| {
            // Only now, or the queue of one tenant would hold up every change of the service.
            let unchanged = runtime.block_on(rights.read_owned());
            service_db.read_blocking(|conn| R::check(conn, &asking.identity))?;
            let answer = change(t, Timestamp::now(), (&asking.identity).into())?;
            // Along with the answer, because the commit comes after this.
            Ok::<_, ApiError>((answer, unchanged))
        };
        let (answer, _unchanged) = state.db.write(write).await?;
        return Ok(answer);
    }
    let _changing = match state.realm {
        Realm::Service => Some(shared.rights.write().await),
        Realm::Tenant(_) => None,
    };
    let write = move |t: &Transaction<'_>| {
        R::check(t, &asking.identity)?;
        change(t, Timestamp::now(), (&asking.identity).into())
    };
    state.db.write(write).await
}

async fn close_later(conns: Arc<Conns>, conn_id: u64) {
    sleep(LAST_ANSWER).await;
    conns.close_conn(conn_id);
}

impl Right for Admin {
    fn check(conn: &Connection, identity: &Identity) -> Result<(), ApiError> {
        match usable_key(conn, identity) {
            Ok(key) if key.is_admin => Ok(()),
            Ok(_) | Err(ApiError::NotFound) => Err(ApiError::AdminKeyRequired),
            Err(error) => Err(error),
        }
    }
}

impl Right for Own {
    fn check(conn: &Connection, identity: &Identity) -> Result<(), ApiError> {
        usable_key(conn, identity).map(drop)
    }
}

/// The key of the connection as stored now; `NotFound` once it is deleted or its user disabled.
fn usable_key(conn: &Connection, identity: &Identity) -> Result<UserKey, ApiError> {
    let key = store::keys::get(conn, identity.key_id)?;
    if store::users::get(conn, key.user_id)?.enabled {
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
