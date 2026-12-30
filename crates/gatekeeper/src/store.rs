//! SQL, one module per entity: functions over `&Connection` or `&Transaction`.
//!
//! A function that changes something takes the acting [`Actor`] and appends its audit entry itself.
//! After an error the caller must roll the transaction back, as `Db::write` does.

pub mod assignments;
pub mod audit;
mod column;
pub mod groups;
pub mod invites;
pub mod keys;
pub mod ledger;
pub mod mirror;
pub mod models;
pub mod monthly_use;
mod name;
pub mod policies;
pub mod prices;
pub mod providers;
pub mod seats;
mod secret;
pub mod settings;
pub mod tenants;
pub mod usage;
pub mod usage_report;
pub mod user_tokens;
pub mod users;

use jiff::Timestamp;
use rusqlite::{Connection, Params, Transaction};
use serde_json::{Map, Value};

use crate::{
    audit::{Actor, Event, Kind, Severity, append},
    error::ApiError,
};

/// A change for the audit log.
struct Change<'a> {
    /// `admin.changed` unless set otherwise.
    kind: Kind,
    severity: Severity,
    object: &'static str,
    /// Name of the changed object, if it has one.
    target: Option<&'a str>,
    /// The fields before; `null` when it was created.
    old: Value,
    /// The fields after; `null` when it was deleted.
    new: Value,
}

impl<'a> Change<'a> {
    const fn created(object: &'static str, target: &'a str, new: Value) -> Self {
        Self::edited(object, target, Value::Null, new)
    }

    const fn edited(object: &'static str, target: &'a str, old: Value, new: Value) -> Self {
        Self {
            kind: Kind::AdminChanged,
            severity: Severity::Info,
            object,
            target: Some(target),
            old,
            new,
        }
    }

    const fn deleted(object: &'static str, target: &'a str, old: Value) -> Self {
        Self::edited(object, target, old, Value::Null)
    }

    const fn warning_if(mut self, is_sensitive: bool) -> Self {
        self.severity = severity(is_sensitive);
        self
    }

    /// Appends the entry with only the fields that differ; none when all are equal.
    fn append(
        mut self,
        transaction: &Transaction<'_>,
        now: Timestamp,
        actor: Actor<'_>,
    ) -> Result<(), ApiError> {
        if let (Value::Object(old), Value::Object(new)) = (&mut self.old, &mut self.new) {
            // An equal field leaves both sides.
            new.retain(|field, value| old.get(field) != Some(value) || old.remove(field).is_none());
            if old.is_empty() && new.is_empty() {
                return Ok(());
            }
        }
        let event = Event {
            kind: self.kind,
            severity: self.severity,
            actor,
            target: self.target.map(Into::into),
            detail: Map::from_iter([
                ("object".to_owned(), self.object.into()),
                ("old".to_owned(), self.old),
                ("new".to_owned(), self.new),
            ]),
        };
        append(transaction, now, &event)?;
        Ok(())
    }
}

/// A warning for what gives out admin rights or a secret.
const fn severity(is_sensitive: bool) -> Severity {
    if is_sensitive {
        Severity::Warning
    } else {
        Severity::Info
    }
}

/// For a statement that changes no row when the name is taken.
const fn name_is_free(changed: usize) -> Result<(), ApiError> {
    if changed == 0 {
        Err(ApiError::NameTaken)
    } else {
        Ok(())
    }
}

/// The id of the row just inserted, unless there are more than `max` now. `what` names the quota.
fn new_id(
    transaction: &Transaction<'_>,
    count: fn(&Connection) -> rusqlite::Result<u32>,
    max: Option<u32>,
    what: &'static str,
) -> Result<i64, ApiError> {
    let id = transaction.last_insert_rowid();
    match max {
        Some(max) if count(transaction)? > max => Err(ApiError::QuotaReached(what)),
        _ => Ok(id),
    }
}

/// `NotFound` unless `query`, a `SELECT EXISTS` over one id, says the row is there.
fn must_exist(conn: &Connection, query: &'static str, id: i64) -> Result<(), ApiError> {
    let exists: bool = conn
        .prepare_cached(query)?
        .query_row([id], |row| row.get(0))?;
    if exists {
        Ok(())
    } else {
        Err(ApiError::NotFound)
    }
}

/// Runs `change` and refuses it when it takes the last admin key that can log in and whose user has
/// no end date.
fn keep_an_admin(
    transaction: &Transaction<'_>,
    change: &str,
    params: impl Params,
) -> Result<(), ApiError> {
    let has_admin = || {
        transaction
            .prepare_cached(
                "SELECT EXISTS (SELECT 1 FROM user_key JOIN user ON user.id = user_id \
                 WHERE is_admin AND enabled AND ends_at IS NULL)",
            )?
            .query_row([], |row| row.get::<_, bool>(0))
    };
    let had_admin = has_admin()?;
    transaction.prepare_cached(change)?.execute(params)?;
    if had_admin && !has_admin()? {
        return Err(ApiError::LastAdminKey);
    }
    Ok(())
}

/// What tests that need stored data share.
#[cfg(test)]
pub mod testing {
    use std::num::NonZeroU32;

    use gk_policy::{Block, BlockSettings, Edge, Policy, Target};
    use gk_proto::crypto;
    use rusqlite::Connection;
    use russh::keys::PublicKey;
    use uuid::Uuid;

    use super::{
        Actor, ApiError, Event, Map, Severity, Timestamp, Transaction, append,
        invites::{self, Created, NewInvite, Origin},
        keys::{self, NewKey},
        models::{self, ModelUpdate, ServedBy},
        policies,
        providers::{self, ApiKeyUpdate, EndpointUpdate, OnNewHost, TokenOptions},
        user_tokens::{self, NewToken},
        users::{self, UserUpdate},
    };
    use crate::{
        catalog::{Api, AuthStyle, Kind},
        db::{Db, Schema},
        seal::Cipher,
    };

    pub const NOW: Timestamp = Timestamp::constant(1_800_000_000, 0);

    pub const ADMIN: Actor<'_> = Actor {
        user_id: Some(77),
        username: Some("root"),
        key_fingerprint: Some("SHA512:x"),
        conn_id: Some(7),
        ip: None,
    };

    /// A new database of a tenant.
    pub fn open(dir: &tempfile::TempDir) -> Db {
        open_as(dir, Schema::Tenant)
    }

    /// A new database.
    pub fn open_as(dir: &tempfile::TempDir, schema: Schema) -> Db {
        let path = dir.path().join("db");
        Db::create(&path, schema, |_| Ok(())).expect("a new file");
        Db::open(&path).expect("opens")
    }

    /// A new public key.
    pub fn key() -> PublicKey {
        let key = crypto::generate_key().expect("the key type is compiled in");
        key.public_key().clone()
    }

    pub async fn add_user(db: &Db, username: &'static str) -> i64 {
        write(db, move |t| {
            users::create(t, NOW, ADMIN, (username, "", None), None)
        })
        .await
        .expect("a new user")
    }

    pub async fn add_key(
        db: &Db,
        user_id: i64,
        name: &str,
        (public_key, is_admin): (PublicKey, bool),
    ) -> Result<i64, ApiError> {
        let name = name.to_owned();
        write(db, move |t| {
            let key = NewKey {
                name: &name,
                public_key: &public_key,
                is_admin,
            };
            keys::add(t, NOW, ADMIN, user_id, &key)
        })
        .await
    }

    pub async fn set_access(
        db: &Db,
        user_id: i64,
        (enabled, ends_at): (bool, Option<i64>),
    ) -> Result<(), ApiError> {
        let update = UserUpdate {
            display_name: String::new(),
            enabled,
            ends_at,
        };
        write(db, move |t| users::update(t, NOW, ADMIN, user_id, &update)).await
    }

    /// An invite for bob, who is created when there is none.
    pub async fn invite(db: &Db, now: Timestamp, is_admin: bool) -> Result<Created, ApiError> {
        write(db, move |t| {
            let user_id = match users::by_username(t, "bob") {
                Ok(user) => user.id,
                Err(_) => users::create(t, now, ADMIN, ("bob", "", None), None)?,
            };
            let new = NewInvite {
                user_id,
                is_admin,
                origin: Origin {
                    tenant: "acme".to_owned(),
                    address: "gate.example:2222".parse().expect("valid"),
                    host_fingerprint: crypto::fingerprint(&key()),
                },
            };
            invites::create(t, now, ADMIN, new)
        })
        .await
    }

    pub async fn add_provider(db: &Db, name: &'static str) -> i64 {
        write(db, move |t| providers::create(t, NOW, ADMIN, name, None))
            .await
            .expect("a new provider")
    }

    /// An enabled vLLM server without an API key.
    pub fn endpoint(name: &'static str) -> EndpointUpdate<'static> {
        EndpointUpdate {
            name,
            kind: Kind::Vllm,
            base_url: "http://upstream/v1",
            api_key: ApiKeyUpdate::Keep,
            auth_style: AuthStyle::None,
            apis: Api::ALL.into_iter().collect(),
            priority: 0,
            weight: NonZeroU32::MIN,
            max_running: None,
            enabled: true,
        }
    }

    /// Sets the per-user token options of the provider, as a change for [`write`].
    pub fn token_options(
        provider_id: i64,
        per_user_token: bool,
        tokens_on_new_host: Option<OnNewHost>,
    ) -> impl FnOnce(&Transaction<'_>) -> Result<(), ApiError> + Send + 'static {
        let options = TokenOptions {
            per_user_token,
            tokens_on_new_host,
        };
        move |t| providers::set_token_options(t, NOW, ADMIN, provider_id, options)
    }

    /// Turns the per-user token switch of the provider on, with `choice` for new hosts.
    pub async fn require_tokens(db: &Db, provider_id: i64, choice: OnNewHost) {
        write(db, token_options(provider_id, true, Some(choice)))
            .await
            .expect("a valid choice");
    }

    pub async fn set_token(
        db: &Db,
        cipher: &Cipher,
        actor: Actor<'static>,
        (user_id, provider_id): (i64, i64),
        token: &'static str,
    ) -> Result<(), ApiError> {
        let cipher = cipher.clone();
        write(db, move |t| {
            let new = NewToken {
                user_id,
                provider_id,
                token,
            };
            user_tokens::set(t, NOW, actor, &cipher, &new)
        })
        .await
    }

    pub async fn add_endpoint(db: &Db, provider_id: i64, name: &'static str) -> i64 {
        add_endpoint_with(db, provider_id, endpoint(name)).await
    }

    pub async fn add_endpoint_with(
        db: &Db,
        provider_id: i64,
        update: EndpointUpdate<'static>,
    ) -> i64 {
        write(db, move |t| {
            providers::create_endpoint(t, NOW, ADMIN, provider_id, &update)
        })
        .await
        .expect("a new endpoint")
    }

    /// A published model that the endpoints know under the same name.
    pub fn model(public_name: &str, endpoint_ids: &[i64]) -> ModelUpdate {
        let served_by = |&endpoint_id| ServedBy {
            endpoint_id,
            upstream_name: public_name.to_owned(),
        };
        ModelUpdate {
            public_name: public_name.to_owned(),
            display_name: format!("{public_name} (shown)"),
            description: format!("About {public_name}."),
            published: true,
            endpoints: endpoint_ids.iter().map(served_by).collect(),
        }
    }

    pub async fn add_model(db: &Db, provider_id: i64, name: &str, endpoint_ids: &[i64]) -> i64 {
        let model = model(name, endpoint_ids);
        write(db, move |t| {
            models::create(t, NOW, ADMIN, provider_id, &model)
        })
        .await
        .expect("a new model")
    }

    /// Links name blocks by their position.
    pub fn policy(name: &str, targets: &[Target], links: &[(usize, usize)]) -> Policy {
        let blocks: Vec<Block> = targets
            .iter()
            .map(|&target| Block {
                id: Uuid::new_v4(),
                target,
                settings: BlockSettings::default(),
                x: 0.5,
                y: -1.5,
            })
            .collect();
        let edges = links.iter().map(|&(from, to)| Edge {
            from: blocks[from].id,
            to: blocks[to].id,
        });
        Policy {
            id: Uuid::nil(),
            name: name.to_owned(),
            timezone: "Europe/Berlin".to_owned(),
            enabled: true,
            sort: 0,
            version: 0,
            edges: edges.collect(),
            blocks,
        }
    }

    /// Gives the user every model of the provider.
    pub fn grant(user_id: i64, provider_id: i64) -> Policy {
        let targets = [Target::User { user_id }, Target::Provider { provider_id }];
        let mut policy = policy("all", &targets, &[(0, 1)]);
        policy.blocks[1].settings.all_models = true;
        policy
    }

    /// Returns the policy as stored.
    pub async fn add_policy(db: &Db, policy: Policy) -> Result<Policy, ApiError> {
        write(db, move |t| {
            let id = policies::create(t, NOW, ADMIN, policy)?;
            policies::get(t, id)
        })
        .await
    }

    /// An audit entry per time, in milliseconds.
    pub async fn add_entries(
        db: &Db,
        times: impl IntoIterator<Item = i64, IntoIter: Send> + Send + 'static,
    ) {
        write(db, move |t| {
            for ts in times {
                let event = Event {
                    kind: super::Kind::LoginAccepted,
                    severity: Severity::Info,
                    actor: ADMIN,
                    target: None,
                    detail: Map::new(),
                };
                append(t, Timestamp::from_millisecond(ts).expect("valid"), &event)?;
            }
            Ok(())
        })
        .await
        .expect("valid entries");
    }

    /// A request record per time, in milliseconds.
    pub async fn add_requests(
        db: &Db,
        times: impl IntoIterator<Item = i64, IntoIter: Send> + Send + 'static,
    ) {
        write(db, move |t| {
            for ts in times {
                t.execute(
                    "INSERT INTO usage (ts, user_id, username, key_id, model_id, model_name, \
                     provider_name, api, status, duration_ms, queued_ms, tok_in, tok_cache_read, \
                     tok_cache_write, tok_out, cost_nusd, estimated, conn_id, ip, user_agent, \
                     bytes_in, bytes_out, global) VALUES (?1, 1, 'bob', 2, 3, 'gpt', 'openai', \
                     'chat', 200, 5, 0, 10, 0, 0, 20, 30, 1, 7, '192.0.2.1', 'a\"b', 100, 200, 0)",
                    [ts],
                )?;
            }
            Ok(())
        })
        .await
        .expect("valid records");
    }

    /// The ids of an audited table, in order.
    pub async fn ids(db: &Db, table: &str) -> Vec<i64> {
        let query = format!("SELECT id FROM {table} ORDER BY id");
        let ids = db.read(move |conn| {
            conn.prepare(&query)?
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()
        });
        ids.await.expect("a valid query")
    }

    pub async fn write<T: Send + 'static>(
        db: &Db,
        f: impl FnOnce(&Transaction<'_>) -> Result<T, ApiError> + Send + 'static,
    ) -> Result<T, ApiError> {
        db.write(f).await
    }

    fn entries(conn: &Connection) -> rusqlite::Result<Vec<String>> {
        conn.prepare(
            "SELECT concat_ws(' ', severity, kind, coalesce(username, '-'), target, detail) \
             FROM audit_event ORDER BY id",
        )?
        .query_map([], |row| row.get(0))?
        .collect()
    }

    /// `<severity> <kind> <actor> <target> <detail>` of every audit entry, also of those still
    /// queued for the writer.
    pub async fn audit(db: &Db) -> Vec<String> {
        write(db, |t| Ok(entries(t)?)).await.expect("a valid query")
    }
}
