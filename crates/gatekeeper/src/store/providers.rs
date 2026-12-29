//! Providers, their endpoints with sealed API keys, and the models discovered there.

use std::num::NonZeroU32;

use anyhow::Context as _;
use gk_policy::Target;
use jiff::Timestamp;
use reqwest::Url;
use rusqlite::{Connection, OptionalExtension as _, Row, Transaction, params};
use serde::Serialize;
use serde_json::{Value, json};

use super::{Change, column, name, name_is_free, policies};
use crate::{
    audit::Actor,
    catalog::{self, ApiSet, AuthStyle, Kind},
    error::ApiError,
    proxy::headers,
    seal::Cipher,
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
    pub endpoints: Vec<Endpoint>,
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
    fn from_row(conn: &Connection, row: &Row<'_>) -> rusqlite::Result<Self> {
        let id = row.get(0)?;
        Ok(Self {
            id,
            name: row.get(1)?,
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

/// Every provider with its endpoints, oldest first.
pub fn list(conn: &Connection) -> rusqlite::Result<Vec<Provider>> {
    conn.prepare_cached("SELECT id, name FROM provider ORDER BY id")?
        .query_map([], |row| Provider::from_row(conn, row))?
        .collect()
}

pub fn get(conn: &Connection, id: i64) -> Result<Provider, ApiError> {
    conn.prepare_cached("SELECT id, name FROM provider WHERE id = ?1")?
        .query_row([id], |row| Provider::from_row(conn, row))
        .optional()?
        .ok_or(ApiError::NotFound)
}

/// The name alone: [`get`] reads all endpoints of the provider and what was discovered there.
pub(super) fn provider_name(conn: &Connection, id: i64) -> Result<String, ApiError> {
    conn.prepare_cached("SELECT name FROM provider WHERE id = ?1")?
        .query_row([id], |row| row.get(0))
        .optional()?
        .ok_or(ApiError::NotFound)
}

/// Returns the id of the new provider.
pub fn create(
    transaction: &Transaction<'_>,
    now: Timestamp,
    actor: Actor<'_>,
    name: &str,
) -> Result<i64, ApiError> {
    let name = name::valid(name)?;
    name_is_free(
        transaction
            .prepare_cached(
                "INSERT INTO provider (name) VALUES (?1) ON CONFLICT (name) DO NOTHING",
            )?
            .execute([name])?,
    )?;
    let id = transaction.last_insert_rowid();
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

/// Every endpoint, with its credential.
pub fn upstreams(conn: &Connection, cipher: &Cipher) -> rusqlite::Result<Vec<catalog::Endpoint>> {
    conn.prepare_cached(&format!("SELECT {} FROM endpoint", Endpoint::COLUMNS))?
        .query_map([], |row| Ok(upstream_from_row(row, cipher)?.0))?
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
        .query_row([id], |row| upstream_from_row(row, cipher))
        .optional()?
        .ok_or(ApiError::NotFound)?;
    if is_key_usable {
        Ok(endpoint)
    } else {
        Err(ApiError::InvalidRequest(UNOPENABLE_KEY))
    }
}

/// Also returns whether the API key, if there is one, can be used. An endpoint whose key cannot be
/// opened, as after a change of `master.key`, is disabled: an error would keep every other change
/// from taking effect until an admin has entered the key again.
fn upstream_from_row(
    row: &Row<'_>,
    cipher: &Cipher,
) -> rusqlite::Result<(catalog::Endpoint, bool)> {
    let endpoint = Endpoint::from_row(row)?;
    let sealed: Option<String> = row.get(5)?;
    let credential = sealed.map_or(Ok(None), |sealed| {
        let api_key = cipher.open(endpoint.id, &sealed)?;
        headers::credential(endpoint.auth_style, &api_key).context("the API key is not valid")
    });
    let is_usable = credential.is_ok();
    let credential = credential.unwrap_or_else(|error| {
        let error = format!("{error:#}");
        tracing::error!(endpoint = endpoint.id, error, "endpoint disabled");
        None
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
    let key_changed = write_endpoint(transaction, id, endpoint)?;
    let new = self::endpoint(transaction, id)?;
    let target = format!("{provider}/{}", new.name);
    Change::created("endpoint", &target, audited(&new, key_changed))
        .warning_if(key_changed)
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
    let key_changed = write_endpoint(transaction, id, update)?;
    let new = endpoint(transaction, id)?;
    let origin = |url: &str| Url::parse(url).map(|url| url.origin());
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
        audited(&old, false),
        audited(&new, key_changed),
    )
    .warning_if(key_changed)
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
    Change::deleted("endpoint", &target, audited(&old, false)).append(transaction, now, actor)
}

/// Adds the models that an endpoint lists; those it no longer lists stay. Names that nobody could
/// publish are left out.
pub fn save_discovered(
    transaction: &Transaction<'_>,
    now: Timestamp,
    endpoint_id: i64,
    upstream_names: &[String],
) -> Result<(), ApiError> {
    let exists: bool = transaction
        .prepare_cached("SELECT EXISTS (SELECT 1 FROM endpoint WHERE id = ?1)")?
        .query_row([endpoint_id], |row| row.get(0))?;
    if !exists {
        return Err(ApiError::NotFound);
    }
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

/// Returns whether the API key changed.
fn write_endpoint(
    transaction: &Transaction<'_>,
    id: i64,
    update: &EndpointUpdate<'_>,
) -> Result<bool, ApiError> {
    name_is_free(
        transaction
            .prepare_cached(
                "UPDATE OR IGNORE endpoint SET name = ?2, kind = ?3, base_url = ?4, \
                 auth_style = ?5, apis = ?6, priority = ?7, weight = ?8, max_running = ?9, \
                 enabled = ?10 WHERE id = ?1",
            )?
            .execute(params![
                id,
                name::valid(update.name)?,
                json!(update.kind).as_str(),
                valid_base_url(update.base_url)?,
                json!(update.auth_style).as_str(),
                json!(update.apis).to_string(),
                update.priority,
                update.weight,
                update.max_running,
                update.enabled
            ])?,
    )?;
    let (sql, sealed) = match update.api_key {
        ApiKeyUpdate::Keep => return Ok(false),
        ApiKeyUpdate::Remove => (
            "UPDATE endpoint SET api_key_enc = ?2 WHERE id = ?1 AND api_key_enc IS NOT NULL",
            None,
        ),
        ApiKeyUpdate::Set { api_key, cipher } => {
            let api_key = api_key.trim();
            if api_key.is_empty() || headers::credential(AuthStyle::Bearer, api_key).is_err() {
                return Err(ApiError::InvalidRequest(
                    "The API key is empty or has characters that cannot be sent.",
                ));
            }
            (
                "UPDATE endpoint SET api_key_enc = ?2 WHERE id = ?1",
                Some(cipher.seal(id, api_key)?),
            )
        }
    };
    let changed = transaction
        .prepare_cached(sql)?
        .execute(params![id, sealed])?;
    Ok(changed > 0)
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

/// The fields of an endpoint that the audit log shows; of an API key only that it changed.
fn audited(endpoint: &Endpoint, key_changed: bool) -> Value {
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
    if key_changed {
        fields["api_key"] = "changed".into();
    }
    fields
}

#[cfg(test)]
mod tests {
    use http::header::AUTHORIZATION;

    use super::{
        super::testing::{
            self, ADMIN, NOW, add_endpoint, add_model, add_provider, audit, open, write,
        },
        *,
    };
    use crate::{server::testing::state, state::AppState};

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

    /// The credential that requests carry, and whether the endpoint is used.
    async fn sent(state: &AppState, id: i64) -> (Option<String>, bool) {
        let cipher = std::sync::Arc::clone(&state.cipher);
        let all = state.db.read(move |conn| upstreams(conn, &cipher)).await;
        let mut all = all.expect("a valid query").into_iter();
        let endpoint = all.find(|endpoint| endpoint.id == id).expect("stored");
        let credential = endpoint.credential.map(|(name, value)| {
            assert_eq!(name, AUTHORIZATION);
            value.to_str().expect("text").to_owned()
        });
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

        for file in ["gatekeeper.db", "gatekeeper.db-wal", "gatekeeper.db-shm"] {
            let path = state.config.data_dir.join(file);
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
            let created = write(db, move |t| create(t, NOW, ADMIN, name)).await;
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
}
