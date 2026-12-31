//! Policies: whole graphs, each saved at once.

use foldhash::{HashMap, HashMapExt as _};
use gk_policy::{Block, Edge, GraphError, GraphRule, Policy, Target, validate};
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension as _, Row, Transaction, params};
use serde_json::{Map, Value};
use uuid::Uuid;

use super::{Change, column, models, name, name_is_free};
use crate::{audit::Actor, error::ApiError};

const COLUMNS: &str = "id, name, timezone, enabled, sort, version";
const LOAD_BLOCKS: &str = "SELECT id, kind, coalesce(user_id, group_id, provider_id, model_id), settings, x, y \
                           FROM policy_block WHERE policy_id = ?1 ORDER BY rowid";
const LOAD_EDGES: &str = "SELECT from_block, to_block FROM policy_edge WHERE policy_id = ?1";
const DELETE_BLOCKS: &str = "DELETE FROM policy_block WHERE policy_id = ?1";

/// Every policy, by `sort`, then name.
pub fn list(conn: &Connection) -> rusqlite::Result<Vec<Policy>> {
    conn.prepare_cached(&format!("SELECT {COLUMNS} FROM policy ORDER BY sort, name"))?
        .query_map([], |row| from_row(conn, row))?
        .collect()
}

pub fn get(conn: &Connection, id: Uuid) -> Result<Policy, ApiError> {
    conn.prepare_cached(&format!("SELECT {COLUMNS} FROM policy WHERE id = ?1"))?
        .query_row([id.to_string()], |row| from_row(conn, row))
        .optional()?
        .ok_or(ApiError::NotFound)
}

/// Stores a new policy. It gets a new id, which is returned, and version 1, whatever `policy` says.
pub fn create(
    transaction: &Transaction<'_>,
    now: Timestamp,
    actor: Actor<'_>,
    mut policy: Policy,
) -> Result<Uuid, ApiError> {
    policy.id = Uuid::new_v4();
    policy.version = 1;
    check(transaction, &mut policy)?;
    let insert = format!(
        "INSERT INTO policy ({COLUMNS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
         ON CONFLICT (name) DO NOTHING"
    );
    let new = write(transaction, &insert, &policy)?;
    Change::created("policy", &policy.name, new).append(transaction, now, actor)?;
    Ok(policy.id)
}

/// Runs `statement` for the policy's own row, which takes [`COLUMNS`], and stores the graph. Returns
/// the fields for the audit log.
fn write(
    transaction: &Transaction<'_>,
    statement: &str,
    policy: &Policy,
) -> Result<Value, ApiError> {
    let changed = transaction.prepare_cached(statement)?.execute(params![
        policy.id.to_string(),
        policy.name,
        policy.timezone,
        policy.enabled,
        policy.sort,
        policy.version
    ])?;
    name_is_free(changed)?;
    write_graph(transaction, policy)?;
    audited(transaction, policy)
}

/// Replaces the policy with this id. `policy.version` is the version that was edited; the stored
/// one gets the next.
pub fn update(
    transaction: &Transaction<'_>,
    now: Timestamp,
    actor: Actor<'_>,
    mut policy: Policy,
) -> Result<(), ApiError> {
    let old = get(transaction, policy.id)?;
    if policy.version != old.version {
        return Err(ApiError::PolicyChanged);
    }
    policy.version += 1;
    check(transaction, &mut policy)?;
    let old_fields = audited(transaction, &old)?;
    let new = write(
        transaction,
        "UPDATE OR IGNORE policy SET name = ?2, timezone = ?3, enabled = ?4, sort = ?5, \
         version = ?6 WHERE id = ?1",
        &policy,
    )?;
    Change::edited("policy", &old.name, old_fields, new).append(transaction, now, actor)
}

pub fn delete(
    transaction: &Transaction<'_>,
    now: Timestamp,
    actor: Actor<'_>,
    id: Uuid,
) -> Result<(), ApiError> {
    let old = get(transaction, id)?;
    let old_fields = audited(transaction, &old)?;
    transaction
        .prepare_cached("DELETE FROM policy WHERE id = ?1")?
        .execute([id.to_string()])?;
    Change::deleted("policy", &old.name, old_fields).append(transaction, now, actor)
}

/// Call it before deleting `target`: its blocks go with it, and an editor that still shows them
/// must not save them back.
pub(super) fn raise_versions(
    transaction: &Transaction<'_>,
    target: Target,
) -> rusqlite::Result<()> {
    let (kind, id) = parts(target);
    transaction
        .prepare_cached(
            "UPDATE policy SET version = version + 1 WHERE id IN (\
               SELECT policy_id FROM policy_block WHERE CASE ?1 \
                 WHEN 'user' THEN user_id = ?2 \
                 WHEN 'group' THEN group_id = ?2 \
                 WHEN 'model' THEN model_id = ?2 \
                 WHEN 'provider' THEN provider_id = ?2 \
                   OR model_id IN (SELECT id FROM model WHERE provider_id = ?2) \
               END)",
        )?
        .execute(params![kind, id])
        .map(drop)
}

fn from_row(conn: &Connection, row: &Row<'_>) -> rusqlite::Result<Policy> {
    let id = column::parse(row, 0, Uuid::parse_str)?;
    let blocks = conn
        .prepare_cached(LOAD_BLOCKS)?
        .query_map([id.to_string()], |row| {
            let target_id = row.get(2)?;
            Ok(Block {
                id: column::parse(row, 0, Uuid::parse_str)?,
                target: column::parse(row, 1, |kind| {
                    from_parts(kind, target_id).ok_or("an unknown kind of block")
                })?,
                settings: column::json(row, 3)?,
                x: row.get(4)?,
                y: row.get(5)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let edges = conn
        .prepare_cached(LOAD_EDGES)?
        .query_map([id.to_string()], |row| {
            Ok(Edge {
                from: column::parse(row, 0, Uuid::parse_str)?,
                to: column::parse(row, 1, Uuid::parse_str)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(Policy {
        id,
        name: row.get(1)?,
        timezone: row.get(2)?,
        enabled: row.get(3)?,
        sort: row.get(4)?,
        version: row.get(5)?,
        blocks,
        edges,
    })
}

/// Trims the name and checks everything against the stored users, groups, providers and models.
fn check(conn: &Connection, policy: &mut Policy) -> Result<(), ApiError> {
    policy.name = name::valid(&policy.name)?.to_owned();
    for block in &policy.blocks {
        if target_name(conn, block.target)?.is_none() {
            return Err(invalid(block, GraphRule::MissingTarget));
        }
    }
    validate(policy, &models::providers(conn)?).map_err(ApiError::InvalidPolicy)
}

/// Replaces blocks and links. The blocks keep their ids, by which the counters know them.
fn write_graph(transaction: &Transaction<'_>, policy: &Policy) -> Result<(), ApiError> {
    let policy_id = policy.id.to_string();
    // The links go with the blocks.
    transaction
        .prepare_cached(DELETE_BLOCKS)?
        .execute([&policy_id])?;
    let mut insert = transaction.prepare_cached(
        "INSERT INTO policy_block \
           (id, policy_id, kind, user_id, group_id, provider_id, model_id, settings, x, y) \
         VALUES (?1, ?2, ?3, iif(?3 = 'user', ?4, NULL), iif(?3 = 'group', ?4, NULL), \
                 iif(?3 = 'provider', ?4, NULL), iif(?3 = 'model', ?4, NULL), ?5, ?6, ?7) \
         ON CONFLICT (id) DO NOTHING",
    )?;
    for block in &policy.blocks {
        let (kind, id) = parts(block.target);
        let settings = serde_json::to_string(&block.settings).map_err(anyhow::Error::from)?;
        let is_new = insert.execute(params![
            block.id.to_string(),
            policy_id,
            kind,
            id,
            settings,
            block.x,
            block.y
        ])?;
        if is_new == 0 {
            // Another policy has it.
            return Err(invalid(block, GraphRule::RepeatedBlock));
        }
    }
    let mut insert = transaction.prepare_cached(
        "INSERT INTO policy_edge (policy_id, from_block, to_block) VALUES (?1, ?2, ?3)",
    )?;
    for edge in &policy.edges {
        insert.execute([&policy_id, &edge.from.to_string(), &edge.to.to_string()])?;
    }
    Ok(())
}

const fn invalid(block: &Block, rule: GraphRule) -> ApiError {
    ApiError::InvalidPolicy(GraphError {
        block: Some(block.id),
        rule,
    })
}

/// The kind as stored, and the id of what the block stands for.
const fn parts(target: Target) -> (&'static str, i64) {
    match target {
        Target::User { user_id } => ("user", user_id),
        Target::Group { group_id } => ("group", group_id),
        Target::Provider { provider_id } => ("provider", provider_id),
        Target::Model { model_id } => ("model", model_id),
    }
}

fn from_parts(kind: &str, id: i64) -> Option<Target> {
    Some(match kind {
        "user" => Target::User { user_id: id },
        "group" => Target::Group { group_id: id },
        "provider" => Target::Provider { provider_id: id },
        "model" => Target::Model { model_id: id },
        _ => return None,
    })
}

/// `None` if there is no such user, group, provider or model.
pub fn target_name(conn: &Connection, target: Target) -> rusqlite::Result<Option<String>> {
    let (kind, id) = parts(target);
    conn.prepare_cached(
        "SELECT CASE ?1 WHEN 'user' THEN (SELECT username FROM user WHERE id = ?2) \
                        WHEN 'group' THEN (SELECT name FROM grp WHERE id = ?2) \
                        WHEN 'provider' THEN (SELECT name FROM provider WHERE id = ?2) \
                        WHEN 'model' THEN (SELECT public_name FROM model WHERE id = ?2) END",
    )?
    .query_row(params![kind, id], |row| row.get(0))
}

/// The name of what the block stands for, as the audit log of its policy shows it; `None` once
/// the block is gone.
pub fn block_name(conn: &Connection, block: Uuid) -> rusqlite::Result<Option<String>> {
    let target = conn
        .prepare_cached(
            "SELECT kind, coalesce(user_id, group_id, provider_id, model_id) \
             FROM policy_block WHERE id = ?1",
        )?
        .query_row([block.to_string()], |row| {
            let id = row.get(1)?;
            column::parse(row, 0, |kind| {
                from_parts(kind, id).ok_or("an unknown kind of block")
            })
        })
        .optional()?;
    target.map_or(Ok(None), |target| target_name(conn, target))
}

/// What the audit log shows of a policy: every block and link is a field of its own, so an entry
/// has only those that changed. Where a block lies on the canvas is not shown.
fn audited(conn: &Connection, policy: &Policy) -> Result<Value, ApiError> {
    let mut fields = Map::from_iter([
        ("name".to_owned(), policy.name.as_str().into()),
        ("timezone".to_owned(), policy.timezone.as_str().into()),
        ("enabled".to_owned(), policy.enabled.into()),
        ("sort".to_owned(), policy.sort.into()),
    ]);
    let mut names = HashMap::with_capacity(policy.blocks.len());
    for block in &policy.blocks {
        let (kind, _) = parts(block.target);
        let name = target_name(conn, block.target)?.unwrap_or_default();
        let mut shown = serde_json::to_value(&block.settings).map_err(anyhow::Error::from)?;
        shown["kind"] = kind.into();
        shown["name"] = name.as_str().into();
        fields.insert(format!("block {}", block.id), shown);
        names.insert(block.id, name);
    }
    for Edge { from, to } in &policy.edges {
        let name = |id| names.get(id).map_or("", String::as_str);
        let shown = format!("{} -> {}", name(from), name(to));
        fields.insert(format!("link {from} {to}"), shown.into());
    }
    Ok(fields.into())
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use gk_policy::Limit;

    use super::{
        super::{
            groups::{self, GroupUpdate},
            providers,
            testing::{
                ADMIN, NOW, add_endpoint, add_model, add_policy, add_provider, add_user, audit,
                open, policy, write,
            },
            users,
        },
        *,
    };
    use crate::db::Db;

    type Edit<'a> = &'a dyn Fn(&mut Policy);
    type Delete = fn(&Transaction<'_>, i64) -> Result<(), ApiError>;

    /// One of each kind.
    struct Stored {
        user: Target,
        group: Target,
        provider: Target,
        model: Target,
    }

    async fn store(db: &Db, [user, group, provider, model]: [&'static str; 4]) -> Stored {
        let user_id = add_user(db, user).await;
        let new = GroupUpdate {
            name: group.to_owned(),
            user_ids: vec![],
        };
        let group_id = write(db, move |t| groups::create(t, NOW, ADMIN, &new)).await;
        let provider_id = add_provider(db, provider).await;
        let endpoint = add_endpoint(db, provider_id, "gpu").await;
        let model_id = add_model(db, provider_id, model, &[endpoint]).await;
        Stored {
            user: Target::User { user_id },
            group: Target::Group {
                group_id: group_id.expect("a new group"),
            },
            provider: Target::Provider { provider_id },
            model: Target::Model { model_id },
        }
    }

    async fn save(db: &Db, policy: Policy) -> Result<(), ApiError> {
        write(db, move |t| update(t, NOW, ADMIN, policy)).await
    }

    async fn stored(db: &Db, id: Uuid) -> Policy {
        let policy = db.read(move |conn| get(conn, id)).await;
        policy.unwrap_or_else(|error| panic!("{error:?}"))
    }

    #[tokio::test]
    async fn a_save_stores_the_whole_graph_and_audits_what_changed() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = open(&dir);
        let s = store(&db, ["alice", "team", "local", "qwen"]).await;
        let targets = [s.user, s.group, s.provider, s.model];
        let new = policy("work", &targets, &[(0, 2), (1, 2), (2, 3)]);
        let first = add_policy(&db, new.clone()).await.expect("valid");
        assert_eq!((first.version, &first.blocks), (1, &new.blocks));
        assert_eq!(first.edges.len(), 3);

        let mut edited = first.clone();
        edited.blocks[3].settings.rpm = NonZeroU32::new(20).map(Limit::Max);
        edited.blocks[0].x = 99.5;
        edited.edges.retain(|edge| edge.from != edited.blocks[1].id);
        save(&db, edited.clone()).await.expect("valid");
        edited.version = 2;
        assert_eq!(stored(&db, first.id).await, edited);

        let entries = audit(&db).await;
        let [.., created, changed] = &entries[..] else {
            panic!("{entries:?}")
        };
        let ids: Vec<Uuid> = first.blocks.iter().map(|block| block.id).collect();
        assert!(created.contains(r#""old":null"#), "{created}");
        for id in &ids {
            assert!(created.contains(&format!(r#""block {id}""#)), "{created}");
        }
        let block = |rpm: &str| {
            format!(
                r#""block {}":{{"all_models":false,"budget":null,"concurrency":null,"counting":"per_member","kind":"model","name":"qwen","qos":null,"rpm":{rpm},"tokens_in":null,"tokens_out":null,"windows":null}}"#,
                ids[3]
            )
        };
        assert_eq!(
            *changed,
            format!(
                r#"info admin.changed root work {{"new":{{{}}},"object":"policy","old":{{{},"link {} {}":"team -> local"}}}}"#,
                block("20"),
                block("null"),
                ids[1],
                ids[2]
            )
        );

        write(&db, move |t| delete(t, NOW, ADMIN, first.id))
            .await
            .expect("exists");
        assert_eq!(db.read(list).await.expect("a valid query").len(), 0);
        let last = audit(&db).await.pop().expect("an entry");
        assert!(last.contains(r#""new":null,"object":"policy""#), "{last}");
    }

    /// The `Debug` text of an error: given as it is, or a broken rule and the position of its block
    /// in `policy`.
    fn refusal(policy: &Policy, expected: Result<&str, (Option<usize>, GraphRule)>) -> String {
        match expected {
            Ok(text) => text.to_owned(),
            Err((at, rule)) => {
                let block = at.map(|at| policy.blocks[at].id);
                format!("{:?}", ApiError::InvalidPolicy(GraphError { block, rule }))
            }
        }
    }

    #[tokio::test]
    async fn refused_saves_change_nothing() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = open(&dir);
        let s = store(&db, ["alice", "team", "local", "qwen"]).await;
        let other = store(&db, ["bob", "staff", "openai", "gpt"]).await;
        let graph = policy("work", &[s.user, s.provider, s.model], &[(0, 1), (1, 2)]);
        let work = add_policy(&db, graph).await.expect("valid");
        let taken = policy("taken", &[s.group], &[]);
        let taken = add_policy(&db, taken).await.expect("valid");
        let entries = audit(&db).await.len();

        let missing = Target::Group { group_id: 99 };
        let cases: [(&str, Edit<'_>, _); 8] = [
            ("stale", &|p| p.version = 0, Ok("PolicyChanged")),
            ("future", &|p| p.version = 2, Ok("PolicyChanged")),
            ("no such policy", &|p| p.id = Uuid::nil(), Ok("NotFound")),
            (
                "name taken",
                &|p| "taken".clone_into(&mut p.name),
                Ok("NameTaken"),
            ),
            (
                "timezone",
                &|p| "Mars/Base".clone_into(&mut p.timezone),
                Err((None, GraphRule::Timezone)),
            ),
            (
                "unknown group",
                &|p| p.blocks[0].target = missing,
                Err((Some(0), GraphRule::MissingTarget)),
            ),
            (
                "model of another provider",
                &|p| p.blocks[2].target = other.model,
                Err((Some(2), GraphRule::ForeignModel)),
            ),
            (
                "same block twice",
                &|p| p.blocks[1].id = p.blocks[0].id,
                Err((Some(0), GraphRule::RepeatedBlock)),
            ),
        ];
        for (case, edit, expected) in cases {
            let mut edited = work.clone();
            edited.enabled = false;
            edit(&mut edited);
            let result = save(&db, edited).await.expect_err(case);
            assert_eq!(format!("{result:?}"), refusal(&work, expected), "{case}");
        }
        // A new policy is held to the same rules. `create` replaces id and version, so the first
        // three cases are for `update` alone.
        let fresh = policy("new", &[s.user, s.provider, s.model], &[(0, 1), (1, 2)]);
        for &(case, edit, expected) in &cases[3..] {
            let mut new = fresh.clone();
            edit(&mut new);
            let result = write(&db, move |t| create(t, NOW, ADMIN, new)).await;
            let result = result.expect_err(case);
            assert_eq!(
                format!("{result:?}"),
                refusal(&fresh, expected),
                "new: {case}"
            );
        }
        // A block of another policy is not taken over.
        let mut thief = work.clone();
        thief.edges.clear();
        thief.blocks[0].id = taken.blocks[0].id;
        let result = save(&db, thief).await.expect_err("another policy's block");
        let ApiError::InvalidPolicy(result) = result else {
            panic!("{result:?}")
        };
        assert_eq!(result.block, Some(taken.blocks[0].id));

        assert_eq!(stored(&db, work.id).await, work);
        assert_eq!(stored(&db, taken.id).await, taken);
        assert_eq!(db.read(list).await.expect("a valid query").len(), 2);
        assert_eq!(audit(&db).await.len(), entries);
    }

    /// Deletes the item of this kind that one policy each names. Returns the version of each policy
    /// and how many blocks and links it has left.
    async fn after_delete(kind: &str, delete: Delete) -> Vec<(i64, usize, usize)> {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = open(&dir);
        let s = store(&db, ["alice", "team", "local", "qwen"]).await;
        let other = store(&db, ["bob", "staff", "openai", "gpt"]).await;
        let targets = [s.user, s.group, s.provider, s.model].map(|target| (target, parts(target)));
        let mut ids = Vec::new();
        for (target, (name, _)) in targets {
            let new = policy(name, &[other.user, target, other.provider], &[(0, 2)]);
            ids.push(add_policy(&db, new).await.expect("valid").id);
        }
        let deleted = targets.iter().find(|(_, (name, _))| *name == kind);
        let &(_, (_, id)) = deleted.expect("one of the four");
        write(&db, move |t| delete(t, id)).await.expect(kind);
        let mut left = Vec::new();
        for id in ids {
            let policy = stored(&db, id).await;
            left.push((policy.version, policy.blocks.len(), policy.edges.len()));
        }
        left
    }

    #[tokio::test]
    async fn deleting_what_a_policy_names_makes_open_editors_stale() {
        const KEPT: (i64, usize, usize) = (1, 3, 1);
        const RAISED: (i64, usize, usize) = (2, 2, 1);
        // The policies name, in this order, the user, group, provider and model.
        let cases: [(&str, Delete, _); 4] = [
            (
                "user",
                |t, id| users::delete(t, NOW, ADMIN, id),
                [RAISED, KEPT, KEPT, KEPT],
            ),
            (
                "group",
                |t, id| groups::delete(t, NOW, ADMIN, id),
                [KEPT, RAISED, KEPT, KEPT],
            ),
            (
                // Its model goes with it.
                "provider",
                |t, id| providers::delete(t, NOW, ADMIN, id),
                [KEPT, KEPT, RAISED, RAISED],
            ),
            (
                "model",
                |t, id| models::delete(t, NOW, ADMIN, id),
                [KEPT, KEPT, KEPT, RAISED],
            ),
        ];
        for (kind, delete, expected) in cases {
            assert_eq!(after_delete(kind, delete).await, expected, "{kind}");
        }
    }

    fn query_plan(conn: &Connection, sql: &str) -> rusqlite::Result<String> {
        let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
        let details = stmt
            .query_map(["policy-id"], |row| row.get::<_, String>(3))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(details.join("\n"))
    }

    fn assert_plan(case: &str, expected: &[&str], plan: &str) {
        for step in expected {
            assert!(plan.contains(step), "{case} missing {step}: {plan}");
        }
        assert!(!plan.contains("SCAN"), "{case}: {plan}");
        assert!(!plan.contains("TEMP B-TREE"), "{case}: {plan}");
    }

    #[tokio::test]
    async fn policy_loads_use_policy_id_indexes() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = open(&dir);
        let cases: [(&str, &str, &[&str]); 3] = [
            (
                "load blocks",
                LOAD_BLOCKS,
                &["SEARCH policy_block USING INDEX policy_block_policy"],
            ),
            (
                "load edges",
                LOAD_EDGES,
                &["SEARCH policy_edge USING COVERING INDEX policy_edge_policy"],
            ),
            (
                "delete blocks",
                DELETE_BLOCKS,
                &[
                    "SEARCH policy_block USING COVERING INDEX policy_block_policy",
                    "SEARCH policy_edge USING INDEX policy_edge_to",
                ],
            ),
        ];
        let plans = db
            .read(move |conn| {
                cases
                    .into_iter()
                    .map(|(case, sql, expected)| Ok((case, expected, query_plan(conn, sql)?)))
                    .collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
            .expect("explain query plan");
        for (case, expected, plan) in plans {
            assert_plan(case, expected, &plan);
        }
    }
}
