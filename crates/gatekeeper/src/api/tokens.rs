//! `/me/tokens` and `/admin/users/{id}/tokens`: the tokens of a user for the providers that require
//! them. No answer holds one.

use std::sync::Arc;

use axum::{
    Extension, Json, Router,
    extract::State,
    routing::{get, post, put},
};
use foldhash::HashSet;
use http::StatusCode;
use serde::{Deserialize, Serialize};

use super::{Commit, Ids, JsonBody, Own, Right};
use crate::{
    discovery::user_lists::{self, Outcome},
    error::ApiError,
    ssh::Identity,
    state::AppState,
    store::user_tokens::{self, NewToken, StoredToken},
};

#[derive(Serialize)]
struct ProviderToken {
    provider_id: i64,
    provider: String,
    /// Whether a policy lets the user reach a published model of the provider.
    has_access: bool,
    set_at: Option<i64>,
}

/// Holds a secret, so it has no `Debug`.
#[derive(Deserialize)]
struct TokenInput {
    token: String,
}

#[derive(Serialize)]
struct TokenCheck {
    outcome: Outcome,
}

/// Below `/admin`.
pub(super) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/users/{id}/tokens", get(list))
        .route("/users/{id}/tokens/{provider_id}", put(set).delete(remove))
        .route("/users/{id}/tokens/{provider_id}/check", post(check))
}

/// The same for the user who asks, for whom the path names no user.
pub(super) fn own_routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/me/tokens", get(list_own))
        .route("/me/tokens/{provider_id}", put(set_own).delete(remove_own))
        .route("/me/tokens/{provider_id}/check", post(check_own))
}

impl ProviderToken {
    fn new(stored: StoredToken, has_access: bool) -> Self {
        Self {
            has_access,
            provider_id: stored.provider_id,
            provider: stored.provider,
            set_at: stored.set_at,
        }
    }
}

async fn list(
    State(state): State<Arc<AppState>>,
    Ids(user_id): Ids<i64>,
) -> Result<Json<Vec<ProviderToken>>, ApiError> {
    tokens_of(&state, user_id).await.map(Json)
}

/// Without the providers that are of no concern to the user.
async fn list_own(
    State(state): State<Arc<AppState>>,
    Extension(identity): Extension<Identity>,
) -> Result<Json<Vec<ProviderToken>>, ApiError> {
    let mut tokens = tokens_of(&state, identity.user_id).await?;
    tokens.retain(|token| token.has_access || token.set_at.is_some());
    Ok(Json(tokens))
}

async fn tokens_of(state: &AppState, user_id: i64) -> Result<Vec<ProviderToken>, ApiError> {
    let cipher = state.cipher.clone();
    let stored = state
        .db
        .read(move |conn| user_tokens::list(conn, &cipher, user_id))
        .await?;
    let live = state.live.load();
    let providers: HashSet<i64> = live
        .models_of(user_id)
        .map(|model| model.provider_id)
        .collect();
    let tokens = stored.into_iter();
    Ok(tokens
        .map(|token| {
            let has_access = providers.contains(&token.provider_id);
            ProviderToken::new(token, has_access)
        })
        .collect())
}

async fn set(
    commit: Commit,
    Ids((user_id, provider_id)): Ids<(i64, i64)>,
    JsonBody(input): JsonBody<TokenInput>,
) -> Result<Json<ProviderToken>, ApiError> {
    store(commit, user_id, provider_id, input).await
}

async fn set_own(
    commit: Commit<Own>,
    Ids(provider_id): Ids<i64>,
    JsonBody(input): JsonBody<TokenInput>,
) -> Result<Json<ProviderToken>, ApiError> {
    let user_id = commit.caller.identity.user_id;
    if !commit.state.live.load().has_access(user_id, provider_id) {
        return Err(ApiError::NotFound);
    }
    store(commit, user_id, provider_id, input).await
}

async fn store<R: Right>(
    commit: Commit<R>,
    user_id: i64,
    provider_id: i64,
    input: TokenInput,
) -> Result<Json<ProviderToken>, ApiError> {
    let state = Arc::clone(&commit.state);
    let cipher = state.cipher.clone();
    let stored = commit.run(move |t, now, actor| {
        let new = NewToken {
            user_id,
            provider_id,
            token: &input.token,
        };
        user_tokens::set(t, now, actor, &cipher, &new)?;
        let mut stored = user_tokens::list(t, &cipher, user_id)?.into_iter();
        stored
            .find(|token| token.provider_id == provider_id)
            .ok_or(ApiError::NotFound)
    });
    let stored = stored.await?;
    let has_access = state.live.load().has_access(user_id, provider_id);
    let token = ProviderToken::new(stored, has_access);
    Ok(Json(token))
}

async fn remove(
    commit: Commit,
    Ids((user_id, provider_id)): Ids<(i64, i64)>,
) -> Result<StatusCode, ApiError> {
    delete(commit, user_id, provider_id).await
}

async fn remove_own(
    commit: Commit<Own>,
    Ids(provider_id): Ids<i64>,
) -> Result<StatusCode, ApiError> {
    let user_id = commit.caller.identity.user_id;
    delete(commit, user_id, provider_id).await
}

async fn delete<R: Right>(
    commit: Commit<R>,
    user_id: i64,
    provider_id: i64,
) -> Result<StatusCode, ApiError> {
    let removed = commit.run(move |t, now, actor| {
        user_tokens::remove(t, now, actor, user_id, provider_id)?;
        Ok(StatusCode::NO_CONTENT)
    });
    removed.await
}

async fn check(
    commit: Commit,
    Ids((user_id, provider_id)): Ids<(i64, i64)>,
) -> Result<Json<TokenCheck>, ApiError> {
    ask(commit, user_id, provider_id).await
}

async fn check_own(
    commit: Commit<Own>,
    Ids(provider_id): Ids<i64>,
) -> Result<Json<TokenCheck>, ApiError> {
    let user_id = commit.caller.identity.user_id;
    ask(commit, user_id, provider_id).await
}

async fn ask<R: Right>(
    commit: Commit<R>,
    user_id: i64,
    provider_id: i64,
) -> Result<Json<TokenCheck>, ApiError> {
    commit.check().await?;
    let state = &commit.state;
    let live = state.live.load_full();
    let outcome = user_lists::check(state, &live, user_id, provider_id).await?;
    Ok(Json(TokenCheck { outcome }))
}
