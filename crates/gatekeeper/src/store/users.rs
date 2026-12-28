//! Users.

use gk_proto::username;
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension as _, Row, Transaction, params};
use serde_json::{Value, json};

use super::{Change, keep_an_admin};
use crate::{
    audit::{Actor, Severity},
    error::ApiError,
};

/// The rule of [`username::is_valid`], for people.
pub const USERNAME_RULE: &str = "A username has 1 to 32 characters: a-z, 0-9, dot, hyphen and \
                                 underscore. The name join is reserved.";

pub struct User {
    pub id: i64,
    pub username: String,
    pub display_name: String,
    pub enabled: bool,
    /// Unix milliseconds.
    pub created_at: i64,
}

/// Everything about a user that can change.
pub struct UserUpdate {
    pub display_name: String,
    pub enabled: bool,
}

impl User {
    const COLUMNS: &str = "id, username, display_name, enabled, created_at";

    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            username: row.get(1)?,
            display_name: row.get(2)?,
            enabled: row.get(3)?,
            created_at: row.get(4)?,
        })
    }
}

/// Every user, by username.
pub fn list(conn: &Connection) -> rusqlite::Result<Vec<User>> {
    conn.prepare_cached(&format!(
        "SELECT {} FROM user ORDER BY username",
        User::COLUMNS
    ))?
    .query_map([], User::from_row)?
    .collect()
}

pub fn get(conn: &Connection, id: i64) -> Result<User, ApiError> {
    conn.prepare_cached(&format!("SELECT {} FROM user WHERE id = ?1", User::COLUMNS))?
        .query_row([id], User::from_row)
        .optional()?
        .ok_or(ApiError::NotFound)
}

pub fn by_username(conn: &Connection, username: &str) -> Result<User, ApiError> {
    conn.prepare_cached(&format!(
        "SELECT {} FROM user WHERE username = ?1",
        User::COLUMNS
    ))?
    .query_row([username], User::from_row)
    .optional()?
    .ok_or(ApiError::NotFound)
}

/// Creates an enabled user and returns its id.
pub fn create(
    transaction: &Transaction<'_>,
    now: Timestamp,
    actor: Actor<'_>,
    username: &str,
    display_name: &str,
) -> Result<i64, ApiError> {
    if !username::is_valid(username) {
        return Err(ApiError::InvalidRequest(USERNAME_RULE));
    }
    let is_new = transaction
        .prepare_cached(
            "INSERT INTO user (username, display_name, enabled, created_at) \
             VALUES (?1, ?2, 1, ?3) ON CONFLICT (username) DO NOTHING",
        )?
        .execute(params![username, display_name, now.as_millisecond()])?;
    if is_new == 0 {
        return Err(ApiError::NameTaken);
    }
    let id = transaction.last_insert_rowid();
    let change = Change {
        severity: Severity::Info,
        object: "user",
        target: username,
        old: Value::Null,
        new: audited(display_name, true),
    };
    change.append(transaction, now, actor)?;
    Ok(id)
}

/// After disabling a user, commit and then call `Conns::close_user`.
pub fn update(
    transaction: &Transaction<'_>,
    now: Timestamp,
    actor: Actor<'_>,
    id: i64,
    update: &UserUpdate,
) -> Result<(), ApiError> {
    let old = get(transaction, id)?;
    let UserUpdate {
        display_name,
        enabled,
    } = update;
    keep_an_admin(transaction, || {
        transaction
            .prepare_cached("UPDATE user SET display_name = ?2, enabled = ?3 WHERE id = ?1")?
            .execute(params![id, display_name, enabled])
    })?;
    let change = Change {
        severity: Severity::Info,
        object: "user",
        target: &old.username,
        old: audited(&old.display_name, old.enabled),
        new: audited(display_name, *enabled),
    };
    change.append(transaction, now, actor)?;
    Ok(())
}

/// Deletes the user with its keys and invites. Commit, then call `Conns::close_user`.
pub fn delete(
    transaction: &Transaction<'_>,
    now: Timestamp,
    actor: Actor<'_>,
    id: i64,
) -> Result<(), ApiError> {
    let old = get(transaction, id)?;
    keep_an_admin(transaction, || {
        transaction
            .prepare_cached("DELETE FROM user WHERE id = ?1")?
            .execute([id])
    })?;
    let change = Change {
        severity: Severity::Info,
        object: "user",
        target: &old.username,
        old: audited(&old.display_name, old.enabled),
        new: Value::Null,
    };
    change.append(transaction, now, actor)?;
    Ok(())
}

/// The fields of a user that the audit log shows.
fn audited(display_name: &str, enabled: bool) -> Value {
    json!({ "display_name": display_name, "enabled": enabled })
}

#[cfg(test)]
mod tests {
    use super::{
        super::testing::{ADMIN, NOW, audit, open, write},
        *,
    };

    fn change(display_name: &str, enabled: bool) -> UserUpdate {
        UserUpdate {
            display_name: display_name.to_owned(),
            enabled,
        }
    }

    #[tokio::test]
    async fn each_change_is_audited_once() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = open(&dir);
        let id = write(&db, |t| create(t, NOW, ADMIN, "bob", "Bob"))
            .await
            .expect("a new user");
        for (display_name, enabled) in [("Bob", false), ("Bob", false), ("Robert", true)] {
            let change = change(display_name, enabled);
            write(&db, move |t| update(t, NOW, ADMIN, id, &change))
                .await
                .expect("a valid change");
        }
        let users = db.read(list).await.expect("a valid query");
        let [user] = &users[..] else {
            panic!("{} users", users.len())
        };
        assert_eq!((user.id, user.enabled), (id, true));
        assert_eq!(user.display_name, "Robert");
        write(&db, move |t| delete(t, NOW, ADMIN, id))
            .await
            .expect("the user exists");
        assert_eq!(
            audit(&db).await,
            [
                r#"info admin.changed root bob {"new":{"display_name":"Bob","enabled":true},"object":"user","old":null}"#,
                r#"info admin.changed root bob {"new":{"enabled":false},"object":"user","old":{"enabled":true}}"#,
                r#"info admin.changed root bob {"new":{"display_name":"Robert","enabled":true},"object":"user","old":{"display_name":"Bob","enabled":false}}"#,
                r#"info admin.changed root bob {"new":null,"object":"user","old":{"display_name":"Robert","enabled":true}}"#,
            ]
        );
    }

    #[tokio::test]
    async fn refused_changes_leave_no_entry() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = open(&dir);
        write(&db, |t| create(t, NOW, ADMIN, "bob", ""))
            .await
            .expect("a new user");
        let taken = write(&db, |t| create(t, NOW, ADMIN, "bob", "")).await;
        assert!(matches!(taken, Err(ApiError::NameTaken)));
        let invalid = write(&db, |t| create(t, NOW, ADMIN, "Bob", "")).await;
        assert!(matches!(
            invalid,
            Err(ApiError::InvalidRequest(USERNAME_RULE))
        ));
        let updated = write(&db, |t| update(t, NOW, ADMIN, 99, &change("", true))).await;
        assert!(matches!(updated, Err(ApiError::NotFound)));
        let deleted = write(&db, |t| delete(t, NOW, ADMIN, 99)).await;
        assert!(matches!(deleted, Err(ApiError::NotFound)));
        assert_eq!(audit(&db).await.len(), 1);
    }
}
