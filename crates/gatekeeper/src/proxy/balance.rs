//! Decides which endpoint serves a request, and lets requests wait for a free slot.
//!
//! One lock covers slots, health, pins and queues, and no waiting request can be served at the
//! moment it is released: everything that can change what a waiting request gets (a freed slot, a
//! change of health, a moved pin, a new catalog) serves the queue before it lets go of the lock.
//! The end of an unhealthy endpoint's pause is such a change too. It takes effect under the lock,
//! when a new request or the timer of a waiting one finds that the time has come.

use std::{
    collections::BTreeMap,
    hash::{DefaultHasher, Hash as _, Hasher as _},
    num::NonZeroU32,
    sync::Arc,
    time::Duration,
};

use foldhash::{HashMap, HashMapExt as _};
use gk_policy::Qos;
use moka::sync::Cache;
use parking_lot::Mutex;
use tokio::{
    sync::oneshot,
    time::{Instant, timeout_at},
};

use super::session_key::SessionKey;
use crate::catalog::{Api, Catalog, Model};

const FAILURES_UNTIL_UNHEALTHY: u8 = 3;
/// How long an unhealthy endpoint is left alone before one request may try it.
const UNHEALTHY: Duration = Duration::from_secs(30);
/// Requests waiting per provider.
const MAX_WAITING: usize = 256;
/// Sessions remembered; the least used ones go first.
const MAX_PINS: u64 = 100_000;

/// What a request needs.
pub struct Want<'a> {
    pub user: i64,
    pub model: &'a Model,
    pub api: Api,
    pub session: Option<SessionKey>,
    /// The only endpoint that can serve it.
    pub forced: Option<i64>,
    /// Endpoints that already failed this request.
    pub tried: &'a [i64],
    /// When the request arrived; the same for all attempts.
    pub arrived: Instant,
}

/// The endpoint chosen for a request.
pub struct Pick {
    /// Index into the model's routes.
    pub route: usize,
    /// An earlier request of the session was sent there, so its prompt cache may be there too.
    pub was_pinned: bool,
    pub lease: Lease,
}

/// Holds the slot of a running request; dropping it hands the slot to the first request waiting
/// for it.
pub struct Lease {
    balancer: Arc<Balancer>,
    grant: Grant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoSlot {
    /// No healthy endpoint can serve the request.
    NoEndpoint,
    /// All that can are full.
    Busy,
}

/// The present state of an endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Load {
    pub running: u32,
    pub healthy: bool,
}

pub struct Balancer(Mutex<Inner>);

struct Inner {
    pool: Pool,
    /// By provider.
    queues: HashMap<i64, BTreeMap<Turn, Waiter>>,
    last_turn: u64,
}

/// Position in a queue: by class, then by arrival. The number only tells equals apart.
type Turn = (Qos, Instant, u64);

struct Waiter {
    ask: Ask,
    candidates: Vec<Candidate>,
    /// The receiver lives as long as the waiter is in the queue.
    answer: oneshot::Sender<Answer>,
}

type Answer = Result<Grant, NoSlot>;

/// A slot that was taken. It must end up in a [`Lease`] or in [`Inner::release`].
#[derive(Clone, Copy)]
struct Grant {
    route: usize,
    was_pinned: bool,
    endpoint: i64,
    takes_slot: bool,
    /// Set if this is the one request that tries an unhealthy endpoint.
    trial: Option<u64>,
}

struct Pool {
    /// Those of the current catalog, and removed ones that still have requests running.
    endpoints: HashMap<i64, Endpoint>,
    pins: Cache<PinKey, Pin>,
    last_trial: u64,
}

struct Endpoint {
    provider: i64,
    /// In the catalog and enabled.
    available: bool,
    max_running: Option<NonZeroU32>,
    running: u32,
    health: Health,
}

enum Health {
    Up {
        failures: u8,
    },
    Down {
        /// The end of the pause; `None` once it is over, see [`Pool::end_pauses`].
        retry_at: Option<Instant>,
        /// The request that tries the endpoint now.
        trial: Option<u64>,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct PinKey {
    user: i64,
    model: i64,
    session: SessionKey,
}

#[derive(Clone, Copy)]
struct Pin {
    endpoint: i64,
    /// When the request that set it arrived.
    arrived: Instant,
}

#[derive(Clone, Copy)]
struct Ask {
    pin: Option<PinKey>,
    arrived: Instant,
    takes_slot: bool,
}

/// A route that could serve a request if its endpoint is available, healthy and free.
#[derive(Clone, Copy)]
struct Candidate {
    route: usize,
    endpoint: i64,
    priority: i64,
    weight: u32,
}

impl Want<'_> {
    fn ask(&self, takes_slot: bool) -> Ask {
        Ask {
            pin: self.session.map(|session| PinKey {
                user: self.user,
                model: self.model.id,
                session,
            }),
            arrived: self.arrived,
            takes_slot,
        }
    }

    fn candidates(&self) -> impl Iterator<Item = Candidate> + Clone {
        let routes = self.model.routes.iter().enumerate();
        routes.filter_map(|(route, to)| {
            let endpoint = &to.endpoint;
            let suits = endpoint.apis.contains(self.api)
                && self.forced.is_none_or(|forced| forced == endpoint.id)
                && !self.tried.contains(&endpoint.id);
            suits.then_some(Candidate {
                route,
                endpoint: endpoint.id,
                priority: endpoint.priority,
                weight: endpoint.weight,
            })
        })
    }
}

impl Balancer {
    /// Knows no endpoint until the first [`Self::refresh`]. A session without requests for
    /// `session_idle` loses its pin.
    pub fn new(session_idle: Duration) -> Self {
        Self(Mutex::new(Inner {
            pool: Pool {
                endpoints: HashMap::new(),
                pins: Cache::builder()
                    .max_capacity(MAX_PINS)
                    .time_to_idle(session_idle)
                    .build(),
                last_trial: 0,
            },
            queues: HashMap::new(),
            last_turn: 0,
        }))
    }

    /// Waits for a slot by class, then by arrival, until `deadline`. Dropping the future leaves the
    /// queue.
    pub async fn acquire(
        self: &Arc<Self>,
        want: &Want<'_>,
        qos: Qos,
        deadline: Instant,
    ) -> Result<Pick, NoSlot> {
        let answer = match self.enter(want, qos) {
            Ok(waiting) => waiting.answer(deadline).await,
            Err(answer) => answer,
        };
        self.pick(answer)
    }

    /// Never waits. Without `slot`, the request does not count as running, a full endpoint can
    /// serve it too, and it leaves the session's pin alone.
    pub fn try_pick(self: &Arc<Self>, want: &Want<'_>, slot: bool) -> Result<Pick, NoSlot> {
        let answer = self.0.lock().place(want, slot);
        self.pick(answer.unwrap_or(Err(NoSlot::Busy)))
    }

    /// Whether a request reached the endpoint: `false` after a connect error or a 502, 503 or 504.
    pub fn report(&self, endpoint: i64, up: bool, now: Instant) {
        let mut inner = self.0.lock();
        let Some(state) = inner.pool.endpoints.get_mut(&endpoint) else {
            return; // removed meanwhile
        };
        let was_up = state.is_healthy();
        state.health = match state.health {
            _ if up => Health::Up { failures: 0 },
            Health::Up { failures } if failures + 1 < FAILURES_UNTIL_UNHEALTHY => Health::Up {
                failures: failures + 1,
            },
            Health::Up { .. } => Health::Down {
                retry_at: Some(now + UNHEALTHY),
                trial: None,
            },
            Health::Down { trial, .. } => Health::Down {
                retry_at: Some(now + UNHEALTHY),
                trial,
            },
        };
        if state.is_healthy() != was_up {
            let provider = state.provider;
            inner.serve(provider);
        }
    }

    /// An endpoint that is not in the catalog is idle and healthy.
    pub fn load(&self, endpoint: i64) -> Load {
        self.0.lock().pool.endpoints.get(&endpoint).map_or(
            Load {
                running: 0,
                healthy: true,
            },
            |endpoint| Load {
                running: endpoint.running,
                healthy: endpoint.is_healthy(),
            },
        )
    }

    /// How many requests wait for an endpoint of the provider.
    pub fn waiting(&self, provider: i64) -> usize {
        self.0.lock().queues.get(&provider).map_or(0, BTreeMap::len)
    }

    /// Takes over the endpoints of `catalog`. Call it before requests see the new catalog: an
    /// endpoint that is not known here is not used. Requests that wait for a removed or disabled
    /// endpoint go elsewhere or fail; a raised limit lets some of them start.
    pub fn refresh(&self, catalog: &Catalog) {
        let mut inner = self.0.lock();
        let endpoints = &mut inner.pool.endpoints;
        for endpoint in endpoints.values_mut() {
            endpoint.available = false;
        }
        for model in catalog.models() {
            for route in &model.routes {
                let endpoint = endpoints.entry(route.endpoint.id).or_insert(Endpoint {
                    provider: model.provider_id,
                    available: false,
                    max_running: None,
                    running: 0,
                    health: Health::Up { failures: 0 },
                });
                endpoint.available = route.endpoint.enabled;
                endpoint.max_running = route.endpoint.max_running;
            }
        }
        endpoints.retain(|_, endpoint| endpoint.is_needed());
        let providers: Vec<i64> = inner.queues.keys().copied().collect();
        for provider in providers {
            inner.serve(provider);
        }
    }

    /// Answers at once if possible, else joins the queue.
    fn enter(&self, want: &Want<'_>, qos: Qos) -> Result<Waiting<'_>, Answer> {
        let mut inner = self.0.lock();
        if let Some(answer) = inner.place(want, true) {
            return Err(answer);
        }
        inner.last_turn += 1;
        let turn = (qos, want.arrived, inner.last_turn);
        let provider = want.model.provider_id;
        let queue = inner.queues.entry(provider).or_default();
        if queue.len() == MAX_WAITING {
            return Err(Err(NoSlot::Busy));
        }
        let (sender, answer) = oneshot::channel();
        let waiter = Waiter {
            ask: want.ask(true),
            candidates: want.candidates().collect(),
            answer: sender,
        };
        queue.insert(turn, waiter);
        drop(inner);
        Ok(Waiting {
            balancer: self,
            provider,
            turn,
            answer,
        })
    }

    fn pick(self: &Arc<Self>, answer: Answer) -> Result<Pick, NoSlot> {
        answer.map(|grant| Pick {
            route: grant.route,
            was_pinned: grant.was_pinned,
            lease: Lease {
                balancer: Arc::clone(self),
                grant,
            },
        })
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.balancer.0.lock().release(self.grant);
    }
}

/// A request in the queue. Dropping it leaves the queue and gives back a slot that was handed over
/// but not picked up.
struct Waiting<'a> {
    balancer: &'a Balancer,
    provider: i64,
    turn: Turn,
    answer: oneshot::Receiver<Answer>,
}

impl Waiting<'_> {
    async fn answer(mut self, deadline: Instant) -> Answer {
        let inner = &self.balancer.0;
        loop {
            let recovery = inner.lock().next_recovery(self.provider, self.turn);
            let until = recovery.map_or(deadline, |at| at.min(deadline));
            match timeout_at(until, &mut self.answer).await {
                Ok(answer) => return answer.unwrap_or(Err(NoSlot::Busy)),
                Err(_) if until == deadline => return Err(NoSlot::Busy),
                Err(_) => inner.lock().serve_recovered(self.provider),
            }
        }
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        let mut inner = self.balancer.0.lock();
        let queue = inner.queues.get_mut(&self.provider);
        // Leaving the queue and being answered exclude each other, because both hold the lock.
        if queue.and_then(|queue| queue.remove(&self.turn)).is_none()
            && let Ok(Ok(grant)) = self.answer.try_recv()
        {
            inner.release(grant);
        }
    }
}

impl Inner {
    /// When the next pause of an endpoint that could serve a waiting request ends; in the past if
    /// nobody has ended it yet. An endpoint that fails later is not due before the request's own
    /// deadline.
    fn next_recovery(&self, provider: i64, turn: Turn) -> Option<Instant> {
        let waiter = self.queues.get(&provider)?.get(&turn)?;
        let endpoints = waiter.candidates.iter();
        endpoints
            .filter_map(|to| match self.pool.endpoints.get(&to.endpoint)?.health {
                Health::Down { retry_at, .. } => retry_at,
                Health::Up { .. } => None,
            })
            .min()
    }

    /// Answers a request that is not in the queue; `None` if it would have to wait.
    fn place(&mut self, want: &Want<'_>, takes_slot: bool) -> Option<Answer> {
        let provider = want.model.provider_id;
        self.serve_recovered(provider);
        let ask = want.ask(takes_slot);
        let answer = self.pool.place(ask, want.candidates())?;
        // It may have moved the pin of a waiting request to an endpoint with a free slot.
        if takes_slot && ask.pin.is_some() && answer.is_ok_and(|grant| !grant.was_pinned) {
            self.serve(provider);
        }
        Some(answer)
    }

    /// Lets the waiting requests go first when the pause of an endpoint is over.
    fn serve_recovered(&mut self, provider: i64) {
        if self.pool.end_pauses(provider) {
            self.serve(provider);
        }
    }

    /// Answers every waiting request that no longer has to wait, in the order of their turns.
    fn serve(&mut self, provider: i64) {
        self.pool.end_pauses(provider);
        let Some(queue) = self.queues.get_mut(&provider) else {
            return;
        };
        // From the start each time, because an answer can also move the pin of an earlier one.
        while let Some((turn, answer)) = queue.iter().find_map(|(&turn, waiter)| {
            let candidates = waiter.candidates.iter().copied();
            let answer = self.pool.place(waiter.ask, candidates)?;
            Some((turn, answer))
        }) {
            if let Some(waiter) = queue.remove(&turn) {
                _ = waiter.answer.send(answer); // the receiver is alive, see `Waiter::answer`
            }
        }
    }

    fn release(&mut self, grant: Grant) {
        let Some(endpoint) = self.pool.endpoints.get_mut(&grant.endpoint) else {
            return; // removed, and the request held no slot
        };
        if grant.takes_slot {
            endpoint.running -= 1;
        }
        // Without a report, for example because the client left, the next request may try.
        if let Health::Down { trial, .. } = &mut endpoint.health
            && *trial == grant.trial
        {
            *trial = None;
        }
        let provider = endpoint.provider;
        if !endpoint.is_needed() {
            self.pool.endpoints.remove(&grant.endpoint);
        }
        self.serve(provider);
    }
}

impl Endpoint {
    const fn is_healthy(&self) -> bool {
        matches!(self.health, Health::Up { .. })
    }

    const fn is_needed(&self) -> bool {
        self.available || self.running > 0
    }

    fn has_room(&self, takes_slot: bool) -> bool {
        !takes_slot || self.max_running.is_none_or(|max| self.running < max.get())
    }

    /// Healthy, even if full, or due for a trial. One that is due but full is not worth waiting for.
    fn is_usable(&self, takes_slot: bool) -> bool {
        self.available
            && match self.health {
                Health::Up { .. } => true,
                Health::Down { retry_at, trial } => {
                    trial.is_none() && retry_at.is_none() && self.has_room(takes_slot)
                }
            }
    }
}

impl Pool {
    /// Makes the provider's endpoints whose pause is over due for a trial. `true` if there are any
    /// new ones: then the queue must be served.
    fn end_pauses(&mut self, provider: i64) -> bool {
        let now = Instant::now();
        let mut ended = false;
        for endpoint in self.endpoints.values_mut() {
            if endpoint.provider == provider
                && let Health::Down { retry_at, .. } = &mut endpoint.health
            {
                ended |= retry_at.take_if(|at| *at <= now).is_some();
            }
        }
        ended
    }

    /// Takes a slot of the pinned endpoint, or of the best one of the first priority number that
    /// has a usable one. `None`: wait.
    fn place(
        &mut self,
        ask: Ask,
        candidates: impl Iterator<Item = Candidate> + Clone,
    ) -> Option<Answer> {
        let pin = ask.pin.and_then(|key| self.pins.get(&key));
        let usable = candidates.filter_map(|to| {
            let endpoint = self.endpoints.get(&to.endpoint)?;
            let usable = endpoint.is_usable(ask.takes_slot);
            usable.then_some((to, endpoint))
        });
        let has_room = |&(_, endpoint): &(Candidate, &Endpoint)| endpoint.has_room(ask.takes_slot);
        let pinned = pin.and_then(|pin| usable.clone().find(|(to, _)| to.endpoint == pin.endpoint));
        let chosen = if let Some(pinned) = pinned {
            Some(pinned).filter(has_room)
        } else {
            let Some(priority) = usable.clone().map(|(to, _)| to.priority).min() else {
                return Some(Err(NoSlot::NoEndpoint));
            };
            let session = ask.pin.map(|key| key.session);
            usable
                .filter(|(to, _)| to.priority == priority)
                .filter(has_room)
                .min_by(|(a, at_a), (b, at_b)| {
                    // (running + 1) / weight, without the division
                    let a_load = (u64::from(at_a.running) + 1) * u64::from(b.weight);
                    let b_load = (u64::from(at_b.running) + 1) * u64::from(a.weight);
                    let tie =
                        || rendezvous(session, a.endpoint).cmp(&rendezvous(session, b.endpoint));
                    a_load.cmp(&b_load).then_with(tie)
                })
        };
        let (to, _) = chosen?;

        if ask.takes_slot
            && let Some(key) = ask.pin
            // A request does not undo what a later one has found out.
            && pin.is_none_or(|pin| pin.endpoint != to.endpoint && pin.arrived <= ask.arrived)
        {
            self.pins.insert(
                key,
                Pin {
                    endpoint: to.endpoint,
                    arrived: ask.arrived,
                },
            );
        }
        let trial = self.take(to.endpoint, ask.takes_slot);
        Some(Ok(Grant {
            route: to.route,
            was_pinned: pin
                .is_some_and(|pin| pin.endpoint == to.endpoint && pin.arrived < ask.arrived),
            endpoint: to.endpoint,
            takes_slot: ask.takes_slot,
            trial,
        }))
    }

    /// Counts the request, and returns its trial number if the endpoint is unhealthy.
    fn take(&mut self, endpoint: i64, takes_slot: bool) -> Option<u64> {
        let endpoint = self.endpoints.get_mut(&endpoint)?;
        endpoint.running += u32::from(takes_slot);
        let Health::Down { trial, .. } = &mut endpoint.health else {
            return None;
        };
        self.last_trial += 1;
        *trial = Some(self.last_trial);
        *trial
    }
}

/// Spreads sessions over equally loaded endpoints, each session always to the same one.
fn rendezvous(session: Option<SessionKey>, endpoint: i64) -> u64 {
    let mut hasher = DefaultHasher::new();
    (session, endpoint).hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use std::{
        pin::pin,
        sync::atomic::{AtomicU32, Ordering},
    };

    use futures_util::{FutureExt as _, poll};
    use tokio::{task::JoinSet, time::advance};

    use super::*;
    use crate::{
        catalog::{self, ApiSet, Credential, Kind, Route},
        prices::Prices,
    };

    const SECOND: Duration = Duration::from_secs(1);
    const WAIT: Duration = Duration::from_secs(30);
    const PROVIDER: i64 = 77;

    #[derive(Clone, Copy)]
    struct Server {
        id: i64,
        priority: i64,
        weight: u32,
        max: u32, // 0 is unlimited
        enabled: bool,
    }

    /// An endpoint with one slot.
    const fn server(id: i64) -> Server {
        Server {
            id,
            priority: 0,
            weight: 1,
            max: 1,
            enabled: true,
        }
    }

    const fn unlimited(id: i64) -> Server {
        Server {
            max: 0,
            ..server(id)
        }
    }

    fn catalog(servers: &[Server]) -> Catalog {
        let routes = servers.iter().map(|server| Route {
            endpoint: Arc::new(catalog::Endpoint {
                id: server.id,
                name: "e".into(),
                kind: Kind::Vllm,
                base_url: "http://upstream/v1".parse().expect("a URL"),
                credential: Credential::None,
                apis: ApiSet::from(vec![Api::Chat]),
                priority: server.priority,
                weight: server.weight,
                max_running: NonZeroU32::new(server.max),
                enabled: server.enabled,
            }),
            upstream_name: "u".into(),
            prices: Prices::default(),
        });
        let model = Model {
            id: 5,
            provider_id: PROVIDER,
            public_name: "m".into(),
            display_name: "m".into(),
            description: "".into(),
            provider: "p".into(),
            per_user_token: false,
            routes: routes.collect(),
        };
        std::iter::once(model).collect()
    }

    struct Setup {
        balancer: Arc<Balancer>,
        catalog: Catalog,
    }

    impl Setup {
        fn new(servers: &[Server]) -> Self {
            Self::with_idle(servers, Duration::from_secs(3600))
        }

        fn with_idle(servers: &[Server], session_idle: Duration) -> Self {
            let balancer = Arc::new(Balancer::new(session_idle));
            let catalog = catalog(servers);
            balancer.refresh(&catalog);
            Self { balancer, catalog }
        }

        /// A request that arrives now.
        fn want(&self, session: &str) -> Want<'_> {
            Want {
                user: 1,
                model: self.catalog.by_name("m").expect("published"),
                api: Api::Chat,
                session: (!session.is_empty()).then(|| SessionKey::named(session.as_bytes())),
                forced: None,
                tried: &[],
                arrived: Instant::now(),
            }
        }

        async fn acquire(&self, want: &Want<'_>, qos: Qos) -> Result<Pick, NoSlot> {
            let deadline = want.arrived + WAIT;
            self.balancer.acquire(want, qos, deadline).await
        }

        /// What a request gets without waiting.
        fn now(&self, want: &Want<'_>) -> Result<Pick, NoSlot> {
            let acquired = self.acquire(want, Qos::Normal).now_or_never();
            acquired.unwrap_or(Err(NoSlot::Busy))
        }

        fn fail(&self, endpoint: i64, times: u32) {
            for _ in 0..times {
                self.balancer.report(endpoint, false, Instant::now());
            }
        }

        fn running(&self, endpoint: i64) -> u32 {
            self.balancer.load(endpoint).running
        }

        fn waiting(&self) -> usize {
            self.balancer.waiting(PROVIDER)
        }
    }

    /// The endpoint, and whether the session was pinned to it.
    fn shown(pick: &Result<Pick, NoSlot>) -> Result<(i64, bool), NoSlot> {
        let pick = pick.as_ref().map_err(|&error| error)?;
        Ok((pick.lease.grant.endpoint, pick.was_pinned))
    }

    fn endpoint(pick: &Result<Pick, NoSlot>) -> Result<i64, NoSlot> {
        shown(pick).map(|(endpoint, _)| endpoint)
    }

    #[tokio::test(start_paused = true)]
    async fn load_follows_the_weights_and_drops_with_the_lease() {
        let heavy = Server {
            weight: 3,
            ..unlimited(2)
        };
        let setup = Setup::new(&[unlimited(1), heavy]);
        let picks: Vec<_> = (0..40).map(|_| setup.now(&setup.want(""))).collect();
        assert_eq!([setup.running(1), setup.running(2)], [10, 30]);
        let first = picks[0].as_ref().expect("a slot");
        let model = setup.catalog.by_name("m").expect("published");
        assert_eq!(
            model.routes[first.route].endpoint.id,
            first.lease.grant.endpoint
        );
        drop(picks);
        assert_eq!([setup.running(1), setup.running(2)], [0, 0]);
    }

    #[tokio::test(start_paused = true)]
    async fn only_suitable_endpoints_of_the_first_priority_are_used() {
        let spare = Server {
            priority: 1,
            ..unlimited(3)
        };
        let off = Server {
            enabled: false,
            ..unlimited(1)
        };
        let setup = Setup::new(&[spare, off, unlimited(2)]);
        for (tried, forced, api, expected) in [
            (&[][..], None, Api::Chat, Ok(2)),
            (&[2], None, Api::Chat, Ok(3)),
            (&[2, 3], None, Api::Chat, Err(NoSlot::NoEndpoint)),
            (&[], Some(3), Api::Chat, Ok(3)),
            (&[], Some(1), Api::Chat, Err(NoSlot::NoEndpoint)),
            (&[3], Some(3), Api::Chat, Err(NoSlot::NoEndpoint)),
            (&[], None, Api::Rerank, Err(NoSlot::NoEndpoint)),
        ] {
            let want = Want {
                api,
                forced,
                tried,
                ..setup.want("")
            };
            let case = format!("{tried:?} {forced:?} {api:?}");
            assert_eq!(endpoint(&setup.now(&want)), expected, "{case}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn sessions_spread_and_each_keeps_its_endpoint() {
        let setup = Setup::new(&[unlimited(1), unlimited(2)]);
        let mut used = HashMap::new();
        for session in 0..20 {
            let session = format!("s{session}");
            let first = shown(&setup.now(&setup.want(&session))).expect("a slot");
            assert!(!first.1, "{session}: the first request is not pinned");
            // Now the other endpoint is the less loaded one.
            let forced = Want {
                forced: Some(first.0),
                ..setup.want("")
            };
            let _load = setup.now(&forced);
            advance(SECOND).await;
            let next = shown(&setup.now(&setup.want(&session)));
            assert_eq!(next, Ok((first.0, true)), "{session}");
            *used.entry(first.0).or_insert(0) += 1;
        }
        assert_eq!(used.len(), 2, "{used:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn pins_belong_to_one_user_and_expire() {
        for (idle, user, expected) in [(3600, 1, 1), (3600, 2, 2), (0, 1, 2)] {
            let setup = Setup::with_idle(&[unlimited(1), unlimited(2)], Duration::from_secs(idle));
            let pinned = Want {
                forced: Some(1),
                ..setup.want("s")
            };
            let _load = setup.now(&pinned);
            advance(SECOND).await;
            let want = Want {
                user,
                ..setup.want("s")
            };
            assert_eq!(
                endpoint(&setup.now(&want)),
                Ok(expected),
                "{idle} s, user {user}"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_moved_session_stays_where_it_went() {
        let setup = Setup::new(&[unlimited(1), unlimited(2)]);
        let want = setup.want("s");
        let (first, _) = shown(&setup.now(&want)).expect("a slot");
        let retry = Want {
            tried: &[first],
            ..want
        };
        let moved = shown(&setup.now(&retry)).expect("a slot");
        assert_eq!(moved, (3 - first, false));
        for _ in 0..3 {
            advance(SECOND).await;
            assert_eq!(shown(&setup.now(&setup.want("s"))), Ok((moved.0, true)));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_older_request_does_not_move_a_later_pin() {
        let setup = Setup::new(&[unlimited(1), unlimited(2), unlimited(3)]);
        let on = |want, only, tried| Want {
            forced: Some(only),
            tried,
            ..want
        };
        let older = setup.want("s");
        advance(SECOND).await;
        // The later request finds 2 broken and 1 working.
        assert_eq!(endpoint(&setup.now(&on(setup.want("s"), 1, &[2]))), Ok(1));
        // The older one follows that pin, though it was not pinned when it arrived.
        assert_eq!(shown(&setup.now(&older)), Ok((1, false)));
        // It fails there and goes on to 3 alone.
        assert_eq!(endpoint(&setup.now(&on(older, 3, &[1]))), Ok(3));
        advance(SECOND).await;
        assert_eq!(shown(&setup.now(&setup.want("s"))), Ok((1, true)));
    }

    #[tokio::test(start_paused = true)]
    async fn three_failures_in_a_row_pause_an_endpoint_for_one_trial() {
        let setup = Setup::new(&[unlimited(1)]);
        let pick = || setup.now(&setup.want(""));
        setup.fail(1, 2);
        setup.balancer.report(1, true, Instant::now());
        setup.fail(1, 2);
        assert_eq!(endpoint(&pick()), Ok(1), "not three in a row");
        setup.fail(1, 1);
        assert!(!setup.balancer.load(1).healthy);
        advance(29 * SECOND).await;
        assert_eq!(endpoint(&pick()), Err(NoSlot::NoEndpoint));

        advance(SECOND).await;
        let trial = pick();
        assert_eq!(endpoint(&trial), Ok(1));
        assert_eq!(endpoint(&pick()), Err(NoSlot::NoEndpoint), "a second trial");
        drop(trial);
        let trial = pick();
        assert_eq!(endpoint(&trial), Ok(1), "the first one ended unreported");
        // The failure may be that of an older request: the trial goes on.
        setup.fail(1, 1);
        advance(UNHEALTHY).await;
        assert_eq!(endpoint(&pick()), Err(NoSlot::NoEndpoint), "still tried");
        setup.fail(1, 1);
        drop(trial);
        assert_eq!(endpoint(&pick()), Err(NoSlot::NoEndpoint), "a new pause");
        advance(UNHEALTHY).await;
        let older = pick();
        assert_eq!(endpoint(&older), Ok(1));
        setup.balancer.report(1, true, Instant::now());
        setup.fail(1, 3);
        advance(UNHEALTHY).await;
        let trial = pick();
        assert_eq!(endpoint(&trial), Ok(1));
        drop(older);
        assert_eq!(
            endpoint(&pick()),
            Err(NoSlot::NoEndpoint),
            "an older trial does not end this one"
        );
        setup.balancer.report(1, true, Instant::now());
        assert!(setup.balancer.load(1).healthy);
        assert_eq!(endpoint(&pick()), Ok(1));
    }

    #[tokio::test(start_paused = true)]
    async fn try_pick_never_waits_and_can_go_without_a_slot() {
        let setup = Setup::new(&[server(1), unlimited(2)]);
        let only = |forced, session| Want {
            forced: Some(forced),
            ..setup.want(session)
        };
        let _running = setup.now(&only(1, ""));
        let try_pick = |want: &Want<'_>, slot| setup.balancer.try_pick(want, slot);
        assert_eq!(endpoint(&try_pick(&only(1, "s"), true)), Err(NoSlot::Busy));
        assert_eq!(endpoint(&try_pick(&only(2, "t"), true)), Ok(2));
        let count_tokens = try_pick(&only(1, "s"), false);
        assert_eq!(endpoint(&count_tokens), Ok(1));
        assert_eq!(setup.running(1), 1);
        drop(count_tokens);
        assert_eq!(setup.running(1), 1);
        // It did not pin the session to the full endpoint.
        assert_eq!(endpoint(&setup.now(&setup.want("s"))), Ok(2));
    }

    #[tokio::test(start_paused = true)]
    async fn slots_go_by_class_then_by_arrival() {
        let setup = Setup::new(&[server(1)]);
        let running = setup.now(&setup.want(""));
        let served = Mutex::new(Vec::new());
        let earlier = Instant::now();
        advance(SECOND).await;
        let now = Instant::now();
        let request = async |name, qos, arrived| {
            let want = Want {
                arrived,
                ..setup.want("")
            };
            let pick = setup.acquire(&want, qos).await;
            served.lock().push((name, endpoint(&pick)));
        };
        let mut requests = pin!(futures_util::future::join_all([
            request("low 1", Qos::Low, now),
            request("normal 1", Qos::Normal, now),
            request("high 1", Qos::High, now),
            request("low 2", Qos::Low, now),
            request("high 2", Qos::High, now),
            request("normal 2", Qos::Normal, now),
            // It has already failed elsewhere, so it joins the queue late.
            request("normal 0", Qos::Normal, earlier),
        ]));
        assert!(poll!(&mut requests).is_pending());
        assert_eq!(setup.waiting(), 7);
        drop(running);
        // The slot is taken already: a newcomer cannot get in between.
        assert_eq!(endpoint(&setup.now(&setup.want(""))), Err(NoSlot::Busy));
        requests.await;
        let order = [
            "high 1", "high 2", "normal 0", "normal 1", "normal 2", "low 1", "low 2",
        ];
        assert_eq!(*served.lock(), order.map(|name| (name, Ok(1))));
        assert_eq!((setup.waiting(), setup.running(1)), (0, 0));
    }

    #[tokio::test(start_paused = true)]
    async fn a_pinned_request_waits_for_its_endpoint_and_others_take_the_free_one() {
        let spare = Server {
            priority: 1,
            ..unlimited(3)
        };
        let setup = Setup::new(&[server(1), server(2), spare]);
        let first = Want {
            forced: Some(1),
            ..setup.want("s")
        };
        let on_1 = setup.now(&first);
        advance(SECOND).await;
        let (pinned, unpinned) = (setup.want("s"), setup.want(""));
        let mut pinned = pin!(setup.acquire(&pinned, Qos::Normal));
        assert!(poll!(&mut pinned).is_pending());
        let on_2 = setup.now(&unpinned);
        assert_eq!(endpoint(&on_2), Ok(2));
        // Both are full now, and priority 1 is not used for that.
        let mut second = pin!(setup.acquire(&unpinned, Qos::High));
        assert!(poll!(&mut second).is_pending());
        // The slot of 2 is of no use to the pinned request.
        drop(on_2);
        assert!(poll!(&mut pinned).is_pending());
        let second = second.await;
        assert_eq!(endpoint(&second), Ok(2));
        drop(on_1);
        assert_eq!(shown(&pinned.await), Ok((1, true)));
    }

    #[tokio::test(start_paused = true)]
    async fn waiting_ends_at_the_deadline() {
        let setup = Setup::new(&[server(1)]);
        let _running = setup.now(&setup.want(""));
        let want = setup.want("");
        let start = Instant::now();
        assert_eq!(
            endpoint(&setup.acquire(&want, Qos::High).await),
            Err(NoSlot::Busy)
        );
        assert_eq!((start.elapsed(), setup.waiting()), (WAIT, 0));
        // A later attempt of the same request has no time left.
        let late = setup.acquire(&want, Qos::High).await;
        assert_eq!(
            (endpoint(&late), start.elapsed()),
            (Err(NoSlot::Busy), WAIT)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn at_most_256_requests_wait() {
        let setup = Setup::new(&[server(1)]);
        let running = setup.now(&setup.want(""));
        let want = setup.want("");
        let mut waiting: Vec<_> = (0..256)
            .map(|_| Box::pin(setup.acquire(&want, Qos::Low)))
            .collect();
        for request in &mut waiting {
            assert!(poll!(request).is_pending());
        }
        let refused = setup.acquire(&want, Qos::High).await;
        assert_eq!(endpoint(&refused), Err(NoSlot::Busy));
        assert_eq!(want.arrived.elapsed(), Duration::ZERO);
        waiting.pop();
        let mut next = pin!(setup.acquire(&want, Qos::High));
        assert!(poll!(&mut next).is_pending());
        assert_eq!(setup.waiting(), 256);
        drop(running);
        assert_eq!(endpoint(&next.await), Ok(1));
    }

    #[tokio::test(start_paused = true)]
    async fn a_waiter_that_leaves_passes_its_slot_on() {
        for given in [false, true] {
            let setup = Setup::new(&[server(1)]);
            let want = setup.want("");
            let mut running = Some(setup.now(&want));
            let mut gone = Some(Box::pin(setup.acquire(&want, Qos::High)));
            let mut next = pin!(setup.acquire(&want, Qos::Low));
            assert!(poll!(gone.as_mut().expect("waits")).is_pending());
            assert!(poll!(&mut next).is_pending());
            drop(running.take_if(|_| given));
            drop(gone.take_if(|_| !given));
            let state = (setup.waiting(), setup.running(1));
            assert_eq!(state, (1, 1), "given: {given}");
            assert!(poll!(&mut next).is_pending(), "given: {given}");
            drop((running, gone));
            let next = next.now_or_never().expect("woken");
            assert_eq!(endpoint(&next), Ok(1), "given: {given}");
            drop(next);
            assert_eq!((setup.waiting(), setup.running(1)), (0, 0));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_new_catalog_reaches_waiting_requests() {
        let setup = Setup::new(&[server(1)]);
        let off = Server {
            enabled: false,
            ..server(1)
        };
        let raised = Server {
            max: 3,
            ..server(1)
        };
        let want = setup.want("");
        for (servers, expected) in [
            (&[raised][..], Ok(1)),
            (&[unlimited(1)], Ok(1)),
            (&[off], Err(NoSlot::NoEndpoint)),
            (&[], Err(NoSlot::NoEndpoint)),
        ] {
            setup.balancer.refresh(&setup.catalog);
            let running = setup.now(&want);
            let mut first = pin!(setup.acquire(&want, Qos::Normal));
            let mut second = pin!(setup.acquire(&want, Qos::Normal));
            assert!(poll!(&mut first).is_pending() && poll!(&mut second).is_pending());
            setup.balancer.refresh(&catalog(servers));
            let answers = [first, second].map(|request| request.now_or_never().expect("woken"));
            assert_eq!(answers.each_ref().map(endpoint), [expected; 2]);
            // Slots taken before the change are still counted, also while the endpoint is gone.
            let taken = answers.iter().filter(|answer| answer.is_ok()).count();
            assert_eq!(setup.running(1) as usize, 1 + taken);
            setup.balancer.refresh(&setup.catalog);
            assert_eq!(endpoint(&setup.now(&want)), Err(NoSlot::Busy));
            drop((running, answers));
            assert_eq!(setup.running(1), 0);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_lowered_limit_holds_until_enough_requests_have_ended() {
        let setup = Setup::new(&[Server {
            max: 3,
            ..server(1)
        }]);
        let want = setup.want("");
        let mut running: Vec<_> = (0..3).map(|_| setup.now(&want)).collect();
        setup.balancer.refresh(&catalog(&[server(1)]));
        let mut next = pin!(setup.acquire(&want, Qos::Normal));
        for _ in 0..3 {
            assert!(poll!(&mut next).is_pending(), "{} running", running.len());
            running.pop();
        }
        assert_eq!(endpoint(&next.await), Ok(1));
    }

    #[tokio::test(start_paused = true)]
    async fn waiting_requests_follow_the_health_of_their_endpoints() {
        let spare = Server {
            priority: 1,
            ..unlimited(2)
        };
        for (servers, expected) in [
            (&[server(1), spare][..], Ok(2)),
            (&[server(1)], Err(NoSlot::NoEndpoint)),
        ] {
            let setup = Setup::new(servers);
            let running = setup.now(&setup.want("s"));
            advance(SECOND).await;
            let want = setup.want("s");
            let mut waiting = pin!(setup.acquire(&want, Qos::Normal));
            assert!(poll!(&mut waiting).is_pending());
            setup.fail(1, 3);
            let answer = waiting.now_or_never().expect("woken");
            assert_eq!(endpoint(&answer), expected);

            // Due for a trial but still full: not worth waiting for.
            advance(UNHEALTHY).await;
            let pick = || endpoint(&setup.now(&setup.want("")));
            assert_eq!(pick(), expected);
            drop(running);
            assert_eq!(pick(), Ok(1));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_endpoint_that_became_due_goes_to_the_waiting_request_first() {
        for (event, failures) in [("none", 0), ("acquire", 0), ("try_pick", 0), ("failure", 3)] {
            let setup = Setup::new(&[server(1), server(2)]);
            let _on_1 = setup.now(&Want {
                forced: Some(1),
                ..setup.want("")
            });
            setup.fail(2, 3);
            advance(10 * SECOND).await;
            let want = setup.want("");
            let waiting = setup.balancer.enter(&want, Qos::High).ok().expect("waits");
            // The pause ends before the waiting request has set its timer.
            advance(25 * SECOND).await;
            let newcomer = match event {
                "acquire" => setup.now(&setup.want("")),
                "try_pick" => setup.balancer.try_pick(&setup.want(""), true),
                _ => Err(NoSlot::Busy),
            };
            assert_eq!(endpoint(&newcomer), Err(NoSlot::Busy), "{event}");
            setup.fail(1, failures);
            let answer = setup
                .balancer
                .pick(waiting.answer(want.arrived + WAIT).await);
            assert_eq!(endpoint(&answer), Ok(2), "{event}");
            assert_eq!(want.arrived.elapsed(), 25 * SECOND, "{event}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_waiting_request_tries_an_endpoint_that_becomes_due() {
        let setup = Setup::new(&[server(1), server(2)]);
        let _on_1 = setup.now(&Want {
            forced: Some(1),
            ..setup.want("")
        });
        setup.fail(2, 3);
        advance(10 * SECOND).await;
        let want = setup.want("");
        let (low, high) = tokio::join!(
            setup.acquire(&want, Qos::Low),
            setup.acquire(&want, Qos::High)
        );
        assert_eq!(endpoint(&high), Ok(2));
        assert_eq!(endpoint(&low), Err(NoSlot::Busy), "only one trial");
        assert_eq!(want.arrived.elapsed(), WAIT);

        // The trial fails, but still runs when the next request starts to wait.
        setup.fail(2, 1);
        advance(10 * SECOND).await;
        let want = setup.want("");
        let mut waiting = pin!(setup.acquire(&want, Qos::Low));
        assert!(poll!(&mut waiting).is_pending());
        drop(high);
        let trial = waiting.await;
        assert_eq!(endpoint(&trial), Ok(2));
        assert_eq!(want.arrived.elapsed(), 20 * SECOND);

        // This one succeeds, so the endpoint has its slots back.
        let mut waiting = pin!(async {
            let want = setup.want("");
            setup.acquire(&want, Qos::Low).await
        });
        assert!(poll!(&mut waiting).is_pending());
        setup.balancer.report(2, true, Instant::now());
        assert!(poll!(&mut waiting).is_pending(), "still one slot");
        drop(trial);
        assert_eq!(endpoint(&waiting.await), Ok(2));
    }

    #[tokio::test(start_paused = true)]
    async fn a_waiting_request_follows_its_session() {
        let two = Server {
            max: 2,
            ..server(2)
        };
        let setup = Setup::new(&[server(1), two]);
        let _on_1 = setup.now(&Want {
            forced: Some(1),
            ..setup.want("s")
        });
        advance(SECOND).await;
        let want = setup.want("s");
        let mut waiting = pin!(setup.acquire(&want, Qos::Normal));
        assert!(poll!(&mut waiting).is_pending());
        // Another request of the session fails on 1 and moves it to 2, which has a slot left.
        let on_2 = setup.now(&Want {
            tried: &[1],
            ..setup.want("s")
        });
        assert_eq!(endpoint(&on_2), Ok(2));
        let answer = waiting.now_or_never().expect("woken");
        assert_eq!(endpoint(&answer), Ok(2));
    }

    async fn send_many(setup: Arc<Setup>, qos: Qos, running: Arc<AtomicU32>) {
        let want = setup.want("");
        for _ in 0..20 {
            // A client that leaves right away, possibly while it is given the slot.
            let mut gone = Box::pin(setup.acquire(&want, qos));
            _ = poll!(&mut gone);
            tokio::task::yield_now().await;
            drop(gone);

            let deadline = Instant::now() + 10 * WAIT;
            let pick = setup.balancer.acquire(&want, qos, deadline).await;
            assert_eq!(endpoint(&pick), Ok(1));
            assert!(running.fetch_add(1, Ordering::SeqCst) < 2);
            tokio::task::yield_now().await;
            running.fetch_sub(1, Ordering::SeqCst);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn many_requests_share_two_slots() {
        let two = Server {
            max: 2,
            ..server(1)
        };
        let setup = Arc::new(Setup::new(&[two]));
        let running = Arc::new(AtomicU32::new(0));
        let mut requests = JoinSet::new();
        for qos in [Qos::High, Qos::Normal, Qos::Low].repeat(80) {
            requests.spawn(send_many(Arc::clone(&setup), qos, Arc::clone(&running)));
        }
        while let Some(result) = requests.join_next().await {
            result.expect("served");
        }
        assert_eq!((setup.running(1), setup.waiting()), (0, 0));
    }
}
