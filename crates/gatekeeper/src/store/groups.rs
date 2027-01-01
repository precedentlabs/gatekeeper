//! Groups of users.

use foldhash::HashSet;
use gk_policy::Target;
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension as _, Row, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::{Change, name, name_is_free, policies, users};
use crate::{audit::Actor, error::ApiError};

/// Of a request that names groups.
pub(super) const UNKNOWN: &str = "One of the groups does not exist.";
const UNKNOWN_USER: &str = "Each member must be an existing user.";

#[derive(Serialize)]
pub struct Group {
    pub id: i64,
    pub name: String,
    /// In ascending order.
    pub user_ids: Vec<i64>,
}

/// A new group.
#[derive(Deserialize)]
pub struct NewGroup {
    pub name: String,
    pub user_ids: Vec<i64>,
}

/// Changes to an existing group.
#[derive(Deserialize)]
pub struct GroupUpdate {
    pub name: String,
    pub add_user_ids: Vec<i64>,
    pub remove_user_ids: Vec<i64>,
}

impl Group {
    fn from_row(conn: &Connection, row: &Row<'_>) -> rusqlite::Result<Self> {
        let id = row.get(0)?;
        Ok(Self {
            id,
            name: row.get(1)?,
            user_ids: conn
                .prepare_cached(
                    "SELECT user_id FROM grp_member WHERE group_id = ?1 ORDER BY user_id",
                )?
                .query_map([id], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?,
        })
    }
}

/// Every group, oldest first.
pub fn list(conn: &Connection) -> rusqlite::Result<Vec<Group>> {
    conn.prepare_cached("SELECT id, name FROM grp ORDER BY id")?
        .query_map([], |row| Group::from_row(conn, row))?
        .collect()
}

pub fn get(conn: &Connection, id: i64) -> Result<Group, ApiError> {
    conn.prepare_cached("SELECT id, name FROM grp WHERE id = ?1")?
        .query_row([id], |row| Group::from_row(conn, row))
        .optional()?
        .ok_or(ApiError::NotFound)
}

/// Returns the id of the new group.
pub fn create(
    transaction: &Transaction<'_>,
    now: Timestamp,
    actor: Actor<'_>,
    group: &NewGroup,
) -> Result<i64, ApiError> {
    let name = name::valid(&group.name)?;
    name_is_free(
        transaction
            .prepare_cached("INSERT INTO grp (name) VALUES (?1) ON CONFLICT (name) DO NOTHING")?
            .execute([name])?,
    )?;
    let id = transaction.last_insert_rowid();
    for &user_id in &group.user_ids {
        if add_member(transaction, id, user_id)?.is_none() {
            return Err(ApiError::InvalidRequest("Each member must be named once."));
        }
    }
    let new = audited(transaction, id, name)?;
    Change::created("group", name, new).append(transaction, now, actor)?;
    Ok(id)
}

pub fn update(
    transaction: &Transaction<'_>,
    now: Timestamp,
    actor: Actor<'_>,
    id: i64,
    change: &GroupUpdate,
) -> Result<(), ApiError> {
    let old_name: String = transaction
        .prepare_cached("SELECT name FROM grp WHERE id = ?1")?
        .query_row([id], |row| row.get(0))
        .optional()?
        .ok_or(ApiError::NotFound)?;
    let name = name::valid(&change.name)?;
    let add: HashSet<i64> = change.add_user_ids.iter().copied().collect();
    if change
        .remove_user_ids
        .iter()
        .any(|user_id| add.contains(user_id))
    {
        return Err(ApiError::InvalidRequest(
            "A user cannot be both added and removed.",
        ));
    }
    name_is_free(
        transaction
            .prepare_cached("UPDATE OR IGNORE grp SET name = ?2 WHERE id = ?1")?
            .execute(params![id, name])?,
    )?;
    let mut added = Vec::new();
    for user_id in add {
        if let Some(username) = add_member(transaction, id, user_id)? {
            added.push(username);
        }
    }
    let mut find_user = transaction.prepare_cached("SELECT username FROM user WHERE id = ?1")?;
    let mut removed = Vec::new();
    for &user_id in &change.remove_user_ids {
        if set_member(transaction, id, user_id, false)? {
            let username: String = find_user.query_row([user_id], |row| row.get(0))?;
            removed.push(username);
        }
    }
    added.sort();
    removed.sort();
    let old = json!({ "name": old_name });
    let mut new = membership_fields(&added, &removed);
    new.insert("name".to_owned(), name.into());
    Change::edited("group", &old_name, old, Value::Object(new)).append(transaction, now, actor)
}

/// Deletes the group and its policy blocks.
pub fn delete(
    transaction: &Transaction<'_>,
    now: Timestamp,
    actor: Actor<'_>,
    id: i64,
) -> Result<(), ApiError> {
    let old = get(transaction, id)?;
    let old_fields = audited(transaction, id, &old.name)?;
    policies::raise_versions(transaction, Target::Group { group_id: id })?;
    transaction
        .prepare_cached("DELETE FROM grp WHERE id = ?1")?
        .execute([id])?;
    Change::deleted("group", &old.name, old_fields).append(transaction, now, actor)
}

/// Makes the user a member of exactly these groups. Each group that changes gets an audit entry.
pub fn set_of_user(
    transaction: &Transaction<'_>,
    now: Timestamp,
    actor: Actor<'_>,
    user_id: i64,
    group_ids: &[i64],
) -> Result<(), ApiError> {
    let username = users::get(transaction, user_id)?.username;
    let mut wanted: HashSet<i64> = group_ids.iter().copied().collect();
    // CROSS JOIN keeps this order, as grp_member has no index on user_id.
    let current: Vec<(i64, String)> = transaction
        .prepare_cached(
            "SELECT grp.id, grp.name FROM grp CROSS JOIN grp_member \
             WHERE grp_member.group_id = grp.id AND grp_member.user_id = ?1 ORDER BY grp.id",
        )?
        .query_map([user_id], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (id, name) in current {
        if wanted.remove(&id) {
            continue;
        }
        set_member(transaction, id, user_id, false)?;
        let new = Value::Object(membership_fields(&[], &[username.as_str()]));
        Change::edited("group", &name, json!({}), new).append(transaction, now, actor)?;
    }
    let mut to_add: Vec<i64> = wanted.into_iter().collect();
    to_add.sort_unstable();
    add_to_groups(transaction, now, actor, (user_id, &username), &to_add)
}

/// Adds the user to each of these groups. Each group that changes gets an audit entry.
pub fn add_to_groups(
    transaction: &Transaction<'_>,
    now: Timestamp,
    actor: Actor<'_>,
    (user_id, username): (i64, &str),
    group_ids: &[i64],
) -> Result<(), ApiError> {
    let mut find_group = transaction.prepare_cached("SELECT name FROM grp WHERE id = ?1")?;
    for &id in group_ids {
        let name: String = find_group
            .query_row([id], |row| row.get(0))
            .optional()?
            .ok_or(ApiError::InvalidRequest(UNKNOWN))?;
        if set_member(transaction, id, user_id, true)? {
            let new = Value::Object(membership_fields(&[username], &[]));
            Change::edited("group", &name, json!({}), new).append(transaction, now, actor)?;
        }
    }
    Ok(())
}

/// Adds an existing user to a group. Returns the username when the user was not yet a member.
fn add_member(
    transaction: &Transaction<'_>,
    group_id: i64,
    user_id: i64,
) -> Result<Option<String>, ApiError> {
    let username: String = transaction
        .prepare_cached("SELECT username FROM user WHERE id = ?1")?
        .query_row([user_id], |row| row.get(0))
        .optional()?
        .ok_or(ApiError::InvalidRequest(UNKNOWN_USER))?;
    Ok(set_member(transaction, group_id, user_id, true)?.then_some(username))
}

/// Returns whether the membership changed.
fn set_member(
    transaction: &Transaction<'_>,
    group_id: i64,
    user_id: i64,
    joins: bool,
) -> rusqlite::Result<bool> {
    let sql = if joins {
        "INSERT OR IGNORE INTO grp_member (group_id, user_id) VALUES (?1, ?2)"
    } else {
        "DELETE FROM grp_member WHERE group_id = ?1 AND user_id = ?2"
    };
    Ok(transaction
        .prepare_cached(sql)?
        .execute([group_id, user_id])?
        > 0)
}

fn membership_fields<S: AsRef<str>>(added: &[S], removed: &[S]) -> Map<String, Value> {
    let mut fields = Map::new();
    if !added.is_empty() {
        fields.insert(
            "members_added".to_owned(),
            added.iter().map(|s| Value::from(s.as_ref())).collect(),
        );
    }
    if !removed.is_empty() {
        fields.insert(
            "members_removed".to_owned(),
            removed.iter().map(|s| Value::from(s.as_ref())).collect(),
        );
    }
    fields
}

/// The fields of a group that the audit log shows, with its present members.
fn audited(conn: &Connection, id: i64, name: &str) -> rusqlite::Result<Value> {
    let members: Vec<String> = conn
        .prepare_cached(
            "SELECT username FROM grp_member JOIN user ON user.id = user_id \
             WHERE group_id = ?1 ORDER BY username",
        )?
        .query_map([id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(json!({ "name": name, "members": members }))
}

#[cfg(test)]
mod tests {
    use super::{
        super::testing::{ADMIN, NOW, add_user, audit, open, write},
        *,
    };
    use crate::db::Db;

    fn group(name: &str, user_ids: &[i64]) -> NewGroup {
        NewGroup {
            name: name.to_owned(),
            user_ids: user_ids.to_vec(),
        }
    }

    fn edit(name: &str, add_user_ids: &[i64], remove_user_ids: &[i64]) -> GroupUpdate {
        GroupUpdate {
            name: name.to_owned(),
            add_user_ids: add_user_ids.to_vec(),
            remove_user_ids: remove_user_ids.to_vec(),
        }
    }

    async fn add(db: &Db, new: NewGroup) -> Result<i64, ApiError> {
        write(db, move |t| create(t, NOW, ADMIN, &new)).await
    }

    async fn join(db: &Db, user_id: i64, group_ids: Vec<i64>) -> Result<(), ApiError> {
        write(db, move |t| set_of_user(t, NOW, ADMIN, user_id, &group_ids)).await
    }

    #[tokio::test]
    async fn each_change_is_audited_once() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = open(&dir);
        let [alice, bob, carol] = [
            add_user(&db, "alice").await,
            add_user(&db, "bob").await,
            add_user(&db, "carol").await,
        ];
        let team = add(&db, group("team", &[bob, alice])).await.expect("new");
        let batch = add(&db, group("batch", &[])).await.expect("new");
        // Adding a member again, removing a gone user, and duplicates are no error and audit once.
        for change in [
            edit("core", &[bob, bob, carol, carol], &[alice, alice, 99]),
            edit("core", &[bob, carol], &[alice]),
        ] {
            write(&db, move |t| update(t, NOW, ADMIN, team, &change))
                .await
                .expect("a valid change");
        }
        join(&db, bob, vec![batch, batch])
            .await
            .expect("both exist");
        let groups = db.read(list).await.expect("a valid query");
        let groups: Vec<_> = groups
            .iter()
            .map(|group| (group.id, group.name.as_str(), &group.user_ids[..]))
            .collect();
        assert_eq!(
            groups,
            [(team, "core", &[carol][..]), (batch, "batch", &[bob])]
        );
        write(&db, move |t| delete(t, NOW, ADMIN, batch))
            .await
            .expect("it exists");
        assert_eq!(
            audit(&db).await[3..],
            [
                r#"info admin.changed root team {"new":{"members":["alice","bob"],"name":"team"},"object":"group","old":null}"#,
                r#"info admin.changed root batch {"new":{"members":[],"name":"batch"},"object":"group","old":null}"#,
                r#"info admin.changed root team {"new":{"members_added":["carol"],"members_removed":["alice"],"name":"core"},"object":"group","old":{"name":"team"}}"#,
                r#"info admin.changed root core {"new":{"members_removed":["bob"]},"object":"group","old":{}}"#,
                r#"info admin.changed root batch {"new":{"members_added":["bob"]},"object":"group","old":{}}"#,
                r#"info admin.changed root batch {"new":null,"object":"group","old":{"members":["bob"],"name":"batch"}}"#,
            ]
        );
    }

    #[tokio::test]
    async fn refused_changes_change_nothing() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = open(&dir);
        let bob = add_user(&db, "bob").await;
        let team = add(&db, group("team", &[bob])).await.expect("new");
        add(&db, group("other", &[])).await.expect("new");
        let entries = audit(&db).await.len();
        for (case, id, change, code) in [
            ("name taken", team, edit("other", &[], &[]), "name_taken"),
            ("no name", team, edit(" ", &[], &[]), "invalid_request"),
            (
                "unknown user",
                team,
                edit("team", &[99], &[]),
                "invalid_request",
            ),
            (
                "added and removed",
                team,
                edit("team", &[bob], &[bob]),
                "invalid_request",
            ),
            ("unknown group", 99, edit("x", &[], &[]), "not_found"),
        ] {
            let result = write(&db, move |t| update(t, NOW, ADMIN, id, &change)).await;
            assert_eq!(result.expect_err(case).status_and_code().1, code, "{case}");
        }
        let taken = add(&db, group("team", &[])).await;
        assert!(matches!(taken, Err(ApiError::NameTaken)));
        for (case, bad) in [
            ("twice", group("new", &[bob, bob])),
            ("unknown user", group("new", &[99])),
        ] {
            let result = add(&db, bad).await;
            assert!(matches!(result, Err(ApiError::InvalidRequest(_))), "{case}");
        }
        let unknown = join(&db, bob, vec![99]).await;
        assert!(matches!(unknown, Err(ApiError::InvalidRequest(_))));
        let group = db.read(move |conn| get(conn, team)).await.expect("stays");
        assert_eq!(
            (group.name.as_str(), &group.user_ids[..]),
            ("team", &[bob][..])
        );
        assert_eq!(audit(&db).await.len(), entries);
    }
}
