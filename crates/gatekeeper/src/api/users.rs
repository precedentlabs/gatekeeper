//! `/admin/users`, their keys and their invites.

use std::sync::Arc;

use axum::{
    Json, Router,
    extract::State,
    routing::{get, post, put},
};
use http::StatusCode;
use rusqlite::{Connection, Transaction};
use russh::keys::PublicKey;
use serde::{Deserialize, Serialize};

use super::{Commit, Cut, Ids, JsonBody};
use crate::{
    audit::Actor,
    error::ApiError,
    realm::Realm,
    state::AppState,
    store::{
        groups::{self, Group},
        invites::{self, NewInvite},
        keys::{self, KeyUpdate, NewKey, UserKey},
        users::{self, UserUpdate},
    },
};

#[derive(Serialize)]
struct User {
    #[serde(flatten)]
    user: users::User,
    group_ids: Vec<i64>,
}

#[derive(Deserialize)]
struct NewUser {
    username: String,
    display_name: String,
    group_ids: Vec<i64>,
    #[serde(deserialize_with = "Option::deserialize")] // a plain `Option` may be missing
    ends_at: Option<i64>,
}

#[derive(Deserialize)]
struct ChangedUser {
    #[serde(flatten)]
    user: UserUpdate,
    group_ids: Vec<i64>,
}

#[derive(Deserialize)]
struct PastedKey {
    name: String,
    is_admin: bool,
    public_key: String,
}

#[derive(Deserialize)]
struct NewInviteFor {
    is_admin: bool,
}

#[derive(Serialize)]
pub(super) struct InviteCreated {
    pub(super) invite: String,
    pub(super) expires_at: i64,
}

pub(super) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/users", get(list).post(create))
        .route("/users/{id}", put(update).delete(delete))
        .route("/users/{id}/keys", get(list_keys).post(add_key))
        .route(
            "/users/{id}/keys/{key_id}",
            put(update_key).delete(delete_key),
        )
        .route("/users/{id}/invites", post(invite))
}

impl User {
    fn new(user: users::User, groups: &[Group]) -> Self {
        let of_user = groups
            .iter()
            .filter(|group| group.user_ids.contains(&user.id));
        Self {
            group_ids: of_user.map(|group| group.id).collect(),
            user,
        }
    }

    fn read(conn: &Connection, id: i64) -> Result<Self, ApiError> {
        Ok(Self::new(users::get(conn, id)?, &groups::list(conn)?))
    }
}

/// The key, if it belongs to the user.
fn key_of(conn: &Connection, user_id: i64, key_id: i64) -> Result<UserKey, ApiError> {
    let key = keys::get(conn, key_id)?;
    if key.user_id == user_id {
        Ok(key)
    } else {
        Err(ApiError::NotFound)
    }
}

/// Refuses a key, or an invite for one, that a user of the realm cannot have.
fn allow_key(state: &AppState, is_admin: bool) -> Result<(), ApiError> {
    if state.realm == Realm::Service && !is_admin {
        return Err(ApiError::InvalidRequest(
            "A service admin has only admin keys.",
        ));
    }
    Ok(())
}

async fn list(State(state): State<Arc<AppState>>) -> Result<Json<Vec<User>>, ApiError> {
    let users = state.db.read(|conn| {
        let groups = groups::list(conn)?;
        let users = users::list(conn)?.into_iter();
        Ok::<_, ApiError>(users.map(|user| User::new(user, &groups)).collect())
    });
    users.await.map(Json)
}

async fn create(commit: Commit, JsonBody(new): JsonBody<NewUser>) -> Result<Json<User>, ApiError> {
    let state = Arc::clone(&commit.state);
    let write = move |t: &Transaction<'_>, now, actor: Actor<'_>| {
        let fields = (&*new.username, &*new.display_name, new.ends_at);
        let id = users::create(t, now, actor, fields, state.standing.load().max_users)?;
        groups::set_of_user(t, now, actor, id, &new.group_ids)?;
        Ok(id)
    };
    commit.save(write, User::read).await
}

async fn update(
    commit: Commit,
    Ids(id): Ids<i64>,
    JsonBody(changed): JsonBody<ChangedUser>,
) -> Result<Json<User>, ApiError> {
    let user = commit.run_and_cut(move |t, now, actor| {
        users::update(t, now, actor, id, &changed.user)?;
        groups::set_of_user(t, now, actor, id, &changed.group_ids)?;
        let user = User::read(t, id)?;
        let cut = if user.user.is_enabled_at(now) {
            Cut::Until(id)
        } else {
            Cut::User(id)
        };
        Ok((user, cut))
    });
    user.await.map(Json)
}

async fn delete(commit: Commit, Ids(id): Ids<i64>) -> Result<StatusCode, ApiError> {
    commit.delete(id, Cut::User(id), users::delete).await
}

async fn list_keys(
    State(state): State<Arc<AppState>>,
    Ids(id): Ids<i64>,
) -> Result<Json<Vec<UserKey>>, ApiError> {
    let keys = state.db.read(move |conn| {
        users::get(conn, id)?;
        Ok::<_, ApiError>(keys::list(conn, id)?)
    });
    keys.await.map(Json)
}

async fn add_key(
    commit: Commit,
    Ids(user_id): Ids<i64>,
    JsonBody(pasted): JsonBody<PastedKey>,
) -> Result<Json<UserKey>, ApiError> {
    allow_key(&commit.state, pasted.is_admin)?;
    let public_key = PublicKey::from_openssh(pasted.public_key.trim()).map_err(|_| {
        ApiError::InvalidRequest("The public key is not one line in OpenSSH format.")
    })?;
    let write = move |t: &Transaction<'_>, now, actor: Actor<'_>| {
        let new = NewKey {
            name: &pasted.name,
            public_key: &public_key,
            is_admin: pasted.is_admin,
        };
        keys::add(t, now, actor, user_id, &new)
    };
    commit.save(write, keys::get).await
}

async fn update_key(
    commit: Commit,
    Ids((user_id, key_id)): Ids<(i64, i64)>,
    JsonBody(changed): JsonBody<KeyUpdate>,
) -> Result<Json<UserKey>, ApiError> {
    allow_key(&commit.state, changed.is_admin)?;
    let key = commit.run_and_cut(move |t, now, actor| {
        let was_admin = key_of(t, user_id, key_id)?.is_admin;
        keys::update(t, now, actor, key_id, &changed)?;
        let cut = if was_admin == changed.is_admin {
            Cut::Nothing
        } else {
            Cut::Key(key_id)
        };
        Ok((keys::get(t, key_id)?, cut))
    });
    key.await.map(Json)
}

async fn delete_key(
    commit: Commit,
    Ids((user_id, key_id)): Ids<(i64, i64)>,
) -> Result<StatusCode, ApiError> {
    let deleted = commit.run_and_cut(move |t, now, actor| {
        key_of(t, user_id, key_id)?;
        keys::delete(t, now, actor, key_id)?;
        Ok((StatusCode::NO_CONTENT, Cut::Key(key_id)))
    });
    deleted.await
}

async fn invite(
    commit: Commit,
    Ids(user_id): Ids<i64>,
    JsonBody(NewInviteFor { is_admin }): JsonBody<NewInviteFor>,
) -> Result<Json<InviteCreated>, ApiError> {
    allow_key(&commit.state, is_admin)?;
    let state = Arc::clone(&commit.state);
    let invite = commit.run(move |t, now, actor| {
        let new = NewInvite {
            user_id,
            is_admin,
            tenant: &state.standing.load().slug,
            address: &state.shared.public_address.load(),
            host_fingerprint: state.shared.host_fingerprint,
        };
        let created = invites::create(t, now, actor, &new)?;
        Ok(InviteCreated {
            invite: created.invite.encode(),
            expires_at: created.expires_at.as_millisecond(),
        })
    });
    invite.await.map(Json)
}
