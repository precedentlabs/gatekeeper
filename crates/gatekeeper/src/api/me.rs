//! `/me`: what a user may see and change of their own account, with any key.

use std::{sync::Arc, time::Duration};

use axum::{
    Extension, Json, Router,
    extract::{Request, State},
    middleware::{self, Next},
    response::{IntoResponse as _, Response},
    routing::get,
};
use foldhash::HashSet;
use gk_policy::{Counted, LimitUse, MonthlyKind, MonthlyUse, PathAccess, Qos, Scope, is_reached};
use gk_proto::limits::{LimitKind, LimitState, MonthlyLimit, Source};
use http::Method;
use jiff::Timestamp;
use rusqlite::Connection;
use serde::Serialize;
use serde_json::json;
use tokio::time::Instant;

use super::{QueryString, shown_models, tokens, usage};
use crate::{
    attempts::Attempts,
    error::ApiError,
    realm::Realm,
    ssh::Identity,
    state::AppState,
    store::{
        keys::{self, UserKey},
        monthly_use::scope_name,
        policies,
        usage_report::{Bucket, Range},
        users,
    },
};

/// Changes and checks of one user within a minute.
const MAX_CHANGES: usize = 20;

#[derive(Serialize)]
struct Me<'a> {
    role: Role,
    user_id: i64,
    username: String,
    display_name: String,
    key_id: i64,
    /// `None` for a service admin.
    organization: Option<Organization<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
enum Role {
    User,
    /// Of a tenant, with an admin key.
    Admin,
    /// A service admin.
    Service,
}

#[derive(Serialize)]
struct Organization<'a> {
    slug: &'a str,
    name: &'a str,
}

#[derive(Serialize)]
struct MyModel<'a> {
    id: i64,
    public_name: &'a str,
    display_name: &'a str,
    description: &'a str,
    provider: &'a str,
    paths: Vec<PathLimits<'a>>,
}

#[derive(Serialize)]
struct PathLimits<'a> {
    policy: &'a str,
    rpm: Option<LimitUse>,
    concurrency: Option<LimitUse>,
    open_now: bool,
    opens_at: Option<i64>,
    qos: Qos,
}

pub(super) fn routes() -> Router<Arc<AppState>> {
    let changes = Arc::new(Attempts::new(MAX_CHANGES, Duration::from_mins(1)));
    account_routes()
        .route("/me/models", get(models))
        .route("/me/budgets", get(budgets))
        .route("/me/usage", get(my_usage))
        .merge(tokens::own_routes())
        .route_layer(middleware::from_fn_with_state(changes, limit_changes))
}

/// All that a service admin has, who uses no models.
pub(super) fn account_routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/me", get(me))
        .route("/me/keys", get(my_keys))
}

/// Lets each user make only so many requests that are not `GET`, whatever becomes of them.
async fn limit_changes(
    State(changes): State<Arc<Attempts<i64>>>,
    Extension(identity): Extension<Identity>,
    request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    if request.method() != Method::GET && !changes.allow(&identity.user_id, Instant::now()) {
        return Err(ApiError::TooManyChanges);
    }
    Ok(next.run(request).await)
}

impl<'a> From<PathAccess<'a>> for PathLimits<'a> {
    fn from(path: PathAccess<'a>) -> Self {
        Self {
            policy: path.policy,
            rpm: path.rpm,
            concurrency: path.concurrency,
            open_now: path.open_now,
            opens_at: path.opens.map(|at| at.timestamp().as_millisecond()),
            qos: path.qos,
        }
    }
}

async fn me(
    State(state): State<Arc<AppState>>,
    Extension(identity): Extension<Identity>,
) -> Result<Response, ApiError> {
    let user_id = identity.user_id;
    let user = state.db.read(move |conn| users::get(conn, user_id)).await?;
    let standing = state.standing.load();
    let (role, organization) = match state.realm {
        Realm::Service => (Role::Service, None),
        Realm::Tenant(_) => {
            let organization = Organization {
                slug: &standing.slug,
                name: &standing.name,
            };
            let role = if identity.is_admin_key {
                Role::Admin
            } else {
                Role::User
            };
            (role, Some(organization))
        }
    };
    let me = Me {
        role,
        user_id,
        username: user.username,
        display_name: user.display_name,
        key_id: identity.key_id,
        organization,
    };
    Ok(Json(me).into_response())
}

/// Answers from the models and policies that are in force, as the proxy sees them, without models
/// that are hidden from the user.
async fn models(
    State(state): State<Arc<AppState>>,
    Extension(identity): Extension<Identity>,
) -> Response {
    let live = state.live.load_full();
    let models = shown_models(&state, &live, identity.user_id).await;
    let models = models.into_iter().map(|(model, paths)| MyModel {
        id: model.id,
        public_name: &model.public_name,
        display_name: &model.display_name,
        description: &model.description,
        provider: &model.provider,
        paths: paths.into_iter().map(PathLimits::from).collect(),
    });
    Json(models.collect::<Vec<_>>()).into_response()
}

async fn my_usage(
    State(state): State<Arc<AppState>>,
    Extension(identity): Extension<Identity>,
    QueryString(range): QueryString<Range>,
) -> Result<Json<Vec<Bucket>>, ApiError> {
    let own = Some(identity.user_id);
    usage::report(&state, range, own, None).await.map(Json)
}

async fn my_keys(
    State(state): State<Arc<AppState>>,
    Extension(identity): Extension<Identity>,
) -> Result<Json<Vec<UserKey>>, ApiError> {
    let keys = state
        .db
        .read(move |conn| keys::list(conn, identity.user_id));
    Ok(Json(keys.await?))
}

async fn budgets(
    State(state): State<Arc<AppState>>,
    Extension(identity): Extension<Identity>,
) -> Result<Json<Vec<MonthlyLimit>>, ApiError> {
    let (reader, user) = (Arc::clone(&state), identity.user_id);
    let limits = state
        .db
        .read(move |conn| monthly_limits(conn, &reader, user, Timestamp::now()));
    Ok(Json(limits.await?))
}

/// The monthly limits of all paths of the user, one for each counter.
fn monthly_limits(
    conn: &Connection,
    state: &AppState,
    user: i64,
    now: Timestamp,
) -> rusqlite::Result<Vec<MonthlyLimit>> {
    let live = state.live.load();
    let mut seen = HashSet::default();
    let mut limits = Vec::new();
    let models = live.policy.describe(&state.counters, user, now).into_iter();
    let paths = models.flat_map(|model| model.paths);
    for limit in paths.flat_map(|path| path.monthly) {
        // A path is limited by blocks only.
        let Counted::Block { block, .. } = limit.of else {
            continue;
        };
        if seen.insert((limit.of, limit.kind)) {
            let name = policies::block_name(conn, block)?.unwrap_or_default();
            limits.push(monthly_limit(&limit, name, live.warn_percent));
        }
    }
    Ok(limits)
}

/// `name` is that of the block or provider that sets the limit.
pub(super) fn monthly_limit(limit: &MonthlyUse, name: String, warn_percent: u8) -> MonthlyLimit {
    let kind = json!(limit.kind);
    let kind = kind.as_str().unwrap_or_default();
    let (id, source, shared) = match limit.of {
        Counted::Block { block, scope } => {
            let (holder, holder_id) = scope_name(scope);
            let id = format!("{block}:{holder}:{holder_id}:{kind}");
            (id, Source::Policy, matches!(scope, Scope::Group(_)))
        }
        Counted::Assigned { provider } => {
            let id = format!("assignment:{provider}:{kind}");
            (id, Source::Assignment, true)
        }
    };
    MonthlyLimit {
        id,
        source,
        name,
        kind: limit_kind(limit.kind),
        shared,
        limit: limit.kind.in_api_units(limit.limit),
        used: limit.kind.in_api_units(limit.used),
        month: limit.month.to_string(),
        resets_at: limit.resets.timestamp().as_millisecond(),
        warn_percent,
        state: if is_reached(limit.used, limit.limit, 100) {
            LimitState::UsedUp
        } else if is_reached(limit.used, limit.limit, warn_percent) {
            LimitState::Warning
        } else {
            LimitState::Ok
        },
    }
}

pub(super) const fn limit_kind(kind: MonthlyKind) -> LimitKind {
    match kind {
        MonthlyKind::Budget => LimitKind::Budget,
        MonthlyKind::TokensIn => LimitKind::TokensIn,
        MonthlyKind::TokensOut => LimitKind::TokensOut,
    }
}

#[cfg(test)]
mod tests {
    use gk_policy::{Limit, Monthly, Target};
    use serde_json::Value;
    use uuid::Uuid;

    use super::*;
    use crate::{
        server::testing::state,
        store::{
            groups::{self, GroupUpdate},
            testing::{
                ADMIN, NOW, add_endpoint, add_model, add_policy, add_provider, add_user, policy,
                write,
            },
        },
    };

    #[tokio::test]
    async fn the_limits_have_the_shape_that_the_apps_expect() {
        let dir = tempfile::tempdir().expect("temp dir");
        let state = state(&dir);
        let db = &state.db;
        let alice = add_user(db, "alice").await;
        let group_id = write(db, move |t| {
            let group = GroupUpdate {
                name: "engineering".to_owned(),
                user_ids: vec![alice],
            };
            groups::create(t, NOW, ADMIN, &group)
        })
        .await
        .expect("a new group");
        let provider_id = add_provider(db, "local").await;
        let gpu = add_endpoint(db, provider_id, "gpu").await;
        // Two paths to one counter.
        for name in ["m", "n"] {
            add_model(db, provider_id, name, &[gpu]).await;
        }
        let targets = [Target::Group { group_id }, Target::Provider { provider_id }];
        let mut policy = policy("Engineering", &targets, &[(0, 1)]);
        let block = Uuid::from_u128(0x0c7b_7a52_5d0f_4f0e_9a51_3f1f_5f3a_0001);
        policy.edges[0].from = block;
        policy.blocks[0].id = block;
        let budget = 50_000_000.try_into().expect("above 0");
        policy.blocks[0].settings.budget = Some(Limit::Max(budget));
        policy.blocks[1].settings.all_models = true;
        add_policy(db, policy).await.expect("valid");
        state.reload().await.expect("reloads");

        let golden = include_str!("../../../../ui/shared/fixtures/monthly_limits.json");
        let golden: Value = serde_json::from_str(golden).expect("JSON");
        let now: Timestamp = "2026-12-28T12:00:00Z".parse().expect("a time");
        for (used, shown, expected) in [
            (39_999_999_999, 39_999_999, "ok"),
            (40_000_000_000, 40_000_000, "warning"),
            (41_200_000_000, 41_200_000, "warning"),
            (50_000_000_000, 50_000_000, "used_up"),
        ] {
            let of = Counted::Block {
                block,
                scope: Scope::User(alice),
            };
            let spent = Monthly {
                budget: used,
                ..Monthly::default()
            };
            let month = "2026-12".parse().expect("a month");
            state.counters.restore(of, month, spent);
            let reader = Arc::clone(&state);
            let limits = db.read(move |conn| monthly_limits(conn, &reader, alice, now));
            let mut row = golden[0].clone();
            row["used"] = shown.into();
            row["state"] = expected.into();
            let limits = serde_json::to_value(limits.await.expect("read")).expect("serialises");
            assert_eq!(limits, json!([row]), "{used}");
        }
    }
}
