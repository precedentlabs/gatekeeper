//! Providers, their endpoints with sealed API keys, and the models discovered there.

use std::num::NonZeroU32;

use anyhow::Context as _;
use gk_policy::Target;
use jiff::Timestamp;
use reqwest::Url;
use rusqlite::{Connection, OptionalExtension as _, Row, Transaction, params, types::ValueRef};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Change, column, must_exist, name, name_is_free, new_id, policies, secret};
use crate::{
    audit::Actor,
    catalog::{self, ApiSet, AuthStyle, Credential, Kind},
    error::ApiError,
    seal::{Cipher, Owner},
};

/// Discovered models remembered per endpoint. Those not seen for longest go first.
const MAX_DISCOVERED: u16 = 2000;

const BASE_URL_RULE: &str = "A base URL starts with http:// or https:// and has no user name, \
                             password, query or fragment.";

const KEY_OF_ANOTHER_ADDRESS: &str = "The stored API key was entered for another scheme, host or \
                                      port. Enter it again or remove it.";

const UNOPENABLE_KEY: &str = "The stored API key cannot be opened. Enter it again.";

pub struct Provider {
    pub id: i64,
    pub name: String,
    /// Requests carry each user's own token instead of the endpoints' API keys.
    pub per_user_token: bool,
    /// `None` until the switch is first turned on; never changes after that.
    pub tokens_on_new_host: Option<OnNewHost>,
    pub endpoints: Vec<Endpoint>,
}

/// What an endpoint write that brings a new scheme, host and port does to the provider's user
/// tokens. Stored by name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnNewHost {
    Delete,
    /// They are sent there.
    Keep,
}

/// The per-user token switch and the choice for new hosts, as [`Provider`] has them.
#[derive(Clone, Copy, Serialize)]
pub struct TokenOptions {
    pub per_user_token: bool,
    pub tokens_on_new_host: Option<OnNewHost>,
}

/// An endpoint without its API key.
#[derive(Serialize)]
pub struct Endpoint {
    pub id: i64,
    pub provider_id: i64,
    pub name: String,
    pub kind: Kind,
    /// Without a slash at the end.
    pub base_url: String,
    pub has_api_key: bool,
    pub auth_style: AuthStyle,
    pub apis: ApiSet,
    /// 0 is tried first.
    pub priority: u32,
    pub weight: NonZeroU32,
    /// `None` is unlimited.
    pub max_running: Option<NonZeroU32>,
    pub enabled: bool,
    pub discovered: Vec<Discovered>,
}

#[derive(Serialize)]
pub struct Discovered {
    pub upstream_name: String,
    /// Unix milliseconds.
    pub last_seen: i64,
}

/// Everything about an endpoint that can change. May hold a secret, so it has no `Debug`.
pub struct EndpointUpdate<'a> {
    pub name: &'a str,
    pub kind: Kind,
    pub base_url: &'a str,
    pub api_key: ApiKeyUpdate<'a>,
    pub auth_style: AuthStyle,
    pub apis: ApiSet,
    pub priority: u32,
    pub weight: NonZeroU32,
    pub max_running: Option<NonZeroU32>,
    pub enabled: bool,
}

#[derive(Clone, Copy)]
pub enum ApiKeyUpdate<'a> {
    /// The stored key, if any, stays.
    Keep,
    Remove,
    Set {
        api_key: &'a str,
        cipher: &'a Cipher,
    },
}

impl Provider {
    const COLUMNS: &str = "id, name, per_user_token, tokens_on_new_host";

    fn from_row(conn: &Connection, row: &Row<'_>) -> rusqlite::Result<Self> {
        let id = row.get(0)?;
        Ok(Self {
            id,
            name: row.get(1)?,
            per_user_token: row.get(2)?,
            tokens_on_new_host: stored_choice(row, 3)?,
            endpoints: conn
                .prepare_cached(&format!(
                    "SELECT {} FROM endpoint WHERE provider_id = ?1 ORDER BY id",
                    Endpoint::COLUMNS
                ))?
                .query_map([id], |row| Endpoint::with_discovered(conn, row))?
                .collect::<rusqlite::Result<_>>()?,
        })
    }
}

impl Endpoint {
    const COLUMNS: &str = "id, provider_id, name, kind, base_url, api_key_enc, auth_style, apis, \
                           priority, weight, max_running, enabled";

    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            provider_id: row.get(1)?,
            name: row.get(2)?,
            kind: column::variant(row, 3)?,
            base_url: row.get(4)?,
            has_api_key: row.get::<_, Option<String>>(5)?.is_some(),
            auth_style: column::variant(row, 6)?,
            apis: column::json(row, 7)?,
            priority: row.get(8)?,
            weight: row.get(9)?,
            max_running: row.get(10)?,
            enabled: row.get(11)?,
            discovered: Vec::new(),
        })
    }

    fn with_discovered(conn: &Connection, row: &Row<'_>) -> rusqlite::Result<Self> {
        let mut endpoint = Self::from_row(row)?;
        endpoint.discovered = conn
            .prepare_cached(
                "SELECT upstream_name, last_seen FROM discovered_model \
                 WHERE endpoint_id = ?1 ORDER BY upstream_name",
            )?
            .query_map([endpoint.id], |row| {
                Ok(Discovered {
                    upstream_name: row.get(0)?,
                    last_seen: row.get(1)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(endpoint)
    }
}

/// Every own provider with its endpoints, oldest first.
pub fn list(conn: &Connection) -> rusqlite::Result<Vec<Provider>> {
    conn.prepare_cached(&format!(
        "SELECT {} FROM provider WHERE service_id IS NULL ORDER BY id",
        Provider::COLUMNS
    ))?
    .query_map([], |row| Provider::from_row(conn, row))?
    .collect()
}

/// `NotFound` also for the mirror of a global provider: a tenant changes none, and every change
/// begins here, at [`provider_name`] or at the options for user tokens.
pub fn get(conn: &Connection, id: i64) -> Result<Provider, ApiError> {
    conn.prepare_cached(&format!(
        "SELECT {} FROM provider WHERE id = ?1 AND service_id IS NULL",
        Provider::COLUMNS
    ))?
    .query_row([id], |row| Provider::from_row(conn, row))
    .optional()?
    .ok_or(ApiError::NotFound)
}

/// The name alone: [`get`] reads all endpoints of the provider and what was discovered there.
pub(super) fn provider_name(conn: &Connection, id: i64) -> Result<String, ApiError> {
    conn.prepare_cached("SELECT name FROM provider WHERE id = ?1 AND service_id IS NULL")?
        .query_row([id], |row| row.get(0))
        .optional()?
        .ok_or(ApiError::NotFound)
}

/// How many of the providers are the realm's own.
pub fn count(conn: &Connection) -> rusqlite::Result<u32> {
    conn.prepare_cached("SELECT count(*) FROM provider WHERE service_id IS NULL")?
        .query_row([], |row| row.get(0))
}

/// Returns the id of the new provider. `max` is the tenant's quota of own ones.
pub fn create(
    transaction: &Transaction<'_>,
    now: Timestamp,
    actor: Actor<'_>,
    name: &str,
    max: Option<u32>,
) -> Result<i64, ApiError> {
    let name = name::valid(name)?;
    name_is_free(
        transaction
            .prepare_cached(
                "INSERT INTO provider (name) VALUES (?1) \
                 ON CONFLICT (name) WHERE service_id IS NULL DO NOTHING",
            )?
            .execute([name])?,
    )?;
    let id = new_id(transaction, count, max, "own providers")?;
    Change::created("provider", name, json!({ "name": name })).append(transaction, now, actor)?;
    Ok(id)
}

pub fn update(
    transaction: &Transaction<'_>,
    now: Timestamp,
    actor: Actor<'_>,
    id: i64,
    name: &str,
) -> Result<(), ApiError> {
    let old = provider_name(transaction, id)?;
    let name = name::valid(name)?;
    name_is_free(
        transaction
            .prepare_cached("UPDATE OR IGNORE provider SET name = ?2 WHERE id = ?1")?
            .execute(params![id, name])?,
    )?;
    let new = json!({ "name": name });
    Change::edited("provider", &old, json!({ "name": old }), new).append(transaction, now, actor)
}

/// Turns the per-user token switch on or off. What happens on a new host is chosen when the switch
/// is first turned on and never changes after that, so turning it off keeps the choice.
pub fn set_token_options(
    transaction: &Transaction<'_>,
    now: Timestamp,
    actor: Actor<'_>,
    id: i64,
    new: TokenOptions,
) -> Result<(), ApiError> {
    let (name, old) = transaction
        .prepare_cached(
            "SELECT name, per_user_token, tokens_on_new_host FROM provider \
             WHERE id = ?1 AND service_id IS NULL",
        )?
        .query_row([id], |row| {
            let old = TokenOptions {
                per_user_token: row.get(1)?,
                tokens_on_new_host: stored_choice(row, 2)?,
            };
            Ok((row.get::<_, String>(0)?, old))
        })
        .optional()?
        .ok_or(ApiError::NotFound)?;
    match (
        old.tokens_on_new_host,
        new.per_user_token,
        new.tokens_on_new_host,
    ) {
        (Some(stored), _, chosen) if chosen != Some(stored) => Err(ApiError::InvalidRequest(
            "What happens to user tokens on a new host cannot be changed.",
        )),
        (None, true, None) => Err(ApiError::InvalidRequest(
            "Choose what happens to user tokens on a new host.",
        )),
        (None, false, Some(_)) => Err(ApiError::InvalidRequest(
            "This choice belongs to a provider that requires user tokens.",
        )),
        _ => Ok(()),
    }?;
    transaction
        .prepare_cached(
            "UPDATE provider SET per_user_token = ?2, tokens_on_new_host = ?3 WHERE id = ?1",
        )?
        .execute(params![
            id,
            new.per_user_token,
            json!(new.tokens_on_new_host).as_str()
        ])?;
    Change::edited("provider", &name, json!(old), json!(new)).append(transaction, now, actor)
}

/// Deletes the provider with its endpoints, models and policy blocks.
pub fn delete(
    transaction: &Transaction<'_>,
    now: Timestamp,
    actor: Actor<'_>,
    id: i64,
) -> Result<(), ApiError> {
    let old = get(transaction, id)?;
    let endpoints: Vec<&str> = old.endpoints.iter().map(|to| to.name.as_str()).collect();
    let models: Vec<String> = transaction
        .prepare_cached("SELECT public_name FROM model WHERE provider_id = ?1 ORDER BY id")?
        .query_map([id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    policies::raise_versions(transaction, Target::Provider { provider_id: id })?;
    transaction
        .prepare_cached("DELETE FROM provider WHERE id = ?1")?
        .execute([id])?;
    let old_fields = json!({ "name": old.name, "endpoints": endpoints, "models": models });
    Change::deleted("provider", &old.name, old_fields).append(transaction, now, actor)
}

pub fn endpoint(conn: &Connection, id: i64) -> Result<Endpoint, ApiError> {
    conn.prepare_cached(&format!(
        "SELECT {} FROM endpoint WHERE id = ?1",
        Endpoint::COLUMNS
    ))?
    .query_row([id], |row| Endpoint::with_discovered(conn, row))
    .optional()?
    .ok_or(ApiError::NotFound)
}

/// Every endpoint with its own API key, also of a provider that requires user tokens: for what the
/// server itself asks.
pub fn upstreams(conn: &Connection, cipher: &Cipher) -> rusqlite::Result<Vec<catalog::Endpoint>> {
    all_upstreams(conn, cipher, false)
}

/// Every endpoint as users' requests reach it: without its own API key when its provider requires
/// user tokens.
pub fn served(conn: &Connection, cipher: &Cipher) -> rusqlite::Result<Vec<catalog::Endpoint>> {
    all_upstreams(conn, cipher, true)
}

fn all_upstreams(
    conn: &Connection,
    cipher: &Cipher,
    for_users: bool,
) -> rusqlite::Result<Vec<catalog::Endpoint>> {
    let columns = Endpoint::COLUMNS;
    conn.prepare_cached(&format!(
        "SELECT {columns}, ?1 AND (SELECT per_user_token FROM provider \
         WHERE provider.id = provider_id) AS is_per_user FROM endpoint"
    ))?
    .query_map([for_users], |row| {
        Ok(upstream_from_row(row, cipher, row.get("is_per_user")?)?.0)
    })?
    .collect()
}

/// The endpoint with its credential, for an admin who asks about it: an API key that cannot be
/// opened is an error here.
pub fn upstream(
    conn: &Connection,
    cipher: &Cipher,
    id: i64,
) -> Result<catalog::Endpoint, ApiError> {
    let (endpoint, is_key_usable) = conn
        .prepare_cached(&format!(
            "SELECT {} FROM endpoint WHERE id = ?1",
            Endpoint::COLUMNS
        ))?
        .query_row([id], |row| upstream_from_row(row, cipher, false))
        .optional()?
        .ok_or(ApiError::NotFound)?;
    if is_key_usable {
        Ok(endpoint)
    } else {
        Err(ApiError::InvalidRequest(UNOPENABLE_KEY))
    }
}

/// Also returns whether the API key, if there is one, can be used. An endpoint whose key cannot be
/// opened, as after a change of `master.key`, is returned disabled: an error would keep every other
/// change from taking effect until an admin has entered the key again. With `is_per_user` the
/// endpoint gets user tokens: its key is not even opened and cannot disable it.
fn upstream_from_row(
    row: &Row<'_>,
    cipher: &Cipher,
    is_per_user: bool,
) -> rusqlite::Result<(catalog::Endpoint, bool)> {
    let endpoint = Endpoint::from_row(row)?;
    let style = endpoint.auth_style;
    let credential = match row.get::<_, Option<String>>(5)? {
        _ if is_per_user => Ok(Credential::PerUser(style)),
        None => Ok(Credential::None),
        Some(sealed) => cipher
            .open(Owner::Endpoint(endpoint.id), &sealed)
            .and_then(|key| catalog::credential(style, &key).context("the API key is not valid"))
            .map(|header| {
                header.map_or(Credential::None, |(name, value)| {
                    Credential::Shared(name, value)
                })
            }),
    };
    let is_usable = credential.is_ok();
    let credential = credential.unwrap_or_else(|error| {
        let error = format!("{error:#}");
        tracing::error!(endpoint = endpoint.id, error, "API key cannot be used");
        Credential::None
    });
    let upstream = catalog::Endpoint {
        id: endpoint.id,
        name: endpoint.name.into(),
        kind: endpoint.kind,
        base_url: column::parse(row, 4, Url::parse)?,
        credential,
        apis: endpoint.apis,
        priority: endpoint.priority.into(),
        weight: endpoint.weight.get(),
        max_running: endpoint.max_running,
        enabled: endpoint.enabled && is_usable,
    };
    Ok((upstream, is_usable))
}

/// Returns the id of the new endpoint.
pub fn create_endpoint(
    transaction: &Transaction<'_>,
    now: Timestamp,
    actor: Actor<'_>,
    provider_id: i64,
    endpoint: &EndpointUpdate<'_>,
) -> Result<i64, ApiError> {
    let provider = provider_name(transaction, provider_id)?;
    // The values follow in `write_endpoint`: sealing the API key needs the id.
    transaction
        .prepare_cached(
            "INSERT INTO endpoint (provider_id, name, kind, base_url, auth_style, apis, priority, \
             weight, enabled) VALUES (?1, '', '', '', '', '', 0, 0, 0)",
        )?
        .execute([provider_id])?;
    let id = transaction.last_insert_rowid();
    let written = write_endpoint(transaction, id, endpoint)?;
    let new = self::endpoint(transaction, id)?;
    let target = format!("{provider}/{}", new.name);
    Change::created("endpoint", &target, audited(&new, &written))
        .warning_if(written.is_sensitive())
        .append(transaction, now, actor)?;
    Ok(id)
}

/// A stored API key stays only while the scheme, host and port stay: nobody can read it, so nobody
/// may send it elsewhere either.
pub fn update_endpoint(
    transaction: &Transaction<'_>,
    now: Timestamp,
    actor: Actor<'_>,
    id: i64,
    update: &EndpointUpdate<'_>,
) -> Result<(), ApiError> {
    let old = endpoint(transaction, id)?;
    let provider = provider_name(transaction, old.provider_id)?;
    let written = write_endpoint(transaction, id, update)?;
    let new = endpoint(transaction, id)?;
    if old.has_api_key
        && matches!(update.api_key, ApiKeyUpdate::Keep)
        && origin(&old.base_url) != origin(&new.base_url)
    {
        return Err(ApiError::InvalidRequest(KEY_OF_ANOTHER_ADDRESS));
    }
    let target = format!("{provider}/{}", old.name);
    Change::edited(
        "endpoint",
        &target,
        audited(&old, &Written::default()),
        audited(&new, &written),
    )
    .warning_if(written.is_sensitive())
    .append(transaction, now, actor)
}

pub fn delete_endpoint(
    transaction: &Transaction<'_>,
    now: Timestamp,
    actor: Actor<'_>,
    id: i64,
) -> Result<(), ApiError> {
    let old = endpoint(transaction, id)?;
    let provider = provider_name(transaction, old.provider_id)?;
    transaction
        .prepare_cached("DELETE FROM endpoint WHERE id = ?1")?
        .execute([id])?;
    let target = format!("{provider}/{}", old.name);
    let old_fields = audited(&old, &Written::default());
    Change::deleted("endpoint", &target, old_fields).append(transaction, now, actor)
}

/// Adds the models that an endpoint lists; those it no longer lists stay. Names that nobody could
/// publish are left out.
pub fn save_discovered(
    transaction: &Transaction<'_>,
    now: Timestamp,
    endpoint_id: i64,
    upstream_names: &[String],
) -> Result<(), ApiError> {
    must_exist(
        transaction,
        "SELECT EXISTS (SELECT 1 FROM endpoint WHERE id = ?1)",
        endpoint_id,
    )?;
    let mut upsert = transaction.prepare_cached(
        "INSERT INTO discovered_model (endpoint_id, upstream_name, last_seen) \
         VALUES (?1, ?2, ?3) ON CONFLICT DO UPDATE SET last_seen = excluded.last_seen",
    )?;
    let names = upstream_names.iter().map(String::as_str);
    let names = names.filter(|&name| name::valid_model(name).is_ok_and(|valid| valid == name));
    for name in names.take(MAX_DISCOVERED.into()) {
        upsert.execute(params![endpoint_id, name, now.as_millisecond()])?;
    }
    transaction
        .prepare_cached(
            "DELETE FROM discovered_model WHERE endpoint_id = ?1 AND upstream_name IN \
             (SELECT upstream_name FROM discovered_model WHERE endpoint_id = ?1 \
              ORDER BY last_seen DESC, upstream_name LIMIT -1 OFFSET ?2)",
        )?
        .execute(params![endpoint_id, MAX_DISCOVERED])?;
    Ok(())
}

/// What an endpoint write did besides changing its fields.
#[derive(Default)]
struct Written {
    key_changed: bool,
    /// What a new host did to the provider's user tokens, if it has any.
    user_tokens: Option<&'static str>,
}

impl Written {
    /// Whether it gives out or moves a secret.
    const fn is_sensitive(&self) -> bool {
        self.key_changed || self.user_tokens.is_some()
    }
}

fn write_endpoint(
    transaction: &Transaction<'_>,
    id: i64,
    update: &EndpointUpdate<'_>,
) -> Result<Written, ApiError> {
    let name = name::valid(update.name)?;
    let base_url = valid_base_url(update.base_url)?;
    let user_tokens = apply_new_host(transaction, id, &base_url)?;
    name_is_free(
        transaction
            .prepare_cached(
                "UPDATE OR IGNORE endpoint SET name = ?2, kind = ?3, base_url = ?4, \
                 auth_style = ?5, apis = ?6, priority = ?7, weight = ?8, max_running = ?9, \
                 enabled = ?10 WHERE id = ?1",
            )?
            .execute(params![
                id,
                name,
                json!(update.kind).as_str(),
                base_url,
                json!(update.auth_style).as_str(),
                json!(update.apis).to_string(),
                update.priority,
                update.weight,
                update.max_running,
                update.enabled
            ])?,
    )?;
    let (sql, sealed) = match update.api_key {
        ApiKeyUpdate::Keep => {
            return Ok(Written {
                key_changed: false,
                user_tokens,
            });
        }
        ApiKeyUpdate::Remove => (
            "UPDATE endpoint SET api_key_enc = ?2 WHERE id = ?1 AND api_key_enc IS NOT NULL",
            None,
        ),
        ApiKeyUpdate::Set { api_key, cipher } => (
            "UPDATE endpoint SET api_key_enc = ?2 WHERE id = ?1",
            Some(cipher.seal(Owner::Endpoint(id), secret::valid(api_key)?)?),
        ),
    };
    let changed = transaction
        .prepare_cached(sql)?
        .execute(params![id, sealed])?;
    Ok(Written {
        key_changed: changed > 0,
        user_tokens,
    })
}

/// Runs before endpoint `id` is moved to `base_url`. When that brings a scheme, host and port that
/// no endpoint of the provider has, the provider's stored choice decides what happens to its user
/// tokens; returns what happened, if it has any. It depends on the choice, never on the switch:
/// tokens kept while the switch is off must not follow a move made meanwhile.
fn apply_new_host(
    transaction: &Transaction<'_>,
    id: i64,
    base_url: &str,
) -> Result<Option<&'static str>, ApiError> {
    let (provider_id, choice) = transaction
        .prepare_cached(
            "SELECT provider.id, tokens_on_new_host FROM endpoint \
             JOIN provider ON provider.id = provider_id WHERE endpoint.id = ?1",
        )?
        .query_row([id], |row| {
            Ok((row.get::<_, i64>(0)?, stored_choice(row, 1)?))
        })?;
    let new = origin(base_url);
    let mut known =
        transaction.prepare_cached("SELECT base_url FROM endpoint WHERE provider_id = ?1")?;
    for url in known.query_map([provider_id], |row| row.get::<_, String>(0))? {
        if origin(&url?) == new {
            return Ok(None);
        }
    }
    Ok(if choice == Some(OnNewHost::Keep) {
        let has_tokens: bool = transaction
            .prepare_cached("SELECT EXISTS (SELECT 1 FROM user_token WHERE provider_id = ?1)")?
            .query_row([provider_id], |row| row.get(0))?;
        has_tokens.then_some("sent to a new host")
    } else {
        let deleted = transaction
            .prepare_cached("DELETE FROM user_token WHERE provider_id = ?1")?
            .execute([provider_id])?;
        (deleted > 0).then_some("deleted")
    })
}

/// Scheme, host and port; none for text that is not a URL.
fn origin(url: &str) -> Option<impl Eq + use<>> {
    Url::parse(url).ok().map(|url| url.origin())
}

/// A nullable [`OnNewHost`] column.
fn stored_choice(row: &Row<'_>, column: usize) -> rusqlite::Result<Option<OnNewHost>> {
    match row.get_ref(column)? {
        ValueRef::Null => Ok(None),
        _ => column::variant(row, column).map(Some),
    }
}

/// The URL without a slash at the end.
fn valid_base_url(base_url: &str) -> Result<String, ApiError> {
    let url = Url::parse(base_url.trim()).ok().filter(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
    });
    let url = url.ok_or(ApiError::InvalidRequest(BASE_URL_RULE))?;
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

/// The fields of an endpoint that the audit log shows; of an API key only that it changed, and what
/// a new host did to user tokens.
fn audited(endpoint: &Endpoint, written: &Written) -> Value {
    let mut fields = json!({
        "name": endpoint.name,
        "kind": endpoint.kind,
        "base_url": endpoint.base_url,
        "auth_style": endpoint.auth_style,
        "apis": endpoint.apis,
        "priority": endpoint.priority,
        "weight": endpoint.weight,
        "max_running": endpoint.max_running,
        "enabled": endpoint.enabled,
    });
    if written.key_changed {
        fields["api_key"] = "changed".into();
    }
    if let Some(user_tokens) = written.user_tokens {
        fields["user_tokens"] = user_tokens.into();
    }
    fields
}

#[cfg(test)]
mod tests {
    use http::header::AUTHORIZATION;

    use super::{
        super::testing::{
            self, ADMIN, NOW, add_endpoint, add_endpoint_with, add_model, add_provider, add_user,
            audit, ids, open, require_tokens, set_token, token_options, write,
        },
        *,
    };
    use crate::{db::Db, server::testing::state, state::AppState};

    const SECRET: &str = "sk-very-secret";

    async fn set(
        state: &AppState,
        id: i64,
        change: impl FnOnce(&mut EndpointUpdate<'_>) + Send + 'static,
    ) -> Result<(), ApiError> {
        write(&state.db, move |t| {
            let mut update = testing::endpoint("gpu");
            change(&mut update);
            update_endpoint(t, NOW, ADMIN, id, &update)
        })
        .await
    }

    async fn set_key(state: &AppState, id: i64, api_key: &'static str) -> Result<(), ApiError> {
        let cipher = std::sync::Arc::clone(&state.cipher);
        write(&state.db, move |t| {
            let mut update = testing::endpoint("gpu");
            update.auth_style = AuthStyle::Bearer;
            update.api_key = ApiKeyUpdate::Set {
                api_key,
                cipher: &cipher,
            };
            update_endpoint(t, NOW, ADMIN, id, &update)
        })
        .await
    }

    /// Changes the base URL, with a bearer credential.
    async fn move_to(state: &AppState, id: i64, base_url: &'static str) -> Result<(), ApiError> {
        set(state, id, move |update| {
            update.base_url = base_url;
            update.auth_style = AuthStyle::Bearer;
        })
        .await
    }

    /// The credential that discovery sends, and whether the endpoint is used.
    async fn sent(state: &AppState, id: i64) -> (Option<String>, bool) {
        let cipher = std::sync::Arc::clone(&state.cipher);
        let all = state.db.read(move |conn| upstreams(conn, &cipher)).await;
        let mut all = all.expect("a valid query").into_iter();
        let endpoint = all.find(|endpoint| endpoint.id == id).expect("stored");
        let credential = match endpoint.credential {
            Credential::None => None,
            Credential::Shared(name, value) => {
                assert_eq!(name, AUTHORIZATION);
                Some(value.to_str().expect("text").to_owned())
            }
            Credential::PerUser(_) => panic!("discovery has no user"),
        };
        (credential, endpoint.enabled)
    }

    #[tokio::test]
    async fn an_api_key_is_sealed_and_shown_nowhere() {
        let dir = tempfile::tempdir().expect("temp dir");
        let state = state(&dir);
        let db = &state.db;
        let local = add_provider(db, "local").await;
        let gpu = add_endpoint(db, local, "gpu").await;
        let other = add_endpoint(db, local, "other").await;
        set_key(&state, gpu, SECRET).await.expect("a valid key");
        let bearer = |update: &mut EndpointUpdate<'_>| {
            update.auth_style = AuthStyle::Bearer;
            update.priority = 3;
            update.weight = NonZeroU32::new(2).expect("positive");
            update.max_running = NonZeroU32::new(4);
        };
        set(&state, gpu, bearer).await.expect("keeps the key");
        let credential = Some(format!("Bearer {SECRET}"));
        assert_eq!(sent(&state, gpu).await, (credential, true));

        // The sealed text is of no use elsewhere, and does not break the rest.
        write(db, move |t| {
            t.execute(
                "UPDATE endpoint SET api_key_enc = (SELECT api_key_enc FROM endpoint WHERE id = ?1) \
                 WHERE id = ?2",
                [gpu, other],
            )?;
            Ok(())
        })
        .await
        .expect("a valid statement");
        assert_eq!(sent(&state, other).await, (None, false));
        // Whoever asks about it is told why.
        let cipher = std::sync::Arc::clone(&state.cipher);
        let asked = db.read(move |conn| upstream(conn, &cipher, other)).await;
        assert!(matches!(
            asked,
            Err(ApiError::InvalidRequest(UNOPENABLE_KEY))
        ));

        for file in ["tenant.db", "tenant.db-wal", "tenant.db-shm"] {
            let path = state.shared.config.data_dir.join("tenants/1").join(file);
            let bytes = tokio::fs::read(&path).await.expect(file);
            let is_plain = bytes
                .windows(SECRET.len())
                .any(|at| at == SECRET.as_bytes());
            assert!(!is_plain, "{file}");
        }

        for _ in 0..2 {
            let removed = set(&state, gpu, |update| update.api_key = ApiKeyUpdate::Remove);
            removed.await.expect("a valid change");
        }
        let stored = db.read(move |conn| endpoint(conn, gpu)).await;
        assert!(stored.is_ok_and(|endpoint| !endpoint.has_api_key));
        assert_eq!(
            audit(db).await[3..],
            [
                r#"warning admin.changed root local/gpu {"new":{"api_key":"changed","auth_style":"bearer"},"object":"endpoint","old":{"auth_style":"none"}}"#,
                r#"info admin.changed root local/gpu {"new":{"max_running":4,"priority":3,"weight":2},"object":"endpoint","old":{"max_running":null,"priority":0,"weight":1}}"#,
                r#"warning admin.changed root local/gpu {"new":{"api_key":"changed","auth_style":"none","max_running":null,"priority":0,"weight":1},"object":"endpoint","old":{"auth_style":"bearer","max_running":4,"priority":3,"weight":2}}"#,
            ]
        );
    }

    #[tokio::test]
    async fn a_stored_key_is_kept_only_for_the_same_scheme_host_and_port() {
        let dir = tempfile::tempdir().expect("temp dir");
        let state = state(&dir);
        let db = &state.db;
        let local = add_provider(db, "local").await;
        let gpu = add_endpoint(db, local, "gpu").await;
        move_to(&state, gpu, "http://elsewhere/v1")
            .await
            .expect("there is no key yet");
        set_key(&state, gpu, SECRET).await.expect("a valid key");
        let entries = audit(db).await.len();
        for moved in [
            "https://upstream/v1",
            "http://other/v1",
            "http://upstream:81/v1",
        ] {
            let result = move_to(&state, gpu, moved).await;
            assert!(
                matches!(
                    result,
                    Err(ApiError::InvalidRequest(KEY_OF_ANOTHER_ADDRESS))
                ),
                "{moved}"
            );
        }
        assert_eq!(audit(db).await.len(), entries);
        let stored = db.read(move |conn| endpoint(conn, gpu)).await;
        assert!(stored.is_ok_and(|endpoint| endpoint.base_url == "http://upstream/v1"));

        move_to(&state, gpu, "HTTP://Upstream:80/other/v2")
            .await
            .expect("only the path differs");
        let credential = Some(format!("Bearer {SECRET}"));
        assert_eq!(sent(&state, gpu).await, (credential, true));

        let cipher = std::sync::Arc::clone(&state.cipher);
        write(db, move |t| {
            let update = EndpointUpdate {
                base_url: "http://other/v1",
                api_key: ApiKeyUpdate::Set {
                    api_key: "sk-new",
                    cipher: &cipher,
                },
                ..testing::endpoint("gpu")
            };
            update_endpoint(t, NOW, ADMIN, gpu, &update)
        })
        .await
        .expect("the key is entered anew");
        set(&state, gpu, |update| {
            update.base_url = "http://third/v1";
            update.api_key = ApiKeyUpdate::Remove;
        })
        .await
        .expect("the key goes");
    }

    #[tokio::test]
    async fn each_change_is_audited_once() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = open(&dir);
        let local = add_provider(&db, " local ").await;
        let gpu = add_endpoint(&db, local, "gpu").await;
        let spare = add_endpoint(&db, local, "spare").await;
        add_model(&db, local, "qwen", &[gpu]).await;
        for name in ["own", "own"] {
            write(&db, move |t| update(t, NOW, ADMIN, local, name))
                .await
                .expect("a new name");
        }
        write(&db, move |t| delete_endpoint(t, NOW, ADMIN, spare))
            .await
            .expect("exists");
        write(&db, move |t| delete(t, NOW, ADMIN, local))
            .await
            .expect("exists");
        assert!(db.read(list).await.expect("a valid query").is_empty());
        let fields = r#""apis":["chat","completions","responses","messages","embeddings","rerank"],"auth_style":"none","base_url":"http://upstream/v1","enabled":true,"kind":"vllm","max_running":null"#;
        let entries = audit(&db).await;
        assert_eq!(
            entries[..2],
            [
                r#"info admin.changed root local {"new":{"name":"local"},"object":"provider","old":null}"#.to_owned(),
                format!(r#"info admin.changed root local/gpu {{"new":{{{fields},"name":"gpu","priority":0,"weight":1}},"object":"endpoint","old":null}}"#),
            ]
        );
        assert_eq!(
            entries[4..],
            [
                r#"info admin.changed root local {"new":{"name":"own"},"object":"provider","old":{"name":"local"}}"#.to_owned(),
                format!(r#"info admin.changed root own/spare {{"new":null,"object":"endpoint","old":{{{fields},"name":"spare","priority":0,"weight":1}}}}"#),
                r#"info admin.changed root own {"new":null,"object":"provider","old":{"endpoints":["gpu"],"models":["qwen"],"name":"own"}}"#.to_owned(),
            ]
        );
    }

    #[tokio::test]
    async fn refused_changes_change_nothing() {
        let dir = tempfile::tempdir().expect("temp dir");
        let state = state(&dir);
        let db = &state.db;
        let local = add_provider(db, "local").await;
        let other = add_provider(db, "other").await;
        let gpu = add_endpoint(db, local, "gpu").await;
        let spare = add_endpoint(db, local, "spare").await;
        let entries = audit(db).await.len();
        let twin = write(db, move |t| {
            create_endpoint(t, NOW, ADMIN, local, &testing::endpoint("gpu"))
        });
        assert!(matches!(twin.await, Err(ApiError::NameTaken)));
        // `set` names it "gpu".
        let renamed = set(&state, spare, |_| {}).await;
        assert!(matches!(renamed, Err(ApiError::NameTaken)));
        let gone = write(db, |t| save_discovered(t, NOW, 99, &[])).await;
        assert!(matches!(gone, Err(ApiError::NotFound)));
        for (case, name, code) in [
            ("taken", "other", "name_taken"),
            ("empty", " ", "invalid_request"),
        ] {
            let created = write(db, move |t| create(t, NOW, ADMIN, name, None)).await;
            assert_eq!(created.expect_err(case).status_and_code().1, code, "{case}");
            let updated = write(db, move |t| update(t, NOW, ADMIN, local, name)).await;
            assert_eq!(updated.expect_err(case).status_and_code().1, code, "{case}");
        }
        for api_key in ["", " ", "a\nb"] {
            let result = set_key(&state, gpu, api_key).await;
            assert!(
                matches!(result, Err(ApiError::InvalidRequest(_))),
                "{api_key:?}"
            );
        }
        let orphan = write(db, |t| {
            create_endpoint(t, NOW, ADMIN, 99, &testing::endpoint("x"))
        });
        assert!(matches!(orphan.await, Err(ApiError::NotFound)));
        let unknown = set(&state, 99, |_| {}).await;
        assert!(matches!(unknown, Err(ApiError::NotFound)));
        assert_eq!(audit(db).await.len(), entries);
        // Another provider may have a "gpu" of its own.
        add_endpoint(db, other, "gpu").await;
    }

    #[test]
    fn base_urls() {
        for (given, stored) in [
            (
                "https://api.openai.com/v1",
                Some("https://api.openai.com/v1"),
            ),
            (
                " http://10.0.0.1:8000/v1// ",
                Some("http://10.0.0.1:8000/v1"),
            ),
            ("HTTP://Host/V1", Some("http://host/V1")),
            ("http://[::1]:1/v1", Some("http://[::1]:1/v1")),
            ("http://host/", Some("http://host")),
            ("https://user:secret@host/v1", None),
            ("https://user@host/v1", None),
            ("https://:secret@host/v1", None),
            ("ftp://host/v1", None),
            ("file:///etc/passwd", None),
            ("host:8000/v1", None),
            ("//host/v1", None),
            ("http://", None),
            ("http://host/v1?key=1", None),
            ("http://host/v1?", None),
            ("http://host/v1#a", None),
            ("", None),
        ] {
            let result = valid_base_url(given);
            assert_eq!(result.ok().as_deref(), stored, "{given}");
        }
    }

    #[tokio::test]
    async fn discovered_models_are_bounded_and_the_longest_unseen_go_first() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = open(&dir);
        let local = add_provider(&db, "local").await;
        let gpu = add_endpoint(&db, local, "gpu").await;
        let names = async |second: i64, names: Vec<String>| {
            let now = Timestamp::constant(second, 0);
            write(&db, move |t| save_discovered(t, now, gpu, &names))
                .await
                .expect("the endpoint exists");
            let endpoint = db.read(move |conn| endpoint(conn, gpu)).await;
            let discovered = endpoint
                .unwrap_or_else(|error| panic!("{error:?}"))
                .discovered;
            let names = discovered
                .into_iter()
                .map(|d| (d.upstream_name, d.last_seen));
            names.collect::<Vec<_>>()
        };
        let old = |name: &str, second: i64| (name.to_owned(), second * 1000);
        let first = ["b", "a", "", " a", "a\u{202e}", &"x".repeat(201)].map(str::to_owned);
        assert_eq!(names(1, first.to_vec()).await, [old("a", 1), old("b", 1)]);
        let second = vec!["b".to_owned(), "c".to_owned()];
        let kept = [old("a", 1), old("b", 2), old("c", 2)];
        assert_eq!(names(2, second).await, kept);

        let many = (0..usize::from(MAX_DISCOVERED) + 5).map(|n| format!("m{n:05}"));
        let left = names(3, many.collect()).await;
        assert_eq!(left.len(), usize::from(MAX_DISCOVERED));
        assert!(left.iter().all(|(_, last_seen)| *last_seen == 3000));
    }

    /// The severity of the last audit entry, and the `user_tokens` of its new fields.
    async fn last_entry(db: &Db) -> (String, Option<String>) {
        let entry = audit(db).await.pop().expect("an entry");
        let mut fields = entry.splitn(5, ' ');
        let severity = fields.next().expect("a severity").to_owned();
        let detail: Value = serde_json::from_str(fields.nth(3).expect("a detail")).expect("JSON");
        let user_tokens = detail["new"]["user_tokens"].as_str().map(str::to_owned);
        (severity, user_tokens)
    }

    #[derive(Clone, Copy, Debug)]
    enum Write {
        /// A new endpoint, enabled or not.
        Create(&'static str, bool),
        /// The first endpoint moves.
        Move(&'static str),
        /// Both endpoints are deleted, then one is created.
        Refill(&'static str),
    }

    #[tokio::test]
    async fn a_new_host_applies_the_stored_choice_to_user_tokens() {
        use OnNewHost::{Delete, Keep};
        let changes = [
            (
                "known host",
                Write::Create("http://upstream/other", true),
                false,
            ),
            ("new host", Write::Create("http://third/v1", true), true),
            ("disabled", Write::Create("http://third/v1", false), true),
            ("new port", Write::Move("http://upstream:81/v1"), true),
            ("same host", Write::Move("HTTP://Upstream:80/v2"), false),
            ("sibling's host", Write::Move("http://sibling/v1"), false),
            ("refilled", Write::Refill("http://upstream/v1"), true),
        ];
        // A provider that was never switched on has no choice and no tokens.
        let stored = [
            (None, false),
            (Some(Delete), true),
            (Some(Delete), false),
            (Some(Keep), true),
            (Some(Keep), false),
        ];
        let cases = changes
            .into_iter()
            .flat_map(|change| stored.map(|tokens| (change, tokens)));
        for ((case, change, is_new), (choice, is_on)) in cases {
            new_host_case(case, change, is_new, choice, is_on).await;
        }
    }

    async fn create_at(
        db: &Db,
        provider_id: i64,
        name: &'static str,
        base_url: &'static str,
        enabled: bool,
    ) -> i64 {
        let update = EndpointUpdate {
            base_url,
            enabled,
            ..testing::endpoint(name)
        };
        add_endpoint_with(db, provider_id, update).await
    }

    /// Writes `change` to the provider, whose first endpoint and sibling are `endpoints`.
    async fn apply(state: &AppState, change: Write, local: i64, endpoints: [i64; 2]) {
        let db = &state.db;
        match change {
            Write::Create(base_url, enabled) => {
                create_at(db, local, "new", base_url, enabled).await;
            }
            Write::Move(base_url) => move_to(state, endpoints[0], base_url)
                .await
                .expect("a valid move"),
            Write::Refill(base_url) => {
                for id in endpoints {
                    let delete = write(db, move |t| delete_endpoint(t, NOW, ADMIN, id));
                    delete.await.expect("exists");
                }
                create_at(db, local, "new", base_url, true).await;
            }
        }
    }

    /// A token for each user, stored under `choice`, then the switch set; returns how many.
    async fn store_tokens(
        state: &AppState,
        provider_id: i64,
        users: [i64; 2],
        (choice, is_on): (OnNewHost, bool),
    ) -> usize {
        let db = &state.db;
        require_tokens(db, provider_id, choice).await;
        for user in users {
            let set = set_token(db, &state.cipher, ADMIN, (user, provider_id), "sk-user");
            set.await.expect("the switch is on");
        }
        let set = write(db, token_options(provider_id, is_on, Some(choice)));
        set.await.expect("the choice stays");
        users.len()
    }

    /// Tokens of two users for `local`, one token for `other`; then `change` is written to `local`.
    async fn new_host_case(
        case: &str,
        change: Write,
        is_new: bool,
        choice: Option<OnNewHost>,
        is_on: bool,
    ) {
        let case = format!("{case} {change:?}, {choice:?}, switch on: {is_on}");
        let dir = tempfile::tempdir().expect("temp dir");
        let state = state(&dir);
        let (db, cipher) = (&state.db, &state.cipher);
        let local = add_provider(db, "local").await;
        let first = add_endpoint(db, local, "gpu").await;
        let sibling = create_at(db, local, "sibling", "http://sibling/v1", true).await;
        let other = add_provider(db, "other").await;
        require_tokens(db, other, OnNewHost::Keep).await;
        let users = [add_user(db, "alice").await, add_user(db, "bob").await];
        let set = set_token(db, cipher, ADMIN, (users[0], other), "sk-other");
        set.await.expect("the switch is on");
        let mut tokens = match choice {
            Some(choice) => store_tokens(&state, local, users, (choice, is_on)).await,
            None => 0,
        };

        apply(&state, change, local, [first, sibling]).await;
        let effect = (is_new && tokens > 0).then_some(if choice == Some(OnNewHost::Keep) {
            "sent to a new host"
        } else {
            "deleted"
        });
        if effect == Some("deleted") {
            tokens = 0;
        }
        // The token of the other provider stays.
        assert_eq!(ids(db, "user_token").await.len(), tokens + 1, "{case}");
        let severity = if effect.is_some() { "warning" } else { "info" };
        let expected = (severity.to_owned(), effect.map(str::to_owned));
        assert_eq!(last_entry(db).await, expected, "{case}");

        no_tokens_then_a_new_host(db, local, &case).await;
    }

    /// Without tokens left a new host changes nothing.
    async fn no_tokens_then_a_new_host(db: &Db, local: i64, case: &str) {
        let delete = write(db, move |t| {
            Ok(t.execute("DELETE FROM user_token WHERE provider_id = ?1", [local])?)
        });
        delete.await.expect("a valid statement");
        create_at(db, local, "fourth", "http://fourth/v1", true).await;
        assert_eq!(last_entry(db).await, ("info".to_owned(), None), "{case}");
    }

    #[tokio::test]
    async fn the_choice_for_new_hosts_is_made_once() {
        use OnNewHost::{Delete, Keep};
        let dir = tempfile::tempdir().expect("temp dir");
        let state = state(&dir);
        let db = &state.db;
        let local = add_provider(db, "local").await;
        let alice = add_user(db, "alice").await;
        let choose = |required, on_new_host| write(db, token_options(local, required, on_new_host));
        let refused = |result: Result<(), ApiError>, rule: &str| {
            assert!(
                matches!(result, Err(ApiError::InvalidRequest(text)) if text.starts_with(rule)),
                "{rule}"
            );
        };
        let entries = audit(db).await.len();
        refused(choose(true, None).await, "Choose");
        refused(choose(false, Some(Keep)).await, "This choice belongs");
        choose(false, None).await.expect("nothing changes");
        assert_eq!(audit(db).await.len(), entries, "nothing is audited");

        choose(true, Some(Delete)).await.expect("the first choice");
        assert_eq!(
            audit(db).await.pop().as_deref(),
            Some(
                r#"info admin.changed root local {"new":{"per_user_token":true,"tokens_on_new_host":"delete"},"object":"provider","old":{"per_user_token":false,"tokens_on_new_host":null}}"#
            )
        );
        set_token(db, &state.cipher, ADMIN, (alice, local), "sk-alice")
            .await
            .expect("the switch is on");
        let entries = audit(db).await.len();
        for (required, on_new_host) in [(true, Some(Keep)), (true, None), (false, None)] {
            refused(choose(required, on_new_host).await, "What happens");
        }
        assert_eq!(audit(db).await.len(), entries, "nothing is audited");
        choose(false, Some(Delete))
            .await
            .expect("off with the choice");
        let stored = db.read(move |conn| get(conn, local)).await.expect("exists");
        assert_eq!(
            (stored.per_user_token, stored.tokens_on_new_host),
            (false, Some(Delete))
        );
        choose(true, Some(Delete)).await.expect("on again");
        assert_eq!(ids(db, "user_token").await.len(), 1, "the token is kept");
        assert_eq!(
            audit(db).await[entries..],
            [
                r#"info admin.changed root local {"new":{"per_user_token":false},"object":"provider","old":{"per_user_token":true}}"#,
                r#"info admin.changed root local {"new":{"per_user_token":true},"object":"provider","old":{"per_user_token":false}}"#,
            ]
        );
        let unknown = write(db, token_options(99, false, None));
        assert!(matches!(unknown.await, Err(ApiError::NotFound)));
    }
}
