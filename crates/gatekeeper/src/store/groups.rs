//! Groups of users.

use foldhash::HashSet;
use gk_policy::Target;
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension as _, Row, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Change, name, name_is_free, policies, users};
use crate::{audit::Actor, error::ApiError};

/// Of a request that names groups.
pub(super) const UNKNOWN: &str = "One of the groups does not exist.";

#[derive(Serialize)]
pub struct Group {
    pub id: i64,
    pub name: String,
    /// In ascending order.
    pub user_ids: Vec<i64>,
}

/// Everything about a group that can change.
#[derive(Deserialize)]
pub struct GroupUpdate {
    pub name: String,
    pub user_ids: Vec<i64>,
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
    group: &GroupUpdate,
) -> Result<i64, ApiError> {
    let name = name::valid(&group.name)?;
    name_is_free(
        transaction
            .prepare_cached("INSERT INTO grp (name) VALUES (?1) ON CONFLICT (name) DO NOTHING")?
            .execute([name])?,
    )?;
    let id = transaction.last_insert_rowid();
    set_members(transaction, id, &group.user_ids)?;
    let new = audited(transaction, id, name)?;
    Change::created("group", name, new).append(transaction, now, actor)?;
    Ok(id)
}

pub fn update(
    transaction: &Transaction<'_>,
    now: Timestamp,
    actor: Actor<'_>,
    id: i64,
    update: &GroupUpdate,
) -> Result<(), ApiError> {
    let old = get(transaction, id)?;
    let name = name::valid(&update.name)?;
    let old_fields = audited(transaction, id, &old.name)?;
    name_is_free(
        transaction
            .prepare_cached("UPDATE OR IGNORE grp SET name = ?2 WHERE id = ?1")?
            .execute(params![id, name])?,
    )?;
    set_members(transaction, id, &update.user_ids)?;
    let new = audited(transaction, id, name)?;
    Change::edited("group", &old.name, old_fields, new).append(transaction, now, actor)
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
    users::get(transaction, user_id)?;
    let mut wanted: HashSet<i64> = group_ids.iter().copied().collect();
    for Group { id, name, user_ids } in list(transaction)? {
        let joins = wanted.remove(&id);
        if joins == user_ids.contains(&user_id) {
            continue;
        }
        let old = audited(transaction, id, &name)?;
        let sql = if joins {
            "INSERT INTO grp_member (group_id, user_id) VALUES (?1, ?2)"
        } else {
            "DELETE FROM grp_member WHERE group_id = ?1 AND user_id = ?2"
        };
        transaction.prepare_cached(sql)?.execute([id, user_id])?;
        let new = audited(transaction, id, &name)?;
        Change::edited("group", &name, old, new).append(transaction, now, actor)?;
    }
    if wanted.is_empty() {
        Ok(())
    } else {
        Err(ApiError::InvalidRequest(UNKNOWN))
    }
}

fn set_members(transaction: &Transaction<'_>, id: i64, user_ids: &[i64]) -> Result<(), ApiError> {
    transaction
        .prepare_cached("DELETE FROM grp_member WHERE group_id = ?1")?
        .execute([id])?;
    let mut insert = transaction.prepare_cached(
        "INSERT OR IGNORE INTO grp_member (group_id, user_id) SELECT ?1, id FROM user WHERE id = ?2",
    )?;
    for &user_id in user_ids {
        if insert.execute([id, user_id])? == 0 {
            return Err(ApiError::InvalidRequest(
                "Each member must be an existing user, named once.",
            ));
        }
    }
    Ok(())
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

    fn group(name: &str, user_ids: &[i64]) -> GroupUpdate {
        GroupUpdate {
            name: name.to_owned(),
            user_ids: user_ids.to_vec(),
        }
    }

    async fn add(db: &Db, new: GroupUpdate) -> Result<i64, ApiError> {
        write(db, move |t| create(t, NOW, ADMIN, &new)).await
    }

    async fn join(db: &Db, user_id: i64, group_ids: Vec<i64>) -> Result<(), ApiError> {
        write(db, move |t| set_of_user(t, NOW, ADMIN, user_id, &group_ids)).await
    }

    #[tokio::test]
    async fn each_change_is_audited_once() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = open(&dir);
        let [alice, bob] = [add_user(&db, "alice").await, add_user(&db, "bob").await];
        let team = add(&db, group("team", &[bob, alice])).await.expect("new");
        let batch = add(&db, group("batch", &[])).await.expect("new");
        for members in [&[bob][..], &[bob]] {
            let change = group("core", members);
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
        assert_eq!(groups, [(team, "core", &[][..]), (batch, "batch", &[bob])]);
        write(&db, move |t| delete(t, NOW, ADMIN, batch))
            .await
            .expect("it exists");
        assert_eq!(
            audit(&db).await[2..],
            [
                r#"info admin.changed root team {"new":{"members":["alice","bob"],"name":"team"},"object":"group","old":null}"#,
                r#"info admin.changed root batch {"new":{"members":[],"name":"batch"},"object":"group","old":null}"#,
                r#"info admin.changed root team {"new":{"members":["bob"],"name":"core"},"object":"group","old":{"members":["alice","bob"],"name":"team"}}"#,
                r#"info admin.changed root core {"new":{"members":[]},"object":"group","old":{"members":["bob"]}}"#,
                r#"info admin.changed root batch {"new":{"members":["bob"]},"object":"group","old":{"members":[]}}"#,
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
            ("name taken", team, group("other", &[]), "name_taken"),
            ("no name", team, group(" ", &[]), "invalid_request"),
            (
                "unknown user",
                team,
                group("team", &[99]),
                "invalid_request",
            ),
            ("twice", team, group("team", &[bob, bob]), "invalid_request"),
            ("unknown group", 99, group("x", &[]), "not_found"),
        ] {
            let result = write(&db, move |t| update(t, NOW, ADMIN, id, &change)).await;
            assert_eq!(result.expect_err(case).status_and_code().1, code, "{case}");
        }
        let taken = add(&db, group("team", &[])).await;
        assert!(matches!(taken, Err(ApiError::NameTaken)));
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
