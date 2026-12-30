//! User keys: who may log in, and as what.

use std::net::IpAddr;

use gk_proto::crypto;
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension as _, Row, Transaction, params};
use russh::keys::PublicKey;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{
    Change, keep_an_admin, name,
    users::{self, Barred, User},
};
use crate::{
    audit::{Actor, Kind},
    error::ApiError,
};

#[derive(Serialize)]
pub struct UserKey {
    pub id: i64,
    #[serde(skip)]
    pub user_id: i64,
    pub name: String,
    pub fingerprint: String,
    pub is_admin: bool,
    /// Unix milliseconds.
    pub created_at: i64,
    pub last_used_at: Option<i64>,
}

pub struct NewKey<'a> {
    pub name: &'a str,
    pub public_key: &'a PublicKey,
    pub is_admin: bool,
}

/// Everything about a key that can change.
#[derive(Deserialize)]
pub struct KeyUpdate {
    pub name: String,
    pub is_admin: bool,
}

/// What a login needs to know about a key.
pub struct KeyOwner {
    pub key_id: i64,
    pub is_admin: bool,
    pub user_id: i64,
    pub username: String,
    pub enabled: bool,
    /// The user's end date in Unix milliseconds.
    pub ends_at: Option<i64>,
}

impl KeyOwner {
    /// Why the user may not get in at `now`.
    pub fn barred(&self, now: Timestamp) -> Option<Barred> {
        users::barred(self.enabled, self.ends_at, now)
    }
}

impl UserKey {
    const COLUMNS: &str = "id, user_id, name, fingerprint, is_admin, created_at, last_used_at";

    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            user_id: row.get(1)?,
            name: row.get(2)?,
            fingerprint: row.get(3)?,
            is_admin: row.get(4)?,
            created_at: row.get(5)?,
            last_used_at: row.get(6)?,
        })
    }
}

/// The keys of a user, oldest first.
pub fn list(conn: &Connection, user_id: i64) -> rusqlite::Result<Vec<UserKey>> {
    conn.prepare_cached(&format!(
        "SELECT {} FROM user_key WHERE user_id = ?1 ORDER BY id",
        UserKey::COLUMNS
    ))?
    .query_map([user_id], UserKey::from_row)?
    .collect()
}

pub fn get(conn: &Connection, id: i64) -> Result<UserKey, ApiError> {
    conn.prepare_cached(&format!(
        "SELECT {} FROM user_key WHERE id = ?1",
        UserKey::COLUMNS
    ))?
    .query_row([id], UserKey::from_row)
    .optional()?
    .ok_or(ApiError::NotFound)
}

pub fn owner(conn: &Connection, fingerprint: &str) -> rusqlite::Result<Option<KeyOwner>> {
    conn.prepare_cached(
        "SELECT user_key.id, is_admin, user_id, username, enabled, ends_at \
         FROM user_key JOIN user ON user.id = user_id WHERE fingerprint = ?1",
    )?
    .query_row([fingerprint], |row| {
        Ok(KeyOwner {
            key_id: row.get(0)?,
            is_admin: row.get(1)?,
            user_id: row.get(2)?,
            username: row.get(3)?,
            enabled: row.get(4)?,
            ends_at: row.get(5)?,
        })
    })
    .optional()
}

/// Whether the key has logged in from `ip` since then.
pub fn was_used_from(
    conn: &Connection,
    fingerprint: &str,
    ip: IpAddr,
    since: Timestamp,
) -> rusqlite::Result<bool> {
    conn.prepare_cached(
        "SELECT EXISTS (SELECT 1 FROM audit_event \
         WHERE kind = ?1 AND key_fingerprint = ?2 AND ts >= ?3 AND ip = ?4)",
    )?
    .query_row(
        params![
            Kind::LoginAccepted.as_str(),
            fingerprint,
            since.as_millisecond(),
            ip.to_string()
        ],
        |row| row.get(0),
    )
}

/// Records a login. The audit log has its own entry for it.
pub fn set_last_used(
    transaction: &Transaction<'_>,
    id: i64,
    now: Timestamp,
) -> rusqlite::Result<()> {
    transaction
        .prepare_cached("UPDATE user_key SET last_used_at = ?2 WHERE id = ?1")?
        .execute(params![id, now.as_millisecond()])
        .map(drop)
}

/// Registers a key for a user and returns its id.
pub fn add(
    transaction: &Transaction<'_>,
    now: Timestamp,
    actor: Actor<'_>,
    user_id: i64,
    key: &NewKey<'_>,
) -> Result<i64, ApiError> {
    let user = users::get(transaction, user_id)?;
    let (id, name) = insert(transaction, now, user_id, key)?;
    Change::created("key", &target(&user, name), audited(name, key.is_admin))
        .warning_if(key.is_admin)
        .append(transaction, now, actor)?;
    Ok(id)
}

/// The row alone, for [`add`] and for a redeemed invite. Returns the id and the name as stored.
pub(super) fn insert<'a>(
    transaction: &Transaction<'_>,
    now: Timestamp,
    user_id: i64,
    key: &NewKey<'a>,
) -> Result<(i64, &'a str), ApiError> {
    let name = name::valid(key.name)?;
    if key.public_key.algorithm() != crypto::KEY_ALGORITHM {
        return Err(ApiError::UnsupportedKeyType);
    }
    let public_key = key.public_key.to_openssh().map_err(anyhow::Error::from)?;
    let is_new = transaction
        .prepare_cached(
            "INSERT INTO user_key (user_id, name, public_key, fingerprint, is_admin, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT (fingerprint) DO NOTHING",
        )?
        .execute(params![
            user_id,
            name,
            public_key,
            crypto::fingerprint(key.public_key).to_string(),
            key.is_admin,
            now.as_millisecond(),
        ])?;
    if is_new == 0 {
        return Err(ApiError::InvalidRequest("This key is already registered."));
    }
    Ok((transaction.last_insert_rowid(), name))
}

/// When `is_admin` changes, commit and then call `Conns::close_key`.
pub fn update(
    transaction: &Transaction<'_>,
    now: Timestamp,
    actor: Actor<'_>,
    id: i64,
    update: &KeyUpdate,
) -> Result<(), ApiError> {
    let old = get(transaction, id)?;
    let user = users::get(transaction, old.user_id)?;
    let is_admin = update.is_admin;
    let name = name::valid(&update.name)?;
    keep_an_admin(
        transaction,
        "UPDATE user_key SET name = ?2, is_admin = ?3 WHERE id = ?1",
        params![id, name, is_admin],
    )?;
    let old_fields = audited(&old.name, old.is_admin);
    let new = audited(name, is_admin);
    Change::edited("key", &target(&user, &old.name), old_fields, new)
        .warning_if(is_admin && !old.is_admin)
        .append(transaction, now, actor)
}

/// Commit, then call `Conns::close_key`.
pub fn delete(
    transaction: &Transaction<'_>,
    now: Timestamp,
    actor: Actor<'_>,
    id: i64,
) -> Result<(), ApiError> {
    let old = get(transaction, id)?;
    let user = users::get(transaction, old.user_id)?;
    keep_an_admin(transaction, "DELETE FROM user_key WHERE id = ?1", [id])?;
    let old_fields = audited(&old.name, old.is_admin);
    Change::deleted("key", &target(&user, &old.name), old_fields).append(transaction, now, actor)
}

/// Names a key in the audit log. Users pick the names of their keys, so one alone says little.
fn target(user: &User, name: &str) -> String {
    format!("{}/{name}", user.username)
}

/// The fields of a key that the audit log shows.
fn audited(name: &str, is_admin: bool) -> Value {
    json!({ "name": name, "is_admin": is_admin })
}

#[cfg(test)]
mod tests {
    use russh::keys::{Algorithm, PrivateKey};

    use super::{
        super::testing::{ADMIN, NOW, add_key, add_user, audit, key, open, set_access, write},
        *,
    };
    use crate::db::Db;

    async fn set(db: &Db, id: i64, name: &str, is_admin: bool) -> Result<(), ApiError> {
        let name = name.to_owned();
        write(db, move |t| {
            update(t, NOW, ADMIN, id, &KeyUpdate { name, is_admin })
        })
        .await
    }

    /// The end of 2099.
    const FAR: Option<i64> = Some(4_102_444_800_000);

    /// Every change that would take the admin key `first` of `alice` is refused.
    async fn the_key_of_alice_stays(
        db: &Db,
        (alice, first): (i64, i64),
        of_bob: (bool, Option<i64>),
    ) {
        let entries = audit(db).await.len();
        for (case, result) in [
            ("disabled", set_access(db, alice, (false, None)).await),
            ("an end date", set_access(db, alice, (true, FAR)).await),
            ("demoted", set(db, first, "first", false).await),
            (
                "deleted",
                write(db, move |t| delete(t, NOW, ADMIN, first)).await,
            ),
            (
                "owner deleted",
                write(db, move |t| users::delete(t, NOW, ADMIN, alice)).await,
            ),
        ] {
            assert!(
                matches!(result, Err(ApiError::LastAdminKey)),
                "{case}, bob {of_bob:?}"
            );
        }
        assert_eq!(audit(db).await.len(), entries);
    }

    #[tokio::test]
    async fn each_change_is_audited_once() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = open(&dir);
        let bob = add_user(&db, "bob").await;
        add_key(&db, bob, "desk", (key(), true))
            .await
            .expect("a new key");
        let laptop = add_key(&db, bob, " laptop ", (key(), false))
            .await
            .expect("a new key");
        set(&db, laptop, "laptop", true).await.expect("promotes");
        set(&db, laptop, "old", false).await.expect("demotes");
        write(&db, move |t| delete(t, NOW, ADMIN, laptop))
            .await
            .expect("deletes");
        assert_eq!(
            audit(&db).await[1..],
            [
                r#"warning admin.changed root bob/desk {"new":{"is_admin":true,"name":"desk"},"object":"key","old":null}"#,
                r#"info admin.changed root bob/laptop {"new":{"is_admin":false,"name":"laptop"},"object":"key","old":null}"#,
                r#"warning admin.changed root bob/laptop {"new":{"is_admin":true},"object":"key","old":{"is_admin":false}}"#,
                r#"info admin.changed root bob/laptop {"new":{"is_admin":false,"name":"old"},"object":"key","old":{"is_admin":true,"name":"laptop"}}"#,
                r#"info admin.changed root bob/old {"new":null,"object":"key","old":{"is_admin":false,"name":"old"}}"#,
            ]
        );
    }

    #[tokio::test]
    async fn the_last_admin_key_that_can_log_in_stays() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = open(&dir);
        let [alice, bob] = [add_user(&db, "alice").await, add_user(&db, "bob").await];
        // Before the first admin has joined there is nothing to protect.
        set_access(&db, bob, (false, None)).await.expect("allowed");
        set_access(&db, bob, (true, None)).await.expect("allowed");

        let first = add_key(&db, alice, "first", (key(), true))
            .await
            .expect("a new key");
        let second = add_key(&db, bob, "second", (key(), true))
            .await
            .expect("a new key");

        // Neither a disabled owner's admin key keeps the door open, nor one with an end date,
        // however far.
        for of_bob in [(false, None), (true, FAR)] {
            set_access(&db, bob, of_bob).await.expect("alice is left");
            the_key_of_alice_stays(&db, (alice, first), of_bob).await;
        }
        let first = db.read(move |conn| get(conn, first)).await;
        assert!(first.is_ok_and(|key| key.is_admin), "rolled back");

        // A disabled owner's admin key, or one with an end date, can go.
        write(&db, move |t| delete(t, NOW, ADMIN, second))
            .await
            .expect("alice is left");
    }

    #[tokio::test]
    async fn unusable_keys_are_refused() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = open(&dir);
        let bob = add_user(&db, "bob").await;
        let good = key();
        let weak = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).expect("supported");
        let weak = weak.public_key().clone();
        let longest = "\u{e9}".repeat(100);
        add_key(&db, bob, &longest, (good.clone(), false))
            .await
            .expect("a valid key");
        let entries = audit(&db).await.len();
        let other = key();
        let too_long = "x".repeat(101);
        for (case, user_id, name, key, code) in [
            ("weak", bob, "x", &weak, "unsupported_key_type"),
            ("known", bob, "x", &good, "invalid_request"),
            ("no user", 99, "x", &other, "not_found"),
            ("no name", bob, " ", &other, "invalid_request"),
            ("long name", bob, &too_long, &other, "invalid_request"),
            ("control", bob, "a\u{1b}b", &other, "invalid_request"),
            ("reordered", bob, "a\u{202e}b", &other, "invalid_request"),
        ] {
            let result = add_key(&db, user_id, name, (key.clone(), false)).await;
            let error = result.expect_err(case);
            assert_eq!(error.status_and_code().1, code, "{case}");
        }
        assert_eq!(audit(&db).await.len(), entries);
    }
}
