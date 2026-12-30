//! Users.

use gk_policy::Target;
use gk_proto::username;
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension as _, Row, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Change, keep_an_admin, name, name_is_free, new_id, policies};
use crate::{audit::Actor, end_date, error::ApiError};

#[derive(Serialize)]
pub struct User {
    pub id: i64,
    pub username: String,
    pub display_name: String,
    pub enabled: bool,
    /// Unix milliseconds.
    pub created_at: i64,
    /// Unix milliseconds. From then on the user counts as disabled; `None` is no end.
    pub ends_at: Option<i64>,
}

/// Everything about a user that can change.
#[derive(Deserialize)]
pub struct UserUpdate {
    pub display_name: String,
    pub enabled: bool,
    #[serde(deserialize_with = "Option::deserialize")] // a plain `Option` may be missing
    pub ends_at: Option<i64>,
}

/// Why a user may not get in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Barred {
    Disabled,
    AccessEnded,
}

/// The one place that decides whether a user may get in and act at `now`: `None` if so.
pub fn barred(enabled: bool, ends_at: Option<i64>, now: Timestamp) -> Option<Barred> {
    if !enabled {
        Some(Barred::Disabled)
    } else if end_date::is_over(ends_at, now) {
        Some(Barred::AccessEnded)
    } else {
        None
    }
}

impl User {
    const COLUMNS: &str = "id, username, display_name, enabled, created_at, ends_at";

    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            username: row.get(1)?,
            display_name: row.get(2)?,
            enabled: row.get(3)?,
            created_at: row.get(4)?,
            ends_at: row.get(5)?,
        })
    }

    /// Whether the user is not [`barred`] at `now`.
    pub fn is_enabled_at(&self, now: Timestamp) -> bool {
        barred(self.enabled, self.ends_at, now).is_none()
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

pub fn count(conn: &Connection) -> rusqlite::Result<u32> {
    conn.prepare_cached("SELECT count(*) FROM user")?
        .query_row([], |row| row.get(0))
}

/// Creates an enabled user and returns its id. `max` is the tenant's quota.
pub fn create(
    transaction: &Transaction<'_>,
    now: Timestamp,
    actor: Actor<'_>,
    (username, display_name, ends_at): (&str, &str, Option<i64>),
    max: Option<u32>,
) -> Result<i64, ApiError> {
    if !username::is_valid(username) {
        return Err(ApiError::InvalidRequest(username::RULE));
    }
    let display_name = name::display(display_name)?;
    end_date::parse(ends_at)?;
    name_is_free(
        transaction
            .prepare_cached(
                "INSERT INTO user (username, display_name, enabled, created_at, ends_at) \
                 VALUES (?1, ?2, 1, ?3, ?4) ON CONFLICT (username) DO NOTHING",
            )?
            .execute(params![
                username,
                display_name,
                now.as_millisecond(),
                ends_at
            ])?,
    )?;
    let id = new_id(transaction, count, max, "users")?;
    Change::created("user", username, audited(display_name, true, ends_at)).append(
        transaction,
        now,
        actor,
    )?;
    Ok(id)
}

/// Commit, then call `Conns::close_user` when the user no longer [`User::is_enabled_at`], else
/// `Conns::set_end`.
pub fn update(
    transaction: &Transaction<'_>,
    now: Timestamp,
    actor: Actor<'_>,
    id: i64,
    update: &UserUpdate,
) -> Result<(), ApiError> {
    let old = get(transaction, id)?;
    let &UserUpdate {
        ref display_name,
        enabled,
        ends_at,
    } = update;
    let display_name = name::display(display_name)?;
    end_date::parse(ends_at)?;
    keep_an_admin(
        transaction,
        "UPDATE user SET display_name = ?2, enabled = ?3, ends_at = ?4 WHERE id = ?1",
        params![id, display_name, enabled, ends_at],
    )?;
    let old_fields = audited(&old.display_name, old.enabled, old.ends_at);
    let new = audited(display_name, enabled, ends_at);
    Change::edited("user", &old.username, old_fields, new).append(transaction, now, actor)
}

/// Deletes the user with its keys, invites and policy blocks. Commit, then call
/// `Conns::close_user`.
pub fn delete(
    transaction: &Transaction<'_>,
    now: Timestamp,
    actor: Actor<'_>,
    id: i64,
) -> Result<(), ApiError> {
    let old = get(transaction, id)?;
    let old_fields = audited(&old.display_name, old.enabled, old.ends_at);
    policies::raise_versions(transaction, Target::User { user_id: id })?;
    keep_an_admin(transaction, "DELETE FROM user WHERE id = ?1", [id])?;
    Change::deleted("user", &old.username, old_fields).append(transaction, now, actor)
}

/// The fields of a user that the audit log shows.
fn audited(display_name: &str, enabled: bool, ends_at: Option<i64>) -> Value {
    json!({ "display_name": display_name, "enabled": enabled, "ends_at": ends_at })
}

#[cfg(test)]
mod tests {
    use super::{
        super::testing::{ADMIN, NOW, audit, open, write},
        *,
    };

    fn change(display_name: &str, enabled: bool, ends_at: Option<i64>) -> UserUpdate {
        UserUpdate {
            display_name: display_name.to_owned(),
            enabled,
            ends_at,
        }
    }

    #[tokio::test]
    async fn each_change_is_audited_once() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = open(&dir);
        let id = write(&db, |t| {
            create(t, NOW, ADMIN, ("bob", "Bob", Some(5)), None)
        })
        .await
        .expect("a new user");
        for (display_name, enabled, ends_at) in [
            ("Bob", false, Some(5)),
            ("Bob", false, Some(5)),
            ("Robert", true, None),
        ] {
            let change = change(display_name, enabled, ends_at);
            write(&db, move |t| update(t, NOW, ADMIN, id, &change))
                .await
                .expect("a valid change");
        }
        let users = db.read(list).await.expect("a valid query");
        let [user] = &users[..] else {
            panic!("{} users", users.len())
        };
        assert_eq!((user.id, user.enabled, user.ends_at), (id, true, None));
        assert_eq!(user.display_name, "Robert");
        write(&db, move |t| delete(t, NOW, ADMIN, id))
            .await
            .expect("the user exists");
        assert_eq!(
            audit(&db).await,
            [
                r#"info admin.changed root bob {"new":{"display_name":"Bob","enabled":true,"ends_at":5},"object":"user","old":null}"#,
                r#"info admin.changed root bob {"new":{"enabled":false},"object":"user","old":{"enabled":true}}"#,
                r#"info admin.changed root bob {"new":{"display_name":"Robert","enabled":true,"ends_at":null},"object":"user","old":{"display_name":"Bob","enabled":false,"ends_at":5}}"#,
                r#"info admin.changed root bob {"new":null,"object":"user","old":{"display_name":"Robert","enabled":true,"ends_at":null}}"#,
            ]
        );
    }

    #[tokio::test]
    async fn refused_changes_leave_no_entry() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = open(&dir);
        write(&db, |t| create(t, NOW, ADMIN, ("bob", "", None), None))
            .await
            .expect("a new user");
        let taken = write(&db, |t| create(t, NOW, ADMIN, ("bob", "", None), None)).await;
        assert!(matches!(taken, Err(ApiError::NameTaken)));
        let invalid = write(&db, |t| create(t, NOW, ADMIN, ("Bob", "", None), None)).await;
        assert!(matches!(
            invalid,
            Err(ApiError::InvalidRequest(username::RULE))
        ));
        let never = ("eve", "", Some(i64::MAX));
        let no_time = write(&db, move |t| create(t, NOW, ADMIN, never, None)).await;
        assert!(matches!(no_time, Err(ApiError::InvalidRequest(_))));
        let updated = write(&db, |t| update(t, NOW, ADMIN, 99, &change("", true, None))).await;
        assert!(matches!(updated, Err(ApiError::NotFound)));
        let deleted = write(&db, |t| delete(t, NOW, ADMIN, 99)).await;
        assert!(matches!(deleted, Err(ApiError::NotFound)));
        assert_eq!(audit(&db).await.len(), 1);
    }
}
