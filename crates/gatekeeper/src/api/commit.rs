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
    end_date,
    error::ApiError,
    realm::Realm,
    ssh::Identity,
    state::AppState,
    store::{self, keys::UserKey},
};

/// How long the connection that a change came through stays open when the change ends it. The
/// answer must reach the client first, and nothing tells when it has.
const LAST_ANSWER: Duration = Duration::from_millis(500);

/// The connections that a change ends, at once or later.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Cut {
    Nothing,
    User(i64),
    Key(i64),
    /// Those of the user end at the stored end date.
    Until(i64),
}

/// What the key that asks for a change must still be allowed when it is made. The [`Identity`] is
/// from the login, and a change that took the right away may have been committed since.
pub(super) trait Right: Send + Sync + 'static {
    fn check(conn: &Connection, identity: &Identity, now: Timestamp) -> Result<(), ApiError>;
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
        let (state, caller) = (Arc::clone(&self.state), Arc::clone(&self.caller));
        in_own_task(async move { write::<R, _>(&state, &caller, |_, _, _| Ok(())).await }).await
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
        self.run_and(change, async move |(answer, cut)| {
            close(&state, &caller.identity, cut).await?;
            Ok(answer)
        })
        .await
    }

    /// Commits `change`, takes the `step` that follows from what it wrote, puts it into force and
    /// returns the answer of the step. What is committed takes effect also when the client goes away.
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
        in_own_task(async move {
            let written = write::<R, _>(&state, &caller, change).await?;
            // Before the reload, which waits for a thread and may fail.
            let answer = step(written).await;
            let reloaded = state.reload().await;
            let answer = answer.and_then(|answer| reloaded.map(|()| answer));
            answer.inspect_err(|error| log("a change is stored but not in force", error))
        })
        .await
    }
}

/// Runs `work` to its end: the request is dropped when its client goes away.
async fn in_own_task<T: Send + 'static>(
    work: impl Future<Output = Result<T, ApiError>> + Send + 'static,
) -> Result<T, ApiError> {
    // Detached when the request goes away; it ends by itself.
    let task = tokio::spawn(work.in_current_span());
    task.await.map_err(anyhow::Error::from)?
}

/// Closes the connections that a committed change ends. A login that comes now asks the database.
async fn close(state: &AppState, asking: &Identity, cut: Cut) -> Result<(), ApiError> {
    let conns = &state.conns;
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
        Cut::Until(id) => set_stored_end(state, id).await?,
    }
    // In a tenant they are those of someone else when a service admin asks, but no connection there
    // has the id of the one to close.
    if cut == Cut::User(user_id) || cut == Cut::Key(key_id) {
        // Detached: it ends by itself, whether or not anyone still waits for the answer.
        tokio::spawn(close_later(Arc::clone(conns), conn_id));
    }
    Ok(())
}

/// Reads the end date again, on the writer thread: changes made at once come here in any order, and
/// the last one must set what was committed last.
async fn set_stored_end(state: &AppState, user_id: i64) -> Result<(), ApiError> {
    let conns = Arc::clone(&state.conns);
    let set = move |t: &Transaction<'_>| match store::users::get(t, user_id) {
        Ok(user) => {
            conns.set_end(user_id, end_date::parse(user.ends_at)?);
            Ok(())
        }
        // Deleted since, which closes them.
        Err(ApiError::NotFound) => Ok(()),
        Err(error) => Err(error),
    };
    state.db.write(set).await
}

/// Commits `change` if the key that asks for it still has the right.
async fn write<R: Right, T: Send + 'static>(
    state: &AppState,
    caller: &Arc<Caller>,
    change: impl FnOnce(&Transaction<'_>, Timestamp, Actor<'_>) -> Result<T, ApiError> + Send + 'static,
) -> Result<T, ApiError> {
    let written = transact::<R, _>(state, caller, change).await;
    written.inspect_err(|error| match error {
        // Here, because the connection is being closed, and the request goes with it.
        ApiError::AdminKeyRequired => caller.note_denied(&state.audit),
        _ => log("a change failed", error),
    })
}

async fn transact<R: Right, T: Send + 'static>(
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
            let now = Timestamp::now();
            service_db.read_blocking(|conn| R::check(conn, &asking.identity, now))?;
            let answer = change(t, now, (&asking.identity).into())?;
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
        let now = Timestamp::now();
        R::check(t, &asking.identity, now)?;
        change(t, now, (&asking.identity).into())
    };
    state.db.write(write).await
}

async fn close_later(conns: Arc<Conns>, conn_id: u64) {
    sleep(LAST_ANSWER).await;
    conns.close_conn(conn_id);
}

impl Right for Admin {
    fn check(conn: &Connection, identity: &Identity, now: Timestamp) -> Result<(), ApiError> {
        match usable_key(conn, identity, now) {
            Ok(key) if key.is_admin => Ok(()),
            Ok(_) | Err(ApiError::NotFound) => Err(ApiError::AdminKeyRequired),
            Err(error) => Err(error),
        }
    }
}

impl Right for Own {
    fn check(conn: &Connection, identity: &Identity, now: Timestamp) -> Result<(), ApiError> {
        usable_key(conn, identity, now).map(drop)
    }
}

/// The key of the connection as stored now; `NotFound` once it is deleted, or its user disabled or
/// past the end date.
fn usable_key(conn: &Connection, identity: &Identity, now: Timestamp) -> Result<UserKey, ApiError> {
    let key = store::keys::get(conn, identity.key_id)?;
    if store::users::get(conn, key.user_id)?.is_enabled_at(now) {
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

#[cfg(test)]
mod tests {
    use std::{sync::mpsc, thread};

    use http::Method;
    use jiff::SignedDuration;
    use tokio::{runtime::Runtime, sync::oneshot};

    use super::*;
    use crate::{
        conns::Holder,
        server::testing,
        store::{
            testing::{NOW, add_key, add_user, key, open, set_access},
            users::{self, UserUpdate},
        },
    };

    fn identity(user_id: i64, key_id: i64) -> Identity {
        Identity {
            realm: Realm::Tenant(1),
            user_id,
            username: "bob".into(),
            key_id,
            key_fingerprint: "SHA512:x".into(),
            is_admin_key: true,
            conn_id: 1,
            ip: [192, 0, 2, 1].into(),
        }
    }

    /// The codes with which `identity` is refused a change of its own and one as an admin, just
    /// before, at and just after [`NOW`].
    fn refusals(conn: &Connection, identity: &Identity) -> [[Option<&'static str>; 2]; 3] {
        [-1, 0, 1].map(|after| {
            let now = NOW + SignedDuration::from_millis(after);
            let checks = [
                Own::check(conn, identity, now),
                Admin::check(conn, identity, now),
            ];
            checks.map(|checked| checked.err().map(|error| error.status_and_code().1))
        })
    }

    #[tokio::test]
    async fn no_change_is_made_from_the_end_date_of_the_user_on() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = open(&dir);
        let bob = add_user(&db, "bob").await;
        // Before there is any admin, so that bob may have an end date.
        let end = Some(NOW.as_millisecond());
        set_access(&db, bob, (true, end)).await.expect("allowed");
        let key_id = add_key(&db, bob, "laptop", (key(), true))
            .await
            .expect("a new key");
        let identity = identity(bob, key_id);
        let checked = db.read(move |conn| Ok::<_, ApiError>(refusals(conn, &identity)));
        let refused = [Some("not_found"), Some("admin_key_required")];
        assert_eq!(
            checked.await.expect("a valid query"),
            [[None, None], refused, refused],
            "before, at and after the date"
        );
    }

    /// Gives the user an end date. `before` runs in the transaction.
    async fn change_end(
        state: Arc<AppState>,
        admin: Identity,
        (user_id, ends_at): (i64, Option<i64>),
        before: impl FnOnce() + Send + 'static,
    ) -> Result<(), ApiError> {
        let caller = Caller {
            identity: admin,
            method: Method::PUT,
            path: String::new(),
        };
        let commit = Commit::<Admin> {
            state,
            caller: Arc::new(caller),
            right: PhantomData,
        };
        let update = UserUpdate {
            display_name: String::new(),
            enabled: true,
            ends_at,
        };
        let change = move |t: &Transaction<'_>, now, actor: Actor<'_>| {
            before();
            users::update(t, now, actor, user_id, &update)?;
            Ok(((), Cut::Until(user_id)))
        };
        commit.run_and_cut(change).await
    }

    /// The runtime has one thread. The test holds it from before the older change is committed until
    /// the newer one is in force, so the older one closes connections last.
    #[tokio::test]
    async fn open_connections_get_the_end_date_that_was_committed_last() {
        let end = Timestamp::constant(4_102_444_800, 0);
        let date = Some(end.as_millisecond());
        for (older, newer) in [(None, date), (date, None)] {
            let dir = tempfile::tempdir().expect("temp dir");
            let state = testing::state(&dir);
            let [alice, bob] = [
                add_user(&state.db, "alice").await,
                add_user(&state.db, "bob").await,
            ];
            let key_id = add_key(&state.db, alice, "laptop", (key(), true)).await;
            let admin = identity(alice, key_id.expect("a new key"));
            let holder = Holder {
                user_id: bob,
                key_id: 0,
                ends_at: None,
            };
            let conn = state.conns.register(holder, None).expect("the first one");

            let (running, is_running) = oneshot::channel();
            let (go, may_go) = mpsc::channel();
            let wait = move || assert!(running.send(()).is_ok() && may_go.recv().is_ok());
            let first = change_end(Arc::clone(&state), admin.clone(), (bob, older), wait);
            let first = tokio::spawn(first);
            is_running.await.expect("the older change runs");
            go.send(()).expect("it waits");
            let second = change_end(Arc::clone(&state), admin.clone(), (bob, newer), || ());
            let second = thread::spawn(|| Runtime::new().expect("a runtime").block_on(second));
            second.join().expect("no panic").expect("a valid change");
            first.await.expect("no panic").expect("a valid change");

            state.conns.close_ended(end);
            let is_closed = conn.close.is_cancelled();
            assert_eq!(is_closed, newer.is_some(), "{older:?}, then {newer:?}");

            let deleted_since = close(&state, &admin, Cut::Until(99)).await;
            deleted_since.expect("nothing is left to do");
        }
    }
}
