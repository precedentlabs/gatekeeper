//! What the endpoints of a provider list for a user's own token: which models a user is shown, and
//! whether a token is accepted.

use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{Duration, Instant},
};

use foldhash::HashMap;
use futures_util::{StreamExt as _, stream};
use http::StatusCode;
use moka::{ops::compute::Op, policy::EvictionPolicy, sync::Cache};
use serde::Serialize;
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore},
    task::spawn_blocking,
    time::timeout,
};
use tracing::Instrument as _;

use super::{Failure, PARALLEL, list, log};
use crate::{
    catalog::{AuthStyle, Credential, Endpoint, Model, Route, UserToken},
    error::ApiError,
    realm::Realm,
    state::{AppState, Globals, Snapshot, both_permits},
};

/// Someone waits for the answer.
const TIMEOUT: Duration = Duration::from_secs(5);
/// How long a list counts.
const KEPT: Duration = Duration::from_mins(5);
/// Bytes of all kept lists together.
const MAX_KEPT: u64 = 64 << 20;
/// What an entry takes besides the names, about.
const ENTRY: usize = 256;
/// How many keys are watched for a running fetch. It is more than can be asked for at once: if one
/// is forgotten too early, its list is fetched twice.
const MAX_TURNS: u64 = 10_000;

/// The row of the token, which names its value, and the endpoint.
type Key = (i64, i64);

/// The lists that answers share.
pub struct UserLists {
    kept: Cache<Key, Kept>,
    /// Whoever fetches the list of a key for an answer holds its one permit until the list is kept.
    /// That takes far less than the minute after which an unused one is forgotten.
    turns: Cache<Key, Arc<Semaphore>>,
}

#[derive(Clone)]
struct Kept {
    /// When the endpoint was asked.
    asked: Instant,
    listing: Listing,
}

#[derive(Clone)]
enum Listing {
    Names(Arc<Names>),
    /// The endpoint gave no list or only a part of it, which hides nothing.
    Unknown,
}

/// A list can have hundreds of thousands of names, so they share one allocation.
struct Names {
    text: String,
    /// Where each name starts and ends in `text`, in the order of the names.
    places: Box<[(usize, usize)]>,
}

/// Which models a user is shown.
pub struct Shown<'a> {
    live: &'a Snapshot,
    /// What the service offers now, which may be less than `live` knows.
    globals: Arc<Globals>,
    realm: Realm,
    user: i64,
    /// By endpoint. One that is not here is unknown.
    lists: HashMap<i64, Listing>,
}

/// What a provider says to a token.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Accepted,
    Refused,
    Unknown,
}

impl Default for UserLists {
    fn default() -> Self {
        Self {
            kept: Cache::builder()
                .max_capacity(MAX_KEPT)
                .weigher(|_, kept: &Kept| {
                    let names = match &kept.listing {
                        Listing::Names(names) => names.size(),
                        Listing::Unknown => 0,
                    };
                    (ENTRY + names).try_into().unwrap_or(u32::MAX)
                })
                // The default policy may refuse a new list, which would then be fetched each time.
                .eviction_policy(EvictionPolicy::lru())
                .time_to_live(KEPT)
                .build(),
            turns: Cache::builder()
                .max_capacity(MAX_TURNS)
                .eviction_policy(EvictionPolicy::lru())
                .time_to_idle(Duration::from_mins(1))
                .build(),
        }
    }
}

impl UserLists {
    fn get(&self, key: Key) -> Option<Listing> {
        self.kept.get(&key).map(|kept| kept.listing)
    }

    /// A list that was asked for later stays: a check does not wait for a running fetch.
    fn keep(&self, key: Key, new: Kept) {
        self.kept.entry(key).and_compute_with(|kept| match kept {
            Some(kept) if kept.value().asked > new.asked => Op::Nop,
            _ => Op::Put(new),
        });
    }
}

impl Names {
    /// Takes a while for a long list.
    fn new(names: &[String]) -> Self {
        let text = names.concat();
        let mut end = 0;
        let places = names.iter().map(|name| {
            let start = end;
            end += name.len();
            (start, end)
        });
        let mut places: Box<[_]> = places.collect();
        places.sort_unstable_by_key(|&(start, end)| text.get(start..end));
        Self { text, places }
    }

    fn contains(&self, name: &str) -> bool {
        let place = |&(start, end): &_| self.text.get(start..end).cmp(&Some(name));
        self.places.binary_search_by(place).is_ok()
    }

    fn size(&self) -> usize {
        self.text.capacity() + size_of_val(&*self.places)
    }
}

impl Shown<'_> {
    /// The one rule for every list of models. The user must have a path to the model. A request for
    /// a model that is not shown for its lists is sent all the same: the provider decides.
    pub fn shows(&self, model: &Model) -> bool {
        if !self.globals.is_offered(self.realm, model) {
            return false;
        }
        match self.live.user_token(self.user, model) {
            Ok(None) => return true,
            Ok(Some(_)) => {}
            Err(_) => return false,
        }
        let mut enabled = model.routes.iter().filter(|route| route.endpoint.enabled);
        let may_have = |route: &Route| match self.lists.get(&route.endpoint.id) {
            Some(Listing::Names(names)) => names.contains(&route.upstream_name),
            Some(Listing::Unknown) | None => true,
        };
        enabled.clone().next().is_none() || enabled.any(may_have)
    }
}

/// Finds out what the endpoints of the models that the user can reach list for the user's tokens.
///
/// Waits at most [`TIMEOUT`] for all that are not kept; a later one is unknown here. A request
/// already sent goes on and is kept for the next answers, one still waiting is not sent.
pub async fn shown<'a>(state: &Arc<AppState>, live: &'a Snapshot, user: i64) -> Shown<'a> {
    let models = live.catalog.models();
    let models = models.filter(|model| live.policy.can_use(user, model.id));
    let models = models.filter_map(|model| Some((&**model, live.user_token(user, model).ok()??)));
    let mut lists = HashMap::default();
    let mut missing = Vec::new();
    // The kept ones first: they must not wait behind slow endpoints.
    for (id, (endpoint, token)) in takers(models) {
        match state.user_lists.get((token.id, id)) {
            Some(listing) => {
                lists.insert(id, listing);
            }
            None => missing.push(fetch_once(state, endpoint, token)),
        }
    }
    let mut fetches = stream::iter(missing).buffer_unordered(PARALLEL);
    let all = async {
        while let Some((id, listing)) = fetches.next().await {
            lists.insert(id, listing);
        }
    };
    // What came in time counts.
    let _ = timeout(TIMEOUT, all).await;
    Shown {
        live,
        globals: state.shared.globals.load_full(),
        realm: state.realm,
        user,
        lists,
    }
}

/// Asks every endpoint that would get the user's token with a request for a published model of the
/// provider, now. `NotFound` without a usable token.
pub async fn check(
    state: &Arc<AppState>,
    live: &Snapshot,
    user_id: i64,
    provider_id: i64,
) -> Result<Outcome, ApiError> {
    let token = live.tokens.get(&(user_id, provider_id));
    let token = token.ok_or(ApiError::NotFound)?;
    let models = live.catalog.models();
    let models = models.filter(|model| model.provider_id == provider_id);
    let endpoints = takers(models.map(|model| (&**model, token)));
    let endpoints = endpoints.into_values();
    let requests: Vec<_> = endpoints
        .map(|(endpoint, token)| fetch(state, endpoint, token, None))
        .collect();
    let answers: Vec<_> = stream::iter(requests)
        .buffer_unordered(PARALLEL)
        // The names are not needed, and another endpoint may take seconds more.
        .map(|answer| answer.map(drop))
        .collect()
        .await;
    let is_refused = |answer: &Result<_, _>| matches!(answer, Err(Some(StatusCode::UNAUTHORIZED)));
    Ok(if answers.iter().any(is_refused) {
        Outcome::Refused
    } else if answers.iter().any(Result::is_ok) {
        Outcome::Accepted
    } else {
        // Also after a 403: a restricted key may be allowed to do anything but list models.
        Outcome::Unknown
    })
}

/// The endpoints that would get the user's token with a request for one of the models, by id. One
/// may serve many of them.
fn takers<'a>(
    models: impl Iterator<Item = (&'a Model, &'a Arc<UserToken>)>,
) -> BTreeMap<i64, (&'a Arc<Endpoint>, &'a Arc<UserToken>)> {
    models
        .flat_map(|(model, token)| model.routes.iter().map(move |r| (&r.endpoint, token)))
        .filter(|(endpoint, _)| endpoint.enabled && takes_token(endpoint))
        .map(|(endpoint, token)| (endpoint.id, (endpoint, token)))
        .collect()
}

fn takes_token(endpoint: &Endpoint) -> bool {
    matches!(endpoint.credential, Credential::PerUser(style) if style != AuthStyle::None)
}

/// The kept list, or one that is fetched now, with the id of the endpoint. Answers that need the
/// same list at once wait for one fetch; when the answer that would start it goes away before, the
/// next one does.
#[expect(
    clippy::significant_drop_tightening,
    reason = "the permit moves into the fetch, or is of no use to anyone once the list is kept"
)]
async fn fetch_once(
    state: &Arc<AppState>,
    endpoint: &Arc<Endpoint>,
    token: &Arc<UserToken>,
) -> (i64, Listing) {
    let (lists, key) = (&state.user_lists, (token.id, endpoint.id));
    let turn = lists.turns.get_with(key, || Arc::new(Semaphore::new(1)));
    // It is never closed.
    let turn = turn.acquire_owned().await.ok();
    if lists.get(key).is_none() {
        // It is kept, unless a check has brought a newer one.
        let _ = fetch(state, endpoint, token, turn).await;
    }
    (endpoint.id, lists.get(key).unwrap_or(Listing::Unknown))
}

/// What the endpoint lists for the token, or the status with which it refused. Why there is no list
/// is logged. Either is kept for the next answers.
///
/// The caller waits for a permit, so a client that left while waiting sends no token later. A task
/// then asks and holds the permit, and the `turn` of its key, until the list is parsed and kept,
/// which goes on although nobody waits for it. It is detached when the caller goes away and ends by
/// itself, after [`TIMEOUT`] and the parse at the latest.
async fn fetch(
    state: &Arc<AppState>,
    endpoint: &Arc<Endpoint>,
    token: &Arc<UserToken>,
    turn: Option<OwnedSemaphorePermit>,
) -> Result<Listing, Option<StatusCode>> {
    // It is never closed. The time for the answer starts with the permit.
    let permits = both_permits(&state.user_lists_at_once, &state.shared.user_lists_at_once).await;
    let (state, endpoint) = (Arc::clone(state), Arc::clone(endpoint));
    let token = Arc::clone(token);
    let task = async move {
        let _permits = (permits, turn);
        let asked = Instant::now();
        let answer = match list(&state, &endpoint, Some(&token), TIMEOUT).await {
            Ok(found) if found.is_complete => {
                let names = spawn_blocking(move || Names::new(&found.names)).await;
                Ok(names.map_or(Listing::Unknown, |names| Listing::Names(Arc::new(names))))
            }
            Ok(_) => Ok(Listing::Unknown),
            Err(failure) => {
                let status = match failure {
                    Failure::Refused(status) => Some(status),
                    Failure::NoAnswer(_) | Failure::NotPublic | Failure::NotAList => None,
                };
                log(&endpoint, Some(&token), failure);
                Err(status)
            }
        };
        let listing = answer.as_ref().map_or(Listing::Unknown, Listing::clone);
        let kept = Kept { asked, listing };
        state.user_lists.keep((token.id, endpoint.id), kept);
        answer
    };
    // The task fails only by a panic, and then there is no list.
    tokio::spawn(task.in_current_span())
        .await
        .unwrap_or(Err(None))
}

#[cfg(test)]
mod tests {
    use std::{net::Ipv4Addr, sync::Arc};

    use futures_util::FutureExt as _;
    use gk_policy::{Engine, PolicySet};
    use tempfile::TempDir;
    use tokio::{
        net::TcpListener,
        time::{Instant, advance, sleep},
    };

    use super::{
        super::tests::{Upstream, add},
        *,
    };
    use crate::{
        catalog::{ApiSet, Catalog, Kind},
        prices::Prices,
        server::testing::{Log, state},
        store::{
            providers::{self, EndpointUpdate, OnNewHost},
            testing::{
                ADMIN, add_endpoint_with, add_model, add_policy, add_user, endpoint, grant,
                require_tokens, set_token,
            },
        },
    };

    /// A user with the token `sk-alice` for a provider whose one endpoint is at `base_url`.
    struct Asking {
        state: Arc<AppState>,
        user: i64,
        provider: i64,
        _dir: TempDir,
    }

    impl Asking {
        async fn new(base_url: &str) -> Self {
            let dir = tempfile::tempdir().expect("temp dir");
            let state = state(&dir);
            let db = &state.db;
            let gpu = add(&state, base_url, |_| {}).await;
            let endpoint = db.read(move |conn| providers::endpoint(conn, gpu)).await;
            let provider = endpoint.expect("stored").provider_id;
            add_model(db, provider, "qwen", &[gpu]).await;
            let user = add_user(db, "alice").await;
            require_tokens(db, provider, OnNewHost::Keep).await;
            let set = set_token(db, &state.cipher, ADMIN, (user, provider), "sk-alice");
            set.await.expect("the switch is on");
            add_policy(db, grant(user, provider)).await.expect("valid");
            state.reload().await.expect("reloads");
            Self {
                state,
                user,
                provider,
                _dir: dir,
            }
        }

        async fn check(&self) -> Outcome {
            let live = self.state.live.load_full();
            let outcome = check(&self.state, &live, self.user, self.provider).await;
            outcome.expect("a token")
        }

        async fn keeps(&self, key: Key) {
            let deadline = Instant::now() + Duration::from_secs(10);
            while self.state.user_lists.get(key).is_none() {
                assert!(Instant::now() < deadline, "nothing kept");
                sleep(Duration::from_millis(5)).await;
            }
        }

        /// Whether the model of that name is shown.
        async fn sees(&self, name: &str) -> bool {
            let live = self.state.live.load_full();
            let model = live.catalog.by_name(name).expect("published");
            shown(&self.state, &live, self.user).await.shows(model)
        }
    }

    #[tokio::test]
    async fn a_failed_check_logs_ids_and_nothing_of_the_answer() {
        let (log, _logging) = Log::capture();
        let (upstream, base_url) = Upstream::start().await;
        let alice = Asking::new(&base_url).await;
        for (status, expected) in [(401, Outcome::Refused), (200, Outcome::Unknown)] {
            upstream.says(status, "SECRET sk-alice");
            assert_eq!(alice.check().await, expected, "{status}");
        }
        let log = log.text();
        assert_eq!(log.lines().count(), 2, "{log}");
        assert!(log.contains("endpoint=1 user_token=1 status=401"), "{log}");
        assert!(!log.contains("SECRET") && !log.contains("sk-"), "{log}");
    }

    /// It takes connections and never reads from them.
    async fn silent() -> (TcpListener, String) {
        let silent = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await;
        let silent = silent.expect("a free port");
        let address = silent.local_addr().expect("bound");
        (silent, format!("http://{address}/v1"))
    }

    #[tokio::test]
    async fn an_endpoint_that_is_silent_for_five_seconds_says_nothing() {
        // A line first logged on a thread that nobody captures can stay off for the others.
        let (_log, _logging) = Log::capture();
        let (_silent, base_url) = silent().await;
        let alice = Asking::new(&base_url).await;
        tokio::time::pause();
        let start = Instant::now();
        assert_eq!(alice.check().await, Outcome::Unknown);
        let took = start.elapsed();
        assert_eq!(took.as_secs(), 5, "{took:?}");
    }

    #[tokio::test]
    async fn only_the_first_answer_waits_for_a_silent_endpoint() {
        let (_log, _logging) = Log::capture();
        let (silent, base_url) = silent().await;
        let alice = Asking::new(&base_url).await;
        let permits = Arc::clone(&alice.state.user_lists_at_once);
        let all = permits.acquire_many(16).await.expect("never closed");
        tokio::time::pause();
        let start = Instant::now();
        let first = async {
            assert!(alice.sees("qwen").await);
            start.elapsed().as_secs()
        };
        // The endpoint is asked after 2 s, so its 5 s end after those of the answer.
        let release = async {
            advance(Duration::from_secs(2)).await;
            drop(all);
        };
        assert_eq!(tokio::join!(first, release).0, 5);
        // This one waits for the same fetch, and the third for nothing.
        for _ in 0..2 {
            assert!(alice.sees("qwen").await);
            assert_eq!(start.elapsed().as_secs(), 7);
        }
        let asked = timeout(TIMEOUT, silent.accept()).await;
        asked.expect("asked once").expect("accepts");
        assert!(silent.accept().now_or_never().is_none(), "asked again");
    }

    #[tokio::test]
    async fn a_known_list_counts_beside_silent_endpoints() {
        let (_log, _logging) = Log::capture();
        let (upstream, base_url) = Upstream::start().await;
        upstream.says(200, r#"{"data":[{"id":"other"}]}"#);
        let (_silent, silent_url) = silent().await;
        // The endpoint of `qwen` is silent.
        let alice = Asking::new(&silent_url).await;
        let (db, provider) = (&alice.state.db, alice.provider);
        let add_at = async |name: &'static str, base_url: &'static str| {
            let new = EndpointUpdate {
                base_url,
                auth_style: AuthStyle::Bearer,
                ..endpoint(name)
            };
            add_endpoint_with(db, provider, new).await
        };
        let silent_url: &str = silent_url.leak();
        let mut silent_ones = Vec::new();
        for name in [
            "s1", "s2", "s3", "s4", "s5", "s6", "s7", "s8", "s9", "s10", "s11", "s12",
        ] {
            silent_ones.push((name, add_at(name, silent_url).await));
        }
        // The last in the order of the endpoints.
        let known = add_at("known", base_url.leak()).await;
        add_model(db, provider, "llama", &[known]).await;
        alice.state.reload().await.expect("reloads");
        // The clock may run ahead once the list has come. It is of the first token.
        let arrives = async {
            alice.keeps((1, known)).await;
            tokio::time::pause();
        };
        let (sees_it, ()) = tokio::join!(alice.sees("llama"), arrives);
        assert!(!sees_it, "it came in time");
        // The silent one is given up, so it takes no permit any more.
        alice.keeps((1, 1)).await;
        tokio::time::resume();

        // More than are asked at once.
        for (name, id) in silent_ones {
            add_model(db, provider, name, &[id]).await;
        }
        alice.state.reload().await.expect("reloads");
        tokio::time::pause();
        // The answer is polled first, so it has asked by then.
        let meanwhile = async {
            advance(Duration::from_secs(1)).await;
            let free = alice.state.user_lists_at_once.available_permits();
            assert_eq!(free, 8, "eight are asked at once");
        };
        let (sees_it, ()) = tokio::join!(alice.sees("llama"), meanwhile);
        assert!(!sees_it, "it was kept");
        assert_eq!(upstream.requests(), 1);
    }

    #[tokio::test]
    async fn answers_at_the_same_time_share_a_fetch_that_outlives_them() {
        let (upstream, base_url) = Upstream::start().await;
        let alice = Asking::new(&base_url).await;
        upstream.says(200, r#"{"data":[{"id":"other"}]}"#);
        // The first leaves after it has asked.
        assert_eq!(alice.sees("qwen").now_or_never(), None);
        let both = tokio::join!(alice.sees("qwen"), alice.sees("qwen"));
        assert_eq!(both, (false, false));
        assert_eq!(upstream.requests(), 1);
    }

    #[test]
    fn a_kept_list_weighs_what_it_takes_and_gives_way_to_a_later_one_only() {
        let lists = UserLists::default();
        let asked = Instant::now().into_std();
        let later = asked + Duration::from_secs(1);
        let names = |name: &str| Listing::Names(Arc::new(Names::new(&vec![name.to_owned(); 1000])));
        for (asked, name) in [(later, "b"), (asked, "a")] {
            let listing = names(name);
            lists.keep((1, 1), Kept { asked, listing });
            let Some(Listing::Names(kept)) = lists.get((1, 1)) else {
                panic!("a list of names")
            };
            assert!(kept.contains("b") && !kept.contains("a"), "{name}");
        }
        lists.kept.run_pending_tasks();
        // Each name has a byte of text and its place.
        assert!(lists.kept.weighted_size() >= 17_000);
    }

    #[test]
    fn a_model_is_hidden_when_no_enabled_endpoint_may_have_it() {
        const ON: bool = true;
        const OFF: bool = false;
        let with = || Some(["z", "", "m", "a"].as_slice());
        let without = || Some(["mm", "M", "l"].as_slice());
        let unknown = || None;
        let cases = [
            ("listed", vec![(ON, with())], true),
            ("not listed", vec![(ON, without())], false),
            ("an empty list", vec![(ON, Some([].as_slice()))], false),
            ("unknown", vec![(ON, unknown())], true),
            ("one unknown", vec![(ON, without()), (ON, unknown())], true),
            ("one with", vec![(ON, without()), (ON, with())], true),
            ("none with", vec![(ON, without()), (ON, without())], false),
            (
                "with, disabled",
                vec![(ON, without()), (OFF, with())],
                false,
            ),
            ("all disabled", vec![(OFF, without())], true),
            ("no endpoint", vec![], true),
        ];
        let token = UserToken::new(1, "sk-alice").expect("valid");
        let live = Snapshot {
            policy: Engine::compile(&PolicySet::default()),
            catalog: Catalog::default(),
            tokens: std::iter::once(((1, 1), Arc::new(token))).collect(),
            warn_percent: 80,
            block_names: HashMap::default(),
            mirrored: Vec::new(),
        };
        for (case, endpoints, expected) in cases {
            let known = (0..).zip(&endpoints).filter_map(|(id, (_, names))| {
                let names: Vec<_> = names.as_ref()?.iter().map(|&n| n.to_owned()).collect();
                Some((id, Listing::Names(Arc::new(Names::new(&names)))))
            });
            let lists = known.collect();
            let routes = (0..).zip(&endpoints).map(|(id, &(enabled, _))| Route {
                endpoint: Arc::new(Endpoint {
                    id,
                    name: "gpu".into(),
                    kind: Kind::Custom,
                    base_url: "http://gpu/v1".parse().expect("a URL"),
                    credential: Credential::PerUser(AuthStyle::Bearer),
                    apis: ApiSet::default(),
                    priority: 0,
                    weight: 1,
                    max_running: None,
                    enabled,
                }),
                upstream_name: "m".into(),
            });
            let mut model = Model {
                id: 1,
                provider_id: 1,
                public_name: "public".into(),
                display_name: "".into(),
                description: "".into(),
                provider: "local".into(),
                per_user_token: true,
                prices: Prices::default(),
                routes: routes.collect(),
                global: None,
            };
            let mut shown = Shown {
                live: &live,
                globals: Arc::default(),
                realm: Realm::Tenant(1),
                user: 1,
                lists,
            };
            assert_eq!(shown.shows(&model), expected, "{case}");
            shown.user = 2;
            assert!(!shown.shows(&model), "{case}: without a token");
            model.per_user_token = false;
            assert!(shown.shows(&model), "{case}: no token needed");
        }
    }
}
