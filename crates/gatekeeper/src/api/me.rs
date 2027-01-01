//! `/me`: what a user may see and change of their own account, with any key.

use std::{hash::BuildHasher as _, iter, sync::Arc, time::Duration};

use axum::{
    Extension, Json, Router,
    extract::{Request, State},
    middleware::{self, Next},
    response::{IntoResponse as _, Response, Sse, sse::Event},
    routing::get,
};
use bytes::Bytes;
use foldhash::{HashSet, fast::FixedState};
use futures_util::{Stream, stream};
use gk_policy::{Counted, LimitUse, PathAccess, Qos};
use gk_proto::limits::MonthlyLimit;
use http::Method;
use jiff::Timestamp;
use serde::Serialize;
use tokio::{task::yield_now, time::Instant};

use super::{
    QueryString, json_pieces,
    limits::{all_monthly_limits, monthly_limit},
    shown_models, tokens, usage,
};
use crate::{
    attempts::Attempts,
    error::ApiError,
    realm::Realm,
    ssh::Identity,
    state::{AppState, both_permits},
    store::{
        keys::{self, UserKey},
        usage_report::{Bucket, Range},
        users,
    },
};

/// Changes and checks of one user within a minute.
const MAX_CHANGES: usize = 20;

/// Monthly limits of a user's paths in one answer. Each group that shares a limit of a model counts
/// for itself, so there can be as many as groups times models.
const MAX_LIMITS: usize = 1_000;

/// How many models [`own_limits`] inspects before yielding to other tasks.
const YIELD_BATCH: usize = 16;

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
        .route("/me/budgets/events", get(budget_events))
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
    let (live, user) = (state.live.load_full(), identity.user_id);
    let models = shown_models(&state, &live, user).await;
    let (now, counters) = (Timestamp::now(), state.counters.clone());
    let items = models.into_iter().enumerate().map(move |(at, model)| {
        let paths = live.policy.describe_model(&counters, user, model.id, now);
        let entry = MyModel {
            id: model.id,
            public_name: &model.public_name,
            display_name: &model.display_name,
            description: &model.description,
            provider: &model.provider,
            paths: paths.map(PathLimits::from).collect(),
        };
        let mut buf = if at == 0 { Vec::new() } else { vec![b','] };
        serde_json::to_writer(&mut buf, &entry)?;
        Ok(Bytes::from(buf))
    });
    json_pieces(
        iter::once(Ok(Bytes::from_static(b"[")))
            .chain(items)
            .chain(iter::once(Ok(Bytes::from_static(b"]")))),
    )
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
    let limits = own_limits(&state, &identity, Timestamp::now);
    limits.await.map(Json)
}

/// Sends what [`budgets`] answers: at once, and again when the [`states`] of the limits are others
/// than those sent last. An event for less would tell the user that someone else has reached a limit.
async fn budget_events(
    State(state): State<Arc<AppState>>,
    Extension(identity): Extension<Identity>,
) -> Sse<impl Stream<Item = Result<Event, axum::Error>>> {
    let mut changed = state.limits_changed.subscribe();
    changed.mark_changed();
    let start = (state, identity, changed, None);
    Sse::new(stream::unfold(
        start,
        async |(state, identity, mut changed, sent)| loop {
            // The signal counts as seen from here on, so one that comes during the work is not lost.
            changed.changed().await.ok()?;
            let limits = own_limits(&state, &identity, Timestamp::now).await.ok()?;
            let states = Some(states(&limits));
            if sent != states {
                let event = Event::default().json_data(&limits);
                break Some((event, (state, identity, changed, states)));
            }
        },
    ))
}

/// What a user is told about: which limits there are, their state and when their month ends. A hash
/// that does not depend on their order, because every open stream keeps it.
fn states(limits: &[MonthlyLimit]) -> u64 {
    let states = limits
        .iter()
        .map(|limit| (&*limit.id, limit.state, limit.resets_at));
    let mut states: Vec<_> = states.collect();
    states.sort_unstable_by_key(|&(id, ..)| id);
    FixedState::default().hash_one(states)
}

/// The first [`MAX_LIMITS`] monthly limits of the paths of the user, one for each counter, and with
/// an admin key those of everything that is assigned to the tenant.
///
/// Every path to every model may have to be looked at, so it takes a place of
/// [`AppState::limit_checks`] and [`crate::state::Shared::limit_checks`] (separate from
/// [`usage::place`]) before reading `now`, and lets other tasks run after every [`YIELD_BATCH`]
/// models.
async fn own_limits(
    state: &AppState,
    identity: &Identity,
    now: impl FnOnce() -> Timestamp,
) -> Result<Vec<MonthlyLimit>, ApiError> {
    let _place = both_permits(&state.limit_checks, &state.shared.limit_checks, 1)
        .await
        .map_err(anyhow::Error::from)?;
    let now = now();
    let live = state.live.load_full();
    let mut seen = HashSet::default();
    let mut limits = Vec::new();
    let models = live.policy.describe(&state.counters, identity.user_id, now);
    'models: for (at, model) in models.enumerate() {
        for limit in model.paths.into_iter().flat_map(|path| path.monthly) {
            // A path is limited by blocks only.
            let Counted::Block { block, .. } = limit.of else {
                continue;
            };
            if !seen.insert((limit.of, limit.kind)) {
                continue;
            }
            let name = live.block_names.get(&block).cloned().unwrap_or_default();
            limits.push(monthly_limit(&limit, name, live.warn_percent));
            if limits.len() == MAX_LIMITS {
                break 'models;
            }
        }
        if (at + 1).is_multiple_of(YIELD_BATCH) {
            yield_now().await;
        }
    }
    if identity.is_admin_key {
        limits.extend(all_monthly_limits(&live.mirrored, state, now));
    }
    Ok(limits)
}

#[cfg(test)]
mod tests {
    use std::{
        pin::pin,
        sync::atomic::{AtomicI64, Ordering},
    };

    use axum::body::BodyDataStream;
    use futures_util::{FutureExt as _, StreamExt as _};
    use gk_policy::{Counting, Limit, Monthly, Scope, Target};
    use gk_proto::limits::LimitState;
    use serde_json::{Value, json};
    use tokio::time::{pause, resume, timeout};
    use uuid::Uuid;

    use super::*;
    use crate::{
        api::commit::tests::identity,
        server::testing::state,
        store::{
            groups::{self, NewGroup},
            policies,
            testing::{
                ADMIN, NOW, add_endpoint, add_model, add_policy, add_provider, add_user, policy,
                write,
            },
        },
    };

    /// The states in the event that was sent since the last call.
    async fn sent(events: &mut BodyDataStream) -> Option<Vec<String>> {
        // A stopped clock goes on only when nothing else is left to do.
        pause();
        let event = timeout(Duration::from_secs(1), events.next()).await;
        resume();
        let event = event.ok()?.expect("goes on").expect("an event");
        let json = event.strip_prefix(b"data: ").expect("data");
        let limits: Vec<Value> = serde_json::from_slice(json).expect("one line of JSON");
        let states = limits
            .iter()
            .map(|limit| limit["state"].as_str().expect("text").to_owned());
        Some(states.collect())
    }

    #[tokio::test]
    async fn an_event_is_sent_at_once_and_when_a_limit_is_in_another_state_or_month() {
        let dir = tempfile::tempdir().expect("temp dir");
        let state = state(&dir);
        let db = &state.db;
        let user_id = add_user(db, "bob").await;
        let provider_id = add_provider(db, "local").await;
        let gpu = add_endpoint(db, provider_id, "gpu").await;
        add_model(db, provider_id, "m", &[gpu]).await;
        let (mut ids, mut blocks) = (Vec::new(), Vec::new());
        for (sort, name) in (0..).zip(["first", "second"]) {
            let targets = [Target::User { user_id }, Target::Provider { provider_id }];
            let mut policy = policy(name, &targets, &[(0, 1)]);
            policy.sort = sort;
            let budget = 100.try_into().expect("above 0");
            policy.blocks[0].settings.budget = Some(Limit::Max(budget));
            policy.blocks[1].settings.all_models = true;
            blocks.push(policy.blocks[0].id);
            ids.push(add_policy(db, policy).await.expect("valid").id);
        }
        state.reload().await.expect("reloads");
        let of = Counted::Block {
            block: blocks[0],
            scope: Scope::User(user_id),
        };
        let spend = |month: &str, percent: u64| {
            let spent = Monthly {
                budget: percent * 1000,
                ..Monthly::default()
            };
            state
                .counters
                .restore(of, month.parse().expect("a month"), spent);
            state.limits_changed.send_replace(());
        };
        spend("9000-01", 0);
        let identity = identity(user_id, 0);
        let events = budget_events(State(Arc::clone(&state)), Extension(identity.clone())).await;
        let mut events = events.into_response().into_body().into_data_stream();

        assert_eq!(
            sent(&mut events).await,
            Some(vec!["ok".to_owned(); 2]),
            "at once"
        );
        assert_eq!(sent(&mut events).await, None, "without a signal");
        for (case, month, used, expected) in [
            ("only used further", "9000-01", [50, 50], None),
            ("at the level", "9000-01", [80, 80], Some("warning")),
            ("used further at the level", "9000-01", [90, 90], None),
            (
                "raised, then used up",
                "9000-01",
                [10, 100],
                Some("used_up"),
            ),
            ("there and back", "9000-01", [10, 100], None),
            (
                "used up in the next month",
                "9000-02",
                [100, 100],
                Some("used_up"),
            ),
        ] {
            // Two signals before the stream is read.
            spend(month, used[0]);
            spend(month, used[1]);
            let expected = expected.map(|state| vec![state.to_owned(), "ok".to_owned()]);
            assert_eq!(sent(&mut events).await, expected, "{case}");
            assert_eq!(sent(&mut events).await, None, "{case}, again");
        }
        write(db, |t| {
            Ok(t.execute("UPDATE policy SET sort = 1 - sort", [])?)
        })
        .await
        .expect("another order");
        state.reload().await.expect("reloads");
        let limits = own_limits(&state, &identity, Timestamp::now).await;
        let limits = limits.expect("the limits");
        assert_eq!(limits[1].state, LimitState::UsedUp, "the order is another");
        assert_eq!(
            sent(&mut events).await,
            None,
            "the same limits in another order"
        );

        let second = ids[1];
        write(db, move |t| policies::delete(t, NOW, ADMIN, second))
            .await
            .expect("deleted");
        state.reload().await.expect("reloads");
        let expected = Some(vec!["used_up".to_owned()]);
        assert_eq!(sent(&mut events).await, expected, "a limit was removed");
    }

    #[tokio::test]
    async fn the_limits_have_the_shape_that_the_apps_expect() {
        let dir = tempfile::tempdir().expect("temp dir");
        let state = state(&dir);
        let db = &state.db;
        let alice = add_user(db, "alice").await;
        let group_id = write(db, move |t| {
            let group = NewGroup {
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
            let limits = own_limits(&state, &identity(alice, 0), || now).await;
            let limits = limits.expect("the limits");
            let mut row = golden[0].clone();
            row["used"] = shown.into();
            row["state"] = expected.into();
            let limits = serde_json::to_value(limits).expect("serialises");
            assert_eq!(limits, json!([row]), "{used}");
        }
    }

    #[tokio::test]
    async fn a_long_list_of_limits_waits_for_a_place_lets_others_run_and_ends() {
        let dir = tempfile::tempdir().expect("temp dir");
        let state = state(&dir);
        let db = &state.db;
        let alice = add_user(db, "alice").await;
        let provider_id = add_provider(db, "local").await;
        let gpu = add_endpoint(db, provider_id, "gpu").await;
        // 19 groups, which share three limits of each of 18 models: 1,026.
        let (mut targets, mut edges) = (vec![Target::Provider { provider_id }], Vec::new());
        for at in 1..=18 {
            let model_id = add_model(db, provider_id, &format!("m{at}"), &[gpu]).await;
            targets.push(Target::Model { model_id });
            edges.push((0, at));
        }
        for at in 19..=37 {
            let group = NewGroup {
                name: format!("g{at}"),
                user_ids: vec![alice],
            };
            let group_id = write(db, move |t| groups::create(t, NOW, ADMIN, &group)).await;
            let group_id = group_id.expect("a new group");
            targets.push(Target::Group { group_id });
            edges.push((at, 0));
        }
        let mut policy = policy("shared", &targets, &edges);
        for block in &mut policy.blocks[1..] {
            let limit = Some(Limit::Max(100.try_into().expect("above 0")));
            let settings = &mut block.settings;
            settings.counting = Counting::Shared;
            [settings.budget, settings.tokens_in, settings.tokens_out] = [limit; 3];
        }
        add_policy(db, policy).await.expect("valid");
        state.reload().await.expect("reloads");

        let places = Arc::clone(&state.limit_checks);
        let shared_places = Arc::clone(&state.shared.limit_checks);
        let taken = places.acquire_many(4).await.expect("never closed");
        let shared_taken = shared_places.acquire_many(8).await.expect("never closed");
        assert!(
            pin!(usage::place(&state)).now_or_never().is_some(),
            "busy limit checks do not block reports"
        );
        let asked = budgets(State(Arc::clone(&state)), Extension(identity(alice, 0)));
        let mut answer = pin!(asked);
        assert!(answer.as_mut().now_or_never().is_none(), "no place is free");
        drop(taken);
        assert!(
            answer.as_mut().now_or_never().is_none(),
            "waits for shared limit checks"
        );
        assert_eq!(state.limit_checks.available_permits(), 3);
        assert_eq!(state.shared.limit_checks.available_permits(), 0);
        drop(shared_taken);
        assert!(
            answer.as_mut().now_or_never().is_none(),
            "yields after the first batch of {YIELD_BATCH} models"
        );
        assert_eq!(state.limit_checks.available_permits(), 3);
        assert_eq!(state.shared.limit_checks.available_permits(), 7);
        assert_eq!(state.reports.available_permits(), 4);
        assert_eq!(state.shared.reports.available_permits(), 8);
        let finished = answer.as_mut().now_or_never();
        let Json(limits) = finished
            .expect("finishes on the second poll")
            .expect("the limits");
        let ids: HashSet<_> = limits.iter().map(|limit| &limit.id).collect();
        assert_eq!((limits.len(), ids.len()), (1000, 1000));
        assert_eq!(state.limit_checks.available_permits(), 4, "tenant free");
        assert_eq!(
            state.shared.limit_checks.available_permits(),
            8,
            "shared free"
        );

        let report_places = Arc::clone(&state.reports);
        let shared_report_places = Arc::clone(&state.shared.reports);
        let _reports = report_places.acquire_many(4).await.expect("never closed");
        let _shared_reports = shared_report_places
            .acquire_many(8)
            .await
            .expect("never closed");
        let again = budgets(State(Arc::clone(&state)), Extension(identity(alice, 0))).await;
        assert_eq!(again.expect("not blocked by reports").0.len(), 1000);
        assert_eq!(state.reports.available_permits(), 0);
        assert_eq!(state.shared.reports.available_permits(), 0);
    }

    #[tokio::test]
    async fn own_limits_reads_now_after_waiting_for_a_permit() {
        let dir = tempfile::tempdir().expect("temp dir");
        let state = state(&dir);
        let db = &state.db;
        let alice = add_user(db, "alice").await;
        let provider_id = add_provider(db, "local").await;
        let gpu = add_endpoint(db, provider_id, "gpu").await;
        add_model(db, provider_id, "m", &[gpu]).await;
        let targets = [
            Target::User { user_id: alice },
            Target::Provider { provider_id },
        ];
        let mut policy = policy("budget", &targets, &[(0, 1)]);
        "UTC".clone_into(&mut policy.timezone);
        let block = policy.blocks[0].id;
        policy.blocks[0].settings.budget = Some(Limit::Max(100.try_into().expect("above 0")));
        policy.blocks[1].settings.all_models = true;
        add_policy(db, policy).await.expect("valid");
        state.reload().await.expect("reloads");

        let of = Counted::Block {
            block,
            scope: Scope::User(alice),
        };
        let spent = Monthly {
            budget: 50_000,
            ..Monthly::default()
        };
        state
            .counters
            .restore(of, "2026-12".parse().expect("a month"), spent);

        let december: Timestamp = "2026-12-31T23:59:59Z".parse().expect("a time");
        let january: Timestamp = "2027-01-01T00:00:01Z".parse().expect("a time");
        let february: Timestamp = "2027-02-01T00:00:00Z".parse().expect("a time");
        let now_ms = AtomicI64::new(december.as_millisecond());
        let clock = || Timestamp::from_millisecond(now_ms.load(Ordering::Relaxed)).expect("valid");

        let places = Arc::clone(&state.limit_checks);
        let taken = places.acquire_many(4).await.expect("never closed");
        let alice = identity(alice, 0);
        let asked = own_limits(&state, &alice, clock);
        let mut answer = pin!(asked);
        assert!(answer.as_mut().now_or_never().is_none(), "waits for permit");

        // The month turns while the caller waits for a permit.
        now_ms.store(january.as_millisecond(), Ordering::Relaxed);
        drop(taken);
        let limits = answer.await.expect("the limits");
        assert_eq!(limits.len(), 1);
        assert_eq!(limits[0].used, 0, "reads January after the permit");
        assert_eq!(limits[0].resets_at, february.as_millisecond());
    }
}
