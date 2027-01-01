//! `/admin/providers` and `/admin/endpoints`, with the live state of each endpoint.

use std::{num::NonZeroU32, sync::Arc};

use axum::{
    Json, Router,
    extract::State,
    routing::{get, post, put},
};
use http::StatusCode;
use jiff::Timestamp;
use rusqlite::{Connection, Transaction};
use serde::{Deserialize, Serialize};

use super::{Commit, Cut, Ids, JsonBody};
use crate::{
    audit::Actor,
    catalog::{ApiSet, AuthStyle, Kind},
    discovery,
    error::ApiError,
    own_task::in_own_task,
    proxy::balance::Balancer,
    realm::Realm,
    seal::Cipher,
    state::{AppState, Snapshot},
    store::{
        providers::{self, ApiKeyUpdate, EndpointUpdate, OnNewHost, TokenOptions},
        users::{self, User},
    },
};

#[derive(Serialize)]
struct Provider {
    id: i64,
    name: String,
    per_user_token: bool,
    tokens_on_new_host: Option<OnNewHost>,
    /// Enabled users who may use a model of the provider but have no usable token for it, by
    /// username.
    tokens_missing: Vec<WithoutToken>,
    /// Requests that wait because every endpoint they could use is full.
    waiting: usize,
    endpoints: Vec<Endpoint>,
}

#[derive(Serialize)]
struct WithoutToken {
    user_id: i64,
    username: String,
}

#[derive(Serialize)]
struct Endpoint {
    #[serde(flatten)]
    stored: providers::Endpoint,
    running: u32,
    health: &'static str,
}

#[derive(Deserialize)]
struct ProviderInput {
    name: String,
    per_user_token: bool,
    #[serde(deserialize_with = "Option::deserialize")] // a plain `Option` may be missing
    tokens_on_new_host: Option<OnNewHost>,
}

/// Holds a secret, so it has no `Debug`.
#[derive(Deserialize)]
struct EndpointInput {
    name: String,
    kind: Kind,
    base_url: String,
    auth_style: AuthStyle,
    apis: ApiSet,
    priority: u32,
    weight: NonZeroU32,
    #[serde(deserialize_with = "Option::deserialize")] // a plain `Option` may be missing
    max_running: Option<NonZeroU32>,
    enabled: bool,
    #[serde(default)]
    api_key: KeyChange,
}

#[derive(Deserialize)]
struct NewEndpoint {
    provider_id: i64,
    #[serde(flatten)]
    endpoint: EndpointInput,
}

/// As JSON: absent, `null` or the new key.
#[derive(Default, Deserialize)]
#[serde(from = "Option<String>")]
enum KeyChange {
    #[default]
    Keep,
    Remove,
    Set(String),
}

#[derive(Serialize)]
struct EndpointTest {
    reachable: bool,
    status: Option<u16>,
    /// The tenant may use public addresses only, and the endpoint has none.
    not_public: bool,
    duration_ms: u64,
}

pub(super) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/providers", get(list).post(create))
        .route("/providers/{id}", put(update).delete(delete))
        .route("/endpoints", post(create_endpoint))
        .route(
            "/endpoints/{id}",
            put(update_endpoint).delete(delete_endpoint),
        )
        .route("/endpoints/{id}/test", post(test))
        .route("/endpoints/{id}/discover", post(discover))
}

impl From<Option<String>> for KeyChange {
    fn from(api_key: Option<String>) -> Self {
        api_key.map_or(Self::Remove, Self::Set)
    }
}

impl EndpointInput {
    fn update<'a>(&'a self, cipher: &'a Cipher) -> EndpointUpdate<'a> {
        EndpointUpdate {
            name: &self.name,
            kind: self.kind,
            base_url: &self.base_url,
            api_key: match &self.api_key {
                KeyChange::Keep => ApiKeyUpdate::Keep,
                KeyChange::Remove => ApiKeyUpdate::Remove,
                KeyChange::Set(api_key) => ApiKeyUpdate::Set { api_key, cipher },
            },
            auth_style: self.auth_style,
            apis: self.apis,
            priority: self.priority,
            weight: self.weight,
            max_running: self.max_running,
            enabled: self.enabled,
        }
    }
}

impl Provider {
    fn new(
        provider: providers::Provider,
        users: &[User],
        live: &Snapshot,
        balancer: &Balancer,
    ) -> Self {
        // The stored switch: `live` may be of another state.
        let tokens_missing = provider
            .per_user_token
            .then(|| without_token(live, users, provider.id));
        let endpoints = provider.endpoints.into_iter();
        Self {
            id: provider.id,
            name: provider.name,
            per_user_token: provider.per_user_token,
            tokens_on_new_host: provider.tokens_on_new_host,
            tokens_missing: tokens_missing.unwrap_or_default(),
            waiting: balancer.waiting(provider.id),
            endpoints: endpoints
                .map(|endpoint| Endpoint::new(endpoint, balancer))
                .collect(),
        }
    }
}

impl Endpoint {
    fn new(stored: providers::Endpoint, balancer: &Balancer) -> Self {
        let load = balancer.load(stored.id);
        Self {
            stored,
            running: load.running,
            health: health(load.healthy),
        }
    }
}

pub(super) const fn health(is_healthy: bool) -> &'static str {
    if is_healthy { "healthy" } else { "unhealthy" }
}

fn without_token(live: &Snapshot, users: &[User], provider_id: i64) -> Vec<WithoutToken> {
    // A token is for the provider, so any of its models tells whether a user's is missing.
    let mut models = live.catalog.models();
    let Some(model) = models.find(|model| model.provider_id == provider_id) else {
        return Vec::new();
    };
    let now = Timestamp::now();
    // The token first: finding out about the access takes a look at every group of the user.
    let lacks_token = |user: &&User| {
        user.is_enabled_at(now)
            && live.user_token(user.id, model).is_err()
            && live.has_access(user.id, provider_id)
    };
    let users = users.iter().filter(lacks_token);
    users
        .map(|user| WithoutToken {
            user_id: user.id,
            username: user.username.clone(),
        })
        .collect()
}

async fn list(State(state): State<Arc<AppState>>) -> Result<Json<Vec<Provider>>, ApiError> {
    let live = state.live.load_full();
    let balancer = Arc::clone(&state.balancer);
    // Off the runtime: every user is looked at for every provider with the switch on.
    let shown = state.db.read(move |conn| {
        let users = users::list(conn)?;
        let providers = providers::list(conn)?.into_iter();
        let shown = providers.map(|provider| Provider::new(provider, &users, &live, &balancer));
        Ok::<_, ApiError>(shown.collect())
    });
    shown.await.map(Json)
}

/// Writes the name with `write_name` and then the token options, in one transaction.
async fn save(
    commit: Commit,
    input: ProviderInput,
    write_name: impl FnOnce(&Transaction<'_>, Timestamp, Actor<'_>, &str) -> Result<i64, ApiError>
    + Send
    + 'static,
) -> Result<Json<Provider>, ApiError> {
    let state = Arc::clone(&commit.state);
    if input.per_user_token && state.realm == Realm::Service {
        return Err(ApiError::InvalidRequest(
            "Only an organization's own provider can require user tokens.",
        ));
    }
    let write = move |t: &Transaction<'_>, now, actor: Actor<'_>| {
        let id = write_name(t, now, actor, &input.name)?;
        let options = TokenOptions {
            per_user_token: input.per_user_token,
            tokens_on_new_host: input.tokens_on_new_host,
        };
        providers::set_token_options(t, now, actor, id, options)?;
        Ok(id)
    };
    let read = |conn: &Connection, id| Ok((providers::get(conn, id)?, users::list(conn)?));
    let Json((provider, users)) = commit.save(write, read).await?;
    let live = state.live.load();
    let shown = Provider::new(provider, &users, &live, &state.balancer);
    Ok(Json(shown))
}

async fn create(
    commit: Commit,
    JsonBody(input): JsonBody<ProviderInput>,
) -> Result<Json<Provider>, ApiError> {
    let state = Arc::clone(&commit.state);
    save(commit, input, move |t, now, actor, name| {
        let max = state.standing.load().max_providers;
        providers::create(t, now, actor, name, max)
    })
    .await
}

async fn update(
    commit: Commit,
    Ids(id): Ids<i64>,
    JsonBody(input): JsonBody<ProviderInput>,
) -> Result<Json<Provider>, ApiError> {
    save(commit, input, move |t, now, actor, name| {
        providers::update(t, now, actor, id, name).map(|()| id)
    })
    .await
}

async fn delete(commit: Commit, Ids(id): Ids<i64>) -> Result<StatusCode, ApiError> {
    commit.delete(id, Cut::Nothing, providers::delete).await
}

async fn create_endpoint(
    commit: Commit,
    JsonBody(new): JsonBody<NewEndpoint>,
) -> Result<Json<Endpoint>, ApiError> {
    let state = Arc::clone(&commit.state);
    let cipher = state.cipher.clone();
    let write = move |t: &Transaction<'_>, now, actor: Actor<'_>| {
        let update = new.endpoint.update(&cipher);
        providers::create_endpoint(t, now, actor, new.provider_id, &update)
    };
    let Json(endpoint) = commit.save(write, providers::endpoint).await?;
    Ok(Json(Endpoint::new(endpoint, &state.balancer)))
}

async fn update_endpoint(
    commit: Commit,
    Ids(id): Ids<i64>,
    JsonBody(input): JsonBody<EndpointInput>,
) -> Result<Json<Endpoint>, ApiError> {
    let state = Arc::clone(&commit.state);
    let cipher = state.cipher.clone();
    let write = move |t: &Transaction<'_>, now, actor: Actor<'_>| {
        providers::update_endpoint(t, now, actor, id, &input.update(&cipher)).map(|()| id)
    };
    let Json(endpoint) = commit.save(write, providers::endpoint).await?;
    Ok(Json(Endpoint::new(endpoint, &state.balancer)))
}

async fn delete_endpoint(commit: Commit, Ids(id): Ids<i64>) -> Result<StatusCode, ApiError> {
    commit
        .delete(id, Cut::Nothing, providers::delete_endpoint)
        .await
}

/// Says nothing of what the endpoint answered: it may quote the API key.
async fn test(commit: Commit, Ids(id): Ids<i64>) -> Result<Json<EndpointTest>, ApiError> {
    commit.check().await?;
    let _place = discovery::place(&commit.state).await?;
    // Again: the wait may have been long.
    commit.check().await?;
    let test = discovery::test(&commit.state, id).await?;
    Ok(Json(EndpointTest {
        reachable: test.status.is_some(),
        status: test.status.map(|status| status.as_u16()),
        not_public: test.not_public,
        duration_ms: u64::try_from(test.duration.as_millis()).unwrap_or(u64::MAX),
    }))
}

async fn discover(commit: Commit, Ids(id): Ids<i64>) -> Result<Json<Endpoint>, ApiError> {
    commit.check().await?;
    let place = discovery::place(&commit.state).await?;
    // Again: the wait may have been long.
    commit.check().await?;
    in_own_task(async move {
        let _place = place;
        let state = Arc::clone(&commit.state);
        let found = discovery::discover(&state, id).await?;
        let write =
            move |t: &Transaction<'_>, now, _: Actor<'_>| found.store(t, now, id).map(|()| id);
        let Json(endpoint) = commit.save(write, providers::endpoint).await?;
        Ok(Json(Endpoint::new(endpoint, &state.balancer)))
    })
    .await
}
