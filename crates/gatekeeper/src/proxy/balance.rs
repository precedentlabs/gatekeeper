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
    ops::Bound::{Excluded, Unbounded},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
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
/// How long an unhealthy endpoint is left alone before one request of a tenant may try it.
const UNHEALTHY: Duration = Duration::from_secs(30);
/// Requests of one tenant waiting per provider.
const MAX_WAITING: usize = 256;
/// Requests of all tenants waiting per provider; once reached, only a tenant with fewer than
/// [`ALWAYS_WAITING`] may add one.
const MAX_WAITING_TOTAL: usize = 4096;
const ALWAYS_WAITING: usize = 16;
/// Sessions remembered; the least used ones go first.
const MAX_PINS: u64 = 100_000;

/// What a request needs.
pub struct Want<'a> {
    pub tenant: i64,
    /// Of the tenant at the provider: tenants of a better class go first.
    pub class: Qos,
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
    /// For every tenant.
    pub healthy: bool,
}

pub struct Balancer {
    inner: Mutex<Inner>,
    /// `true` whenever any endpoint has failures > 0 or a non-empty `health_of`.
    has_degraded: AtomicBool,
}

struct Inner {
    pool: Pool,
    /// By provider.
    queues: HashMap<i64, Queue>,
    /// Numbers the requests that wait, the slots that tenants take and the passes over a queue.
    last_turn: u64,
    /// Scratch map for [`Self::serve`]: how far the lanes were asked that went behind the others
    /// because of a slot.
    asked: HashMap<(Qos, i64), Turn>,
}

/// The requests waiting for a provider, in one lane per tenant and class.
#[derive(Default)]
struct Queue {
    /// None is empty.
    lanes: BTreeMap<LaneKey, BTreeMap<Turn, Waiter>>,
    /// The number of the last slot each tenant took. It outlives the tenant's lanes: otherwise one
    /// that always comes back with a single request would go before a backlog every time.
    served: HashMap<i64, u64>,
    /// In all lanes.
    waiting: usize,
    /// Those the waiting requests belong to.
    sessions: HashMap<PinKey, Session>,
}

struct Session {
    /// Its pinned endpoint. A copy, because [`Pool::pins`] is too slow to ask for every waiting
    /// request each time a slot is freed.
    pinned: Option<i64>,
    /// Requests waiting.
    waiting: usize,
    /// The last pass that left one of them waiting.
    passed: u64,
}

/// Position of a lane: by class of the tenant, then by [`Queue::served`].
type LaneKey = (Qos, u64, i64);

/// Position in a lane: by class of the request, then by arrival. The number only tells equals
/// apart.
type Turn = (Qos, Instant, u64);

/// Finds a waiting request, also after its lane has moved.
#[derive(Clone, Copy)]
struct Ticket {
    tenant: i64,
    class: Qos,
    turn: Turn,
}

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
    tenant: i64,
    route: usize,
    was_pinned: bool,
    endpoint: i64,
    takes_slot: bool,
    /// Set if this is the one request of its tenant that tries an unhealthy endpoint.
    trial: Option<u64>,
}

struct Pool {
    /// Those of the current catalog, and removed ones that still have requests running.
    endpoints: HashMap<i64, Endpoint>,
    pins: Cache<PinKey, Pin>,
    last_trial: u64,
    /// Counts of endpoint `health` and `health_of` entries not in `Health::UP`, or in `Down`.
    degraded: usize,
    down: usize,
}

struct Endpoint {
    provider: i64,
    /// In the catalog and enabled.
    available: bool,
    max_running: Option<NonZeroU32>,
    running: u32,
    health: Health,
    /// What only one tenant finds, for those whose last answer was a 502, 503 or 504. An endpoint
    /// that tenants share serves a tenant if it is healthy for all and for this one.
    health_of: HashMap<i64, Health>,
}

enum Health {
    Up {
        failures: u8,
    },
    Down {
        /// The end of the pause; `None` once it is over, see [`Pool::end_pauses`].
        retry_at: Option<Instant>,
        /// The request of each tenant that tries the endpoint now.
        trials: HashMap<i64, u64>,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct PinKey {
    tenant: i64,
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
    tenant: i64,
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
            tenant: self.tenant,
            pin: self.session.map(|session| PinKey {
                tenant: self.tenant,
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
        Self {
            inner: Mutex::new(Inner {
                pool: Pool {
                    endpoints: HashMap::new(),
                    pins: Cache::builder()
                        .max_capacity(MAX_PINS)
                        .time_to_idle(session_idle)
                        .build(),
                    last_trial: 0,
                    degraded: 0,
                    down: 0,
                },
                queues: HashMap::new(),
                last_turn: 0,
                asked: HashMap::new(),
            }),
            has_degraded: AtomicBool::new(false),
        }
    }

    /// Waits for a slot until `deadline`: by class of the tenant, then in turns between tenants,
    /// then by `qos`, then by arrival. Dropping the future leaves the queue.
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
        let answer = self.inner.lock().place(want, slot);
        self.pick(answer.unwrap_or(Err(NoSlot::Busy)))
    }

    /// Whether a request reached the endpoint: `false` after a connect error or a 502, 503 or 504.
    /// It counts for all; see [`Self::report_answer`] for an endpoint that tenants share.
    pub fn report(&self, endpoint: i64, up: bool, now: Instant) {
        self.report_answer(endpoint, None, up, now);
    }

    /// The same about an answer that `tenant` got from an endpoint of the service. A 502, 503 or 504
    /// may be due to the request, so it counts for this tenant only; any other answer shows that the
    /// endpoint works.
    pub fn report_answer(&self, endpoint: i64, tenant: Option<i64>, up: bool, now: Instant) {
        if up && !self.has_degraded.load(Ordering::Acquire) {
            return;
        }
        let mut inner = self.inner.lock();
        let Some(state) = inner.pool.endpoints.get_mut(&endpoint) else {
            return; // removed meanwhile
        };
        let mut has_changed = false;
        let global = if up || tenant.is_none() {
            let before = state.health.flags();
            has_changed = state.health.report(up, now);
            (before, state.health.flags())
        } else {
            ((false, false), (false, false))
        };
        let per_tenant =
            match tenant {
                Some(tenant) if up => state.health_of.remove(&tenant).map_or(
                    ((false, false), (false, false)),
                    |health| {
                        has_changed |= !health.is_up();
                        (health.flags(), (false, false))
                    },
                ),
                Some(tenant) => {
                    let health = state.health_of.entry(tenant).or_insert(Health::UP);
                    let before = health.flags();
                    has_changed |= health.report(up, now);
                    (before, health.flags())
                }
                None => ((false, false), (false, false)),
            };
        let provider = state.provider;
        inner
            .pool
            .adjust_health(global.0, global.1, &self.has_degraded);
        inner
            .pool
            .adjust_health(per_tenant.0, per_tenant.1, &self.has_degraded);
        if has_changed {
            inner.serve(provider);
        }
    }

    /// Forgets what tenants found at a provider that they may not use any more. Call it before
    /// [`Self::refresh`], which serves the queues.
    pub fn retain_tenants(&self, may_use: impl Fn(i64, i64) -> bool) {
        let mut inner = self.inner.lock();
        let mut changed = false;
        for endpoint in inner.pool.endpoints.values_mut() {
            let provider = endpoint.provider;
            let before = endpoint.health_of.len();
            endpoint
                .health_of
                .retain(|&tenant, _| may_use(tenant, provider));
            changed |= endpoint.health_of.len() != before;
        }
        if changed {
            inner.pool.sync_health(&self.has_degraded);
        }
    }

    /// An endpoint that is not in the catalog is idle and healthy.
    pub fn load(&self, endpoint: i64) -> Load {
        self.inner.lock().pool.endpoints.get(&endpoint).map_or(
            Load {
                running: 0,
                healthy: true,
            },
            |endpoint| Load {
                running: endpoint.running,
                healthy: endpoint.health.is_up() && endpoint.health_of.values().all(Health::is_up),
            },
        )
    }

    /// Whether the model has an enabled endpoint that works for the tenant.
    pub fn is_healthy(&self, model: &Model, tenant: i64) -> bool {
        let enabled = model.routes.iter().map(|route| &route.endpoint);
        let mut enabled = enabled.filter(|endpoint| endpoint.enabled);
        let inner = self.inner.lock();
        enabled.any(|endpoint| {
            let state = inner.pool.endpoints.get(&endpoint.id);
            state.is_none_or(|state| state.health_for(tenant).all(Health::is_up))
        })
    }

    /// How many requests wait for an endpoint of the provider.
    pub fn waiting(&self, provider: i64) -> usize {
        self.inner
            .lock()
            .queues
            .get(&provider)
            .map_or(0, |queue| queue.waiting)
    }

    /// Takes over the endpoints of `catalog`, without those of global models, which belong to the
    /// balancer of the service. Call it before requests see the new catalog: an endpoint that is not
    /// known here is not used. Requests that wait for a removed or disabled endpoint go elsewhere or
    /// fail; a raised limit lets some of them start.
    pub fn refresh(&self, catalog: &Catalog) {
        let mut inner = self.inner.lock();
        let endpoints = &mut inner.pool.endpoints;
        for endpoint in endpoints.values_mut() {
            endpoint.available = false;
        }
        for model in catalog.models().filter(|model| model.global.is_none()) {
            for route in &*model.routes {
                let endpoint = endpoints
                    .entry(route.endpoint.id)
                    .or_insert_with(|| Endpoint {
                        provider: model.provider_id,
                        available: false,
                        max_running: None,
                        running: 0,
                        health: Health::UP,
                        health_of: HashMap::new(),
                    });
                endpoint.available = route.endpoint.enabled;
                endpoint.max_running = route.endpoint.max_running;
            }
        }
        let before = endpoints.len();
        endpoints.retain(|_, endpoint| endpoint.is_needed());
        if endpoints.len() != before {
            inner.pool.sync_health(&self.has_degraded);
        }
        let providers: Vec<i64> = inner.queues.keys().copied().collect();
        for provider in providers {
            inner.serve(provider);
        }
    }

    /// Answers at once if possible, else joins the queue.
    fn enter(&self, want: &Want<'_>, qos: Qos) -> Result<Waiting<'_>, Answer> {
        let mut guard = self.inner.lock();
        let inner = &mut *guard;
        if let Some(answer) = inner.place(want, true) {
            return Err(answer);
        }
        inner.last_turn += 1;
        let ticket = Ticket {
            tenant: want.tenant,
            class: want.class,
            turn: (qos, want.arrived, inner.last_turn),
        };
        let provider = want.model.pool();
        let queue = inner.queues.entry(provider).or_default();
        if queue.is_full_for(want.tenant) {
            return Err(Err(NoSlot::Busy));
        }
        let (sender, answer) = oneshot::channel();
        let waiter = Waiter {
            ask: want.ask(true),
            candidates: want.candidates().collect(),
            answer: sender,
        };
        queue.join(ticket, waiter, &inner.pool.pins);
        let next_recovery = if inner.pool.down > 0 {
            inner.next_recovery(provider, ticket)
        } else {
            None
        };
        drop(guard);
        Ok(Waiting {
            balancer: self,
            provider,
            ticket,
            answer,
            next_recovery,
            resolved: false,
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
        self.balancer
            .inner
            .lock()
            .release(self.grant, &self.balancer.has_degraded);
    }
}

/// A request in the queue. Dropping it leaves the queue and gives back a slot that was handed over
/// but not picked up.
struct Waiting<'a> {
    balancer: &'a Balancer,
    provider: i64,
    ticket: Ticket,
    answer: oneshot::Receiver<Answer>,
    next_recovery: Option<Instant>,
    resolved: bool,
}

impl Waiting<'_> {
    async fn answer(mut self, deadline: Instant) -> Answer {
        let inner = &self.balancer.inner;
        let mut recovery = self.next_recovery.take();
        loop {
            let until = recovery.map_or(deadline, |at| at.min(deadline));
            match timeout_at(until, &mut self.answer).await {
                Ok(answer) => {
                    self.resolved = true;
                    return answer.unwrap_or(Err(NoSlot::Busy));
                }
                Err(_) if until == deadline => return Err(NoSlot::Busy),
                Err(_) => {
                    let mut guard = inner.lock();
                    guard.serve_recovered(self.provider);
                    recovery = guard.next_recovery(self.provider, self.ticket);
                }
            }
        }
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        if self.resolved {
            return;
        }
        let mut inner = self.balancer.inner.lock();
        let queue = inner.queues.get_mut(&self.provider);
        // Leaving the queue and being answered exclude each other, because both hold the lock.
        if queue.and_then(|queue| queue.leave(self.ticket)).is_none()
            && let Ok(Ok(grant)) = self.answer.try_recv()
        {
            inner.release(grant, &self.balancer.has_degraded);
        }
    }
}

impl Queue {
    fn lane_key(&self, class: Qos, tenant: i64) -> LaneKey {
        let served = self.served.get(&tenant).copied().unwrap_or(0);
        (class, served, tenant)
    }

    /// Where the tenant's lanes are. It has more than one only while requests from before a change
    /// of its class still wait.
    fn lane_keys(&self, tenant: i64) -> [LaneKey; 3] {
        [Qos::High, Qos::Normal, Qos::Low].map(|class| self.lane_key(class, tenant))
    }

    fn is_full_for(&self, tenant: i64) -> bool {
        let lanes = self.lane_keys(tenant);
        let own: usize = lanes
            .iter()
            .filter_map(|key| self.lanes.get(key))
            .map(BTreeMap::len)
            .sum();
        own >= MAX_WAITING || (self.waiting >= MAX_WAITING_TOTAL && own >= ALWAYS_WAITING)
    }

    fn get(&self, ticket: Ticket) -> Option<&Waiter> {
        let key = self.lane_key(ticket.class, ticket.tenant);
        self.lanes.get(&key)?.get(&ticket.turn)
    }

    /// `pins` are asked for a session of which no request waits yet.
    fn join(&mut self, ticket: Ticket, waiter: Waiter, pins: &Cache<PinKey, Pin>) {
        if let Some(key) = waiter.ask.pin {
            let session = self.sessions.entry(key).or_insert_with(|| Session {
                pinned: pins.get(&key).map(|pin| pin.endpoint),
                waiting: 0,
                passed: 0,
            });
            session.waiting += 1;
        }
        let key = self.lane_key(ticket.class, ticket.tenant);
        self.lanes
            .entry(key)
            .or_default()
            .insert(ticket.turn, waiter);
        self.waiting += 1;
    }

    fn leave(&mut self, ticket: Ticket) -> Option<Waiter> {
        let key = self.lane_key(ticket.class, ticket.tenant);
        let lane = self.lanes.get_mut(&key)?;
        let waiter = lane.remove(&ticket.turn)?;
        if lane.is_empty() {
            self.lanes.remove(&key);
        }
        self.waiting -= 1;
        if let Some(key) = waiter.ask.pin
            && let Some(session) = self.sessions.get_mut(&key)
        {
            session.waiting -= 1;
            if session.waiting == 0 {
                self.sessions.remove(&key);
            }
        }
        Some(waiter)
    }

    /// The tenant took a slot, the one with this number, and goes behind the others of its class.
    fn count_slot(&mut self, tenant: i64, number: u64) {
        if self.lanes.is_empty() {
            self.served.insert(tenant, number);
            return;
        }
        for key in self.lane_keys(tenant) {
            if let Some(lane) = self.lanes.remove(&key) {
                self.lanes.insert((key.0, number, tenant), lane);
            }
        }
        self.served.insert(tenant, number);
    }

    /// Asks the requests of a lane that come after `asked`, up to the first one that can have a slot,
    /// and answers those that no endpoint can serve.
    fn next_to_serve(
        &mut self,
        lane: LaneKey,
        asked: Option<&Turn>,
        pass: u64,
        pool: &Pool,
    ) -> Option<(Ticket, Candidate)> {
        let (class, _, tenant) = lane;
        let turns = (asked.map_or(Unbounded, Excluded), Unbounded);
        let mut failed = Vec::new();
        let next = self
            .lanes
            .get(&lane)?
            .range(turns)
            .find_map(|(&turn, waiter)| {
                let session = waiter.ask.pin.and_then(|key| self.sessions.get_mut(&key));
                let pinned = session.as_ref().and_then(|session| session.pinned);
                let candidates = waiter.candidates.iter().copied();
                let choice = pool.choose(waiter.ask, pinned, candidates);
                if let (None, Some(session)) = (&choice, session) {
                    session.passed = pass;
                }
                let ticket = Ticket {
                    tenant,
                    class,
                    turn,
                };
                choice?
                    .map_err(|error| failed.push((ticket, error)))
                    .ok()
                    .map(|to| (ticket, to))
            });
        for (ticket, error) in failed {
            if let Some(waiter) = self.leave(ticket) {
                _ = waiter.answer.send(Err(error)); // the receiver is alive, see `Waiter::answer`
            }
        }
        next
    }

    /// The pin of a session moved. Returns the session if any of its requests wait.
    fn move_pin(&mut self, key: Option<PinKey>, endpoint: i64) -> Option<&Session> {
        let session = self.sessions.get_mut(&key?)?;
        session.pinned = Some(endpoint);
        Some(session)
    }
}

impl Inner {
    /// When the next pause of an endpoint that could serve a waiting request ends; in the past if
    /// nobody has ended it yet. An endpoint that fails later is not due before the request's own
    /// deadline.
    fn next_recovery(&self, provider: i64, ticket: Ticket) -> Option<Instant> {
        let waiter = self.queues.get(&provider)?.get(ticket)?;
        let endpoints = waiter.candidates.iter();
        endpoints
            .filter_map(|to| self.pool.endpoints.get(&to.endpoint))
            .flat_map(|endpoint| endpoint.health_for(ticket.tenant))
            .filter_map(|health| match health {
                Health::Down { retry_at, .. } => *retry_at,
                Health::Up { .. } => None,
            })
            .min()
    }

    /// Answers a request that is not in the queue; `None` if it would have to wait.
    fn place(&mut self, want: &Want<'_>, takes_slot: bool) -> Option<Answer> {
        let provider = want.model.pool();
        self.serve_recovered(provider);
        let ask = want.ask(takes_slot);
        let pin = self.pool.pin(ask);
        let pinned = pin.map(|pin| pin.endpoint);
        let to = match self.pool.choose(ask, pinned, want.candidates())? {
            Ok(to) => to,
            Err(error) => return Some(Err(error)),
        };
        let (grant, moved) = self.pool.take(ask, pin, to);
        if takes_slot {
            self.last_turn += 1;
            let queue = self.queues.entry(provider).or_default();
            queue.count_slot(want.tenant, self.last_turn);
            // A waiting request of the session may now have an endpoint with a free slot.
            if moved && queue.waiting > 0 && queue.move_pin(ask.pin, grant.endpoint).is_some() {
                self.serve(provider);
            }
        }
        Some(Ok(grant))
    }

    /// Lets the waiting requests go first when the pause of an endpoint is over.
    fn serve_recovered(&mut self, provider: i64) {
        if self.pool.end_pauses(provider) {
            self.serve(provider);
        }
    }

    /// Answers every waiting request that no longer has to wait, in the order of their turns.
    ///
    /// One pass asks each request once: a slot that was given away does not help those that were
    /// left waiting before. Only a moved pin can, and then a new pass starts.
    fn serve(&mut self, provider: i64) {
        self.pool.end_pauses(provider);
        let Self {
            pool,
            queues,
            last_turn,
            asked,
        } = self;
        let Some(queue) = queues.get_mut(&provider) else {
            return;
        };
        if queue.waiting == 0 {
            return;
        }
        *last_turn += 1;
        let mut pass = *last_turn;
        let mut after = Unbounded;
        asked.clear();
        while let Some((&lane, _)) = queue.lanes.range((after, Unbounded)).next() {
            after = Excluded(lane);
            let (class, _, tenant) = lane;
            let next = queue.next_to_serve(lane, asked.get(&(class, tenant)), pass, pool);
            let Some((ticket, to)) = next else {
                continue;
            };
            let Some(waiter) = queue.leave(ticket) else {
                continue;
            };
            let ask = waiter.ask;
            let (grant, moved) = pool.take(ask, pool.pin(ask), to);
            _ = waiter.answer.send(Ok(grant)); // the receiver is alive, see `Waiter::answer`
            *last_turn += 1;
            queue.count_slot(tenant, *last_turn);
            asked.insert((class, tenant), ticket.turn);
            if moved
                && let Some(session) = queue.move_pin(ask.pin, grant.endpoint)
                && session.passed == pass
            {
                *last_turn += 1;
                pass = *last_turn;
                after = Unbounded;
                asked.clear();
            }
        }
    }

    fn release(&mut self, grant: Grant, has_degraded: &AtomicBool) {
        let Some(endpoint) = self.pool.endpoints.get_mut(&grant.endpoint) else {
            return; // removed, and the request held no slot
        };
        if grant.takes_slot {
            endpoint.running -= 1;
        }
        // Without a report, for example because the client left, the tenant's next request may try.
        for trials in endpoint.trials(grant.tenant) {
            if trials.get(&grant.tenant) == grant.trial.as_ref() {
                trials.remove(&grant.tenant);
            }
        }
        let provider = endpoint.provider;
        if !endpoint.is_needed() {
            self.pool.endpoints.remove(&grant.endpoint);
            self.pool.sync_health(has_degraded);
        }
        self.serve(provider);
    }
}

impl Health {
    const UP: Self = Self::Up { failures: 0 };

    const fn is_up(&self) -> bool {
        matches!(self, Self::Up { .. })
    }

    /// `(degraded, down)`: degraded is any state other than [`Self::UP`].
    const fn flags(&self) -> (bool, bool) {
        match self {
            Self::Up { failures: 0 } => (false, false),
            Self::Up { .. } => (true, false),
            Self::Down { .. } => (true, true),
        }
    }

    /// Healthy, or due for a trial of the tenant.
    fn is_open(&self, tenant: i64) -> bool {
        match self {
            Self::Up { .. } => true,
            Self::Down { retry_at, trials } => retry_at.is_none() && !trials.contains_key(&tenant),
        }
    }

    /// Returns whether it became healthy or unhealthy.
    fn report(&mut self, up: bool, now: Instant) -> bool {
        let was_up = self.is_up();
        match self {
            _ if up => *self = Self::UP,
            Self::Up { failures } if *failures + 1 < FAILURES_UNTIL_UNHEALTHY => *failures += 1,
            Self::Up { .. } => {
                *self = Self::Down {
                    retry_at: Some(now + UNHEALTHY),
                    trials: HashMap::new(),
                }
            }
            Self::Down { retry_at, .. } => *retry_at = Some(now + UNHEALTHY),
        }
        self.is_up() != was_up
    }
}

impl Endpoint {
    /// For all, and for the tenant alone.
    fn health_for(&self, tenant: i64) -> impl Iterator<Item = &Health> {
        std::iter::once(&self.health).chain(self.health_of.get(&tenant))
    }

    /// Of the same, those that are unhealthy.
    fn trials(&mut self, tenant: i64) -> impl Iterator<Item = &mut HashMap<i64, u64>> {
        let health = std::iter::once(&mut self.health).chain(self.health_of.get_mut(&tenant));
        health.filter_map(|health| match health {
            Health::Down { trials, .. } => Some(trials),
            Health::Up { .. } => None,
        })
    }

    const fn is_needed(&self) -> bool {
        self.available || self.running > 0
    }

    fn has_room(&self, takes_slot: bool) -> bool {
        !takes_slot || self.max_running.is_none_or(|max| self.running < max.get())
    }

    /// Healthy for the tenant, or due for its trial; even if full.
    fn is_open(&self, tenant: i64) -> bool {
        self.available && self.health_for(tenant).all(|health| health.is_open(tenant))
    }
}

impl Pool {
    fn set_health(&mut self, degraded: usize, down: usize, has_degraded: &AtomicBool) {
        let was_degraded = self.degraded > 0;
        self.degraded = degraded;
        self.down = down;
        let is_degraded = degraded > 0;
        if is_degraded != was_degraded {
            has_degraded.store(is_degraded, Ordering::Release);
        }
    }

    fn adjust_health(&mut self, was: (bool, bool), is: (bool, bool), has_degraded: &AtomicBool) {
        if was == is {
            return;
        }
        let degraded = self.degraded + usize::from(is.0) - usize::from(was.0);
        let down = self.down + usize::from(is.1) - usize::from(was.1);
        self.set_health(degraded, down, has_degraded);
    }

    fn sync_health(&mut self, has_degraded: &AtomicBool) {
        let (mut degraded, mut down) = (0usize, 0usize);
        for flags in self.endpoints.values().flat_map(|endpoint| {
            std::iter::once(&endpoint.health)
                .chain(endpoint.health_of.values())
                .map(Health::flags)
        }) {
            degraded += usize::from(flags.0);
            down += usize::from(flags.1);
        }
        self.set_health(degraded, down, has_degraded);
    }

    /// Makes the provider's endpoints whose pause is over due for a trial. `true` if there are any
    /// new ones: then the queue must be served.
    fn end_pauses(&mut self, provider: i64) -> bool {
        if self.down == 0 {
            return false;
        }
        let now = Instant::now();
        let mut ended = false;
        let endpoints = self.endpoints.values_mut();
        let endpoints = endpoints.filter(|endpoint| endpoint.provider == provider);
        for health in endpoints.flat_map(|endpoint| {
            std::iter::once(&mut endpoint.health).chain(endpoint.health_of.values_mut())
        }) {
            if let Health::Down { retry_at, .. } = health {
                ended |= retry_at.take_if(|at| *at <= now).is_some();
            }
        }
        ended
    }

    fn pin(&self, ask: Ask) -> Option<Pin> {
        self.pins.get(&ask.pin?)
    }

    /// The pinned endpoint, or the best one of the first priority number that has a usable one.
    /// `None`: wait.
    fn choose(
        &self,
        ask: Ask,
        pinned: Option<i64>,
        candidates: impl Iterator<Item = Candidate> + Clone,
    ) -> Option<Result<Candidate, NoSlot>> {
        let mut open = candidates.filter_map(|to| {
            let endpoint = self.endpoints.get(&to.endpoint)?;
            endpoint.is_open(ask.tenant).then_some((to, endpoint))
        });
        // One that is due but full is not worth waiting for while another can serve the request.
        let usable = open.clone().filter(|(_, endpoint)| {
            endpoint.has_room(ask.takes_slot) || endpoint.health_for(ask.tenant).all(Health::is_up)
        });
        let has_room = |&(_, endpoint): &(Candidate, &Endpoint)| endpoint.has_room(ask.takes_slot);
        let pinned = pinned.and_then(|id| usable.clone().find(|(to, _)| to.endpoint == id));
        let chosen = if let Some(pinned) = pinned {
            Some(pinned).filter(has_room)
        } else {
            let Some(priority) = usable.clone().map(|(to, _)| to.priority).min() else {
                // Those that are open are due but full. If the others keep one full, it could stay
                // so for ever, by turns with their trials if it is unhealthy for all: then the
                // tenant waits for its trial.
                let waits = open.any(|(_, endpoint)| match &endpoint.health {
                    Health::Up { .. } => true,
                    Health::Down { trials, .. } => !trials.is_empty(),
                });
                return (!waits).then_some(Err(NoSlot::NoEndpoint));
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
        chosen.map(|(to, _)| Ok(to))
    }

    /// Counts the request at the chosen endpoint, as its trial if that is unhealthy. `true` if the
    /// session's pin, until now `pin`, moved there.
    fn take(&mut self, ask: Ask, pin: Option<Pin>, to: Candidate) -> (Grant, bool) {
        let moved = ask.pin.filter(|_| {
            // A request does not undo what a later one has found out.
            ask.takes_slot
                && pin.is_none_or(|pin| pin.endpoint != to.endpoint && pin.arrived <= ask.arrived)
        });
        if let Some(key) = moved {
            let pin = Pin {
                endpoint: to.endpoint,
                arrived: ask.arrived,
            };
            self.pins.insert(key, pin);
        }
        let mut grant = Grant {
            tenant: ask.tenant,
            route: to.route,
            was_pinned: pin
                .is_some_and(|pin| pin.endpoint == to.endpoint && pin.arrived < ask.arrived),
            endpoint: to.endpoint,
            takes_slot: ask.takes_slot,
            trial: None,
        };
        if let Some(endpoint) = self.endpoints.get_mut(&to.endpoint) {
            endpoint.running += u32::from(ask.takes_slot);
            self.last_trial += 1;
            for trials in endpoint.trials(ask.tenant) {
                trials.insert(ask.tenant, self.last_trial);
                grant.trial = Some(self.last_trial);
            }
        }
        (grant, moved.is_some())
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
    use std::{pin::pin, sync::atomic::AtomicU32};

    use futures_util::{FutureExt as _, poll};
    use tokio::{task::JoinSet, time::advance};

    use super::*;
    use crate::{
        catalog::{self, ApiSet, Credential, EndpointUrls, Kind, Route},
        prices::Prices,
        store::assignments::testing,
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
                urls: EndpointUrls::new("http://upstream/v1".parse().expect("a URL")),
                credential: Credential::None,
                apis: ApiSet::from(vec![Api::Chat]),
                priority: server.priority,
                weight: server.weight,
                max_running: NonZeroU32::new(server.max),
                enabled: server.enabled,
            }),
            upstream_name: "u".into(),
        });
        let model = Model {
            id: 5,
            provider_id: PROVIDER,
            public_name: "m".into(),
            display_name: "m".into(),
            description: "".into(),
            provider: "p".into(),
            per_user_token: false,
            prices: Prices::default(),
            routes: routes.collect(),
            global: None,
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
                tenant: 0,
                class: Qos::Normal,
                user: 1,
                model: self.catalog.by_name("m").expect("published"),
                api: Api::Chat,
                session: (!session.is_empty()).then(|| SessionKey::named(session.as_bytes())),
                forced: None,
                tried: &[],
                arrived: Instant::now(),
            }
        }

        /// A request of `tenant` that arrives now.
        fn of(&self, tenant: i64) -> Want<'_> {
            Want {
                tenant,
                ..self.want("")
            }
        }

        /// The same for one endpoint only.
        fn on(&self, tenant: i64, only: i64) -> Want<'_> {
            Want {
                forced: Some(only),
                ..self.of(tenant)
            }
        }

        /// Lets `count` requests of `tenant` wait.
        fn queue(&self, tenant: i64, count: usize) -> Vec<Waiting<'_>> {
            let want = self.of(tenant);
            let entered = (0..count).map(|_| self.balancer.enter(&want, Qos::Normal).ok());
            entered.map(|waiting| waiting.expect("waits")).collect()
        }

        /// Whether a request of `tenant` finds the queue full; it leaves again.
        fn is_full(&self, tenant: i64) -> bool {
            let entered = self.balancer.enter(&self.of(tenant), Qos::Normal);
            matches!(entered, Err(Err(NoSlot::Busy)))
        }

        /// How many lanes and sessions the queue holds.
        fn held(&self) -> [usize; 2] {
            let queue = &self.balancer.inner.lock().queues[&PROVIDER];
            [queue.lanes.len(), queue.sessions.len()]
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

        /// Endpoint 1 answered a tenant.
        fn answer(&self, tenant: i64, up: bool) {
            let balancer = &self.balancer;
            balancer.report_answer(1, Some(tenant), up, Instant::now());
        }

        fn is_healthy_for(&self, tenants: [i64; 2]) -> [bool; 2] {
            let model = self.catalog.by_name("m").expect("published");
            tenants.map(|tenant| self.balancer.is_healthy(model, tenant))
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
    async fn pins_belong_to_one_user_of_one_tenant_and_expire() {
        for (idle, tenant, user, expected) in [
            (3600, 0, 1, 1),
            (3600, 0, 2, 2),
            (3600, 1, 1, 2),
            (0, 0, 1, 2),
        ] {
            let setup = Setup::with_idle(&[unlimited(1), unlimited(2)], Duration::from_secs(idle));
            let pinned = Want {
                forced: Some(1),
                ..setup.want("s")
            };
            let _load = setup.now(&pinned);
            advance(SECOND).await;
            let want = Want {
                tenant,
                user,
                ..setup.want("s")
            };
            assert_eq!(
                endpoint(&setup.now(&want)),
                Ok(expected),
                "{idle} s, tenant {tenant}, user {user}"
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
    async fn answers_of_one_tenant_make_an_endpoint_unhealthy_for_that_tenant() {
        let (a, b) = ((1, false), (2, false));
        for (case, answers, expected) in [
            ("too few", &[a, a, b, b][..], [true, true]),
            ("one tenant", &[a, a, a], [false, true]),
            ("in turns", &[a, b, a, b, a], [false, true]),
            ("not in a row", &[a, a, (1, true), a, a], [true, true]),
            (
                "another tenant's answer",
                &[a, a, (2, true), a],
                [false, true],
            ),
            ("both", &[a, b, a, b, a, b], [false, false]),
        ] {
            let setup = Setup::new(&[unlimited(1)]);
            let answer = |&(tenant, up): &_| setup.answer(tenant, up);
            answers.iter().for_each(answer);
            let served = [1, 2].map(|tenant| setup.now(&setup.of(tenant)).is_ok());
            assert_eq!(served, expected, "{case}");
            assert_eq!(setup.is_healthy_for([1, 2]), expected, "{case}");
            let of_all = setup.balancer.load(1).healthy;
            assert_eq!(of_all, expected == [true, true], "{case}");
        }

        // A lost connection counts for all, and a tenant's 504 does not count with it.
        let setup = Setup::new(&[unlimited(1)]);
        setup.fail(1, 2);
        setup.answer(1, false);
        assert_eq!(setup.is_healthy_for([1, 2]), [true, true]);
        setup.fail(1, 1);
        assert_eq!(setup.is_healthy_for([1, 2]), [false, false]);
        setup.answer(2, true);
        assert_eq!(setup.is_healthy_for([1, 2]), [true, true]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_tenant_has_a_pause_and_a_trial_of_its_own() {
        let setup = Setup::new(&[unlimited(1)]);
        let pick = |tenant| setup.now(&setup.of(tenant));
        let fail = |tenant, times| (0..times).for_each(|_| setup.answer(tenant, false));
        let older = pick(2);
        fail(1, 3);
        advance(20 * SECOND).await;
        fail(2, 3);
        advance(10 * SECOND).await;
        let trial = pick(1);
        assert_eq!(endpoint(&trial), Ok(1));
        assert_eq!(
            endpoint(&pick(1)),
            Err(NoSlot::NoEndpoint),
            "a second trial"
        );
        // Of the older request: it prolongs the pause of its own tenant only.
        fail(2, 1);
        drop(older);
        assert_eq!(endpoint(&pick(1)), Err(NoSlot::NoEndpoint), "still tried");
        drop(trial);
        assert_eq!(endpoint(&pick(1)), Ok(1), "it ended unreported");
        advance(29 * SECOND).await;
        assert_eq!(endpoint(&pick(2)), Err(NoSlot::NoEndpoint), "a new pause");
        setup.answer(1, true);
        assert_eq!(setup.is_healthy_for([1, 2]), [true, false]);
        advance(SECOND).await;
        assert_eq!(endpoint(&pick(2)), Ok(1));

        // A tenant that is gone does not leave it unhealthy for ever.
        setup
            .balancer
            .retain_tenants(|tenant, provider| (tenant, provider) != (2, PROVIDER));
        assert!(setup.balancer.load(1).healthy);
        fail(1, 3);
        setup.balancer.retain_tenants(|tenant, _| tenant == 1);
        assert_eq!(setup.is_healthy_for([1, 2]), [false, true]);

        // After a lost connection as well, until the first good answer.
        let setup = Setup::new(&[unlimited(1)]);
        let pick = |tenant| setup.now(&setup.of(tenant));
        let both = || [1, 2].map(|tenant| endpoint(&pick(tenant)));
        setup.fail(1, 3);
        advance(UNHEALTHY).await;
        let trials = [1, 2].map(pick);
        assert_eq!(trials.each_ref().map(endpoint), [Ok(1); 2]);
        assert_eq!(both(), [Err(NoSlot::NoEndpoint); 2], "a second trial");
        let [of_1, of_2] = trials;
        drop(of_1);
        assert_eq!(both(), [Ok(1), Err(NoSlot::NoEndpoint)], "2 still tries");
        setup.fail(1, 1);
        drop(of_2);
        assert_eq!(both(), [Err(NoSlot::NoEndpoint); 2], "a pause for all");
        advance(UNHEALTHY).await;
        let _of_1 = pick(1);
        setup.answer(2, true);
        assert_eq!(both(), [Ok(1); 2]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_tenants_trial_waits_while_the_others_fill_the_only_endpoint() {
        let spare = Server {
            priority: 1,
            ..unlimited(2)
        };
        let (none, busy) = (Err(NoSlot::NoEndpoint), Err(NoSlot::Busy));
        // `None`: it is unhealthy for all.
        for (servers, failed_for, in_pause, when_due) in [
            (&[server(1)][..], Some(1), none, busy),
            (&[server(1), spare], Some(1), Ok(2), Ok(2)),
            (&[server(1)], None, none, busy),
        ] {
            let setup = Setup::new(servers);
            let running = setup.now(&setup.of(2));
            let fail = |_| (setup.balancer).report_answer(1, failed_for, false, Instant::now());
            (0..3).for_each(fail);
            let case = format!("of {}, failed for {failed_for:?}", servers.len());
            assert_eq!(endpoint(&setup.now(&setup.of(1))), in_pause, "{case}");
            advance(UNHEALTHY).await;
            // If it is unhealthy for all, the next one of tenant 2 is its trial.
            drop(running);
            let running = setup.now(&setup.of(2));
            assert_eq!(endpoint(&running), Ok(1), "{case}");
            assert_eq!(endpoint(&setup.now(&setup.of(1))), when_due, "{case}");
            let want = setup.on(1, 1);
            let mut waiting = pin!(setup.acquire(&want, Qos::Normal));
            assert!(poll!(&mut waiting).is_pending(), "{case}");
            drop(running);
            assert_eq!(endpoint(&waiting.await), Ok(1), "{case}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_balancer_does_not_take_over_endpoints_of_global_models() {
        let mut setup = Setup::new(&[unlimited(1)]);
        let model = setup.catalog.by_name("m").expect("published");
        let global = model.assigned([5, 1], &testing::unlimited(1, PROVIDER));
        setup.catalog = std::iter::once(global).collect();
        setup.balancer.refresh(&setup.catalog);
        let picked = setup.balancer.try_pick(&setup.want(""), false);
        assert_eq!(endpoint(&picked), Err(NoSlot::NoEndpoint));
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
    async fn at_most_256_requests_of_a_tenant_wait() {
        let setup = Setup::new(&[server(1)]);
        let running = setup.now(&setup.want(""));
        let want = setup.want("");
        let mut waiting: Vec<_> = (0..256)
            .map(|_| Box::pin(setup.acquire(&want, Qos::Low)))
            .collect();
        for request in &mut waiting {
            assert!(poll!(request).is_pending());
        }
        // A change of the tenant's class does not give it more places.
        let raised = Want {
            class: Qos::High,
            ..want
        };
        let refused = setup.acquire(&raised, Qos::High).await;
        assert_eq!(endpoint(&refused), Err(NoSlot::Busy));
        assert_eq!(want.arrived.elapsed(), Duration::ZERO);
        waiting.pop();
        let mut next = pin!(setup.acquire(&want, Qos::High));
        assert!(poll!(&mut next).is_pending());
        assert_eq!(setup.waiting(), 256);
        assert!(!setup.is_full(1), "another tenant has its own 256");
        drop(running);
        assert_eq!(endpoint(&next.await), Ok(1));
    }

    #[tokio::test(start_paused = true)]
    async fn beyond_4096_only_tenants_with_few_waiting_requests_add_one() {
        let setup = Setup::new(&[server(1)]);
        let _running = setup.now(&setup.want(""));
        let _others: Vec<_> = (10..25).map(|tenant| setup.queue(tenant, 256)).collect();
        let _sixteen = setup.queue(1, 16);
        let _fifteen = setup.queue(2, 15);
        let mut rest = setup.queue(3, 4096 - 15 * 256 - 16 - 15);
        assert_eq!(setup.waiting(), 4096);
        let full = || [1, 2, 3, 4].map(|tenant| setup.is_full(tenant));
        assert_eq!(full(), [true, false, true, false]);
        let _sixteenth = setup.queue(2, 1);
        assert_eq!(full(), [true, true, true, false]);
        rest.truncate(rest.len() - 2);
        assert_eq!(setup.waiting(), 4095);
        assert_eq!(full(), [false; 4]);
    }

    #[tokio::test(start_paused = true)]
    async fn tenants_take_turns_also_when_one_never_has_a_backlog() {
        let setup = Setup::new(&[server(1)]);
        let (single, many) = (setup.of(1), setup.of(2));
        // Taken without waiting, but it counts.
        let mut running = setup.now(&single);
        assert_eq!(endpoint(&running), Ok(1));
        // This one takes no slot, so it does not count.
        let count_tokens = setup.balancer.try_pick(&many, false);
        assert_eq!(endpoint(&count_tokens), Ok(1));
        let mut backlog: Vec<_> = (0..4)
            .map(|_| Box::pin(setup.acquire(&many, Qos::Normal)))
            .collect();
        for request in &mut backlog {
            assert!(poll!(request).is_pending());
        }
        for request in backlog {
            let mut next = Box::pin(setup.acquire(&single, Qos::High));
            assert!(poll!(&mut next).is_pending());
            drop(running);
            assert!(poll!(&mut next).is_pending(), "it had the last slot");
            let of_backlog = request.now_or_never().expect("its turn");
            assert_eq!(endpoint(&of_backlog), Ok(1));
            drop(of_backlog);
            running = next.now_or_never().expect("its turn");
            assert_eq!(endpoint(&running), Ok(1));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_slot_goes_to_the_tenant_served_longest_ago() {
        let setup = Setup::new(&[server(1)]);
        for tenant in [3, 3, 3, 1] {
            drop(setup.now(&setup.of(tenant)));
        }
        let running = setup.now(&setup.of(2));
        let served = Mutex::new(Vec::new());
        let request = async |tenant| {
            let pick = setup.acquire(&setup.of(tenant), Qos::Normal).await;
            served.lock().push((tenant, endpoint(&pick)));
        };
        let mut requests = pin!(futures_util::future::join_all(
            [1, 1, 2, 2, 3, 3].map(request)
        ));
        assert!(poll!(&mut requests).is_pending());
        drop(running);
        requests.await;
        let order = [3, 1, 2, 3, 1, 2];
        assert_eq!(*served.lock(), order.map(|tenant| (tenant, Ok(1))));
    }

    #[tokio::test(start_paused = true)]
    async fn several_free_slots_go_around_past_requests_that_must_wait() {
        let setup = Setup::new(&[server(1), server(2)]);
        let _running = [setup.now(&setup.on(9, 1)), setup.now(&setup.on(9, 2))];
        // Each tenant's first request cannot use what becomes free.
        let wants = [1, 2].map(|tenant| [1, 2, 2, 2].map(|only| setup.on(tenant, only)));
        let enter = |want| setup.balancer.enter(want, Qos::Normal).ok();
        let mut waiting: Vec<_> = wants.iter().flatten().filter_map(enter).collect();
        let raised = Server {
            max: 4,
            ..server(2)
        };
        setup.balancer.refresh(&catalog(&[server(1), raised]));
        let answered = waiting
            .iter_mut()
            .map(|waiting| waiting.answer.try_recv().is_ok());
        assert_eq!(
            answered.collect::<Vec<_>>(),
            [false, true, true, false, false, true, false, false]
        );
    }

    /// Lets 4,096 requests wait, two per session and half of them for endpoint 2, whose limit then
    /// becomes `max` and which fails. Returns how many still wait, and how long the change took.
    fn change_half(max: u32, failures: u32) -> (usize, Duration) {
        let setup = Setup::new(&[server(1), server(2)]);
        let running = [setup.now(&setup.on(0, 1)), setup.now(&setup.on(0, 2))];
        let enter = |n: i64| {
            let want = Want {
                session: Some(SessionKey::named(&(n / 2).to_be_bytes())),
                ..setup.on(n / 256, 1 + n / 2048)
            };
            setup.balancer.enter(&want, Qos::Normal).ok()
        };
        let waiting: Vec<_> = (0..4096).filter_map(enter).collect();
        assert_eq!(setup.waiting(), 4096);
        let changed = catalog(&[server(1), Server { max, ..server(2) }]);
        let start = std::time::Instant::now();
        setup.balancer.refresh(&changed);
        setup.fail(2, failures);
        let took = start.elapsed();
        let left = setup.waiting();
        // Empties the queue, so that it is not served for each one that leaves.
        setup.balancer.refresh(&catalog(&[]));
        drop((waiting, running));
        (left, took)
    }

    /// The bound is far above one pass over the queue and far below one pass per answer.
    #[tokio::test(start_paused = true)]
    async fn one_event_does_not_go_through_the_queue_for_every_answer() {
        for (name, max, failures) in [("limit lifted", 0, 0), ("endpoint down", 1, 3)] {
            let (left, took) = change_half(max, failures);
            assert_eq!(left, 2048, "{name}");
            assert!(took < SECOND, "{name}: {took:?}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_that_fails_is_not_a_turn() {
        let setup = Setup::new(&[server(1), server(2)]);
        let _on_2 = setup.now(&setup.on(1, 2));
        let on_1 = setup.now(&setup.on(2, 1));
        let wants = [setup.on(1, 2), setup.on(1, 1), setup.on(2, 1)];
        let [mut failing, mut first, mut second] = wants
            .each_ref()
            .map(|want| Box::pin(setup.acquire(want, Qos::Normal)));
        for request in [&mut failing, &mut first, &mut second] {
            assert!(poll!(request).is_pending());
        }
        setup.fail(2, 3);
        assert_eq!(endpoint(&failing.await), Err(NoSlot::NoEndpoint));
        drop(on_1);
        assert!(poll!(&mut second).is_pending());
        assert_eq!(endpoint(&first.await), Ok(1));
    }

    #[tokio::test(start_paused = true)]
    async fn the_class_of_a_tenant_goes_before_turns_and_arrival() {
        let setup = Setup::new(&[server(1)]);
        let running = setup.now(&setup.of(1));
        let served = Mutex::new(Vec::new());
        let request = async |tenant, class, qos| {
            let want = Want {
                class,
                ..setup.of(tenant)
            };
            let pick = setup.acquire(&want, qos).await;
            served.lock().push((tenant, class, endpoint(&pick)));
        };
        // The class of both tenants was raised while they had requests waiting.
        let mut requests = pin!(futures_util::future::join_all([
            request(1, Qos::Low, Qos::High),
            request(1, Qos::Normal, Qos::High),
            request(2, Qos::Normal, Qos::High),
            request(1, Qos::High, Qos::Low),
            request(2, Qos::High, Qos::Low),
        ]));
        assert!(poll!(&mut requests).is_pending());
        drop(running);
        requests.await;
        let order = [
            (2, Qos::High),
            (1, Qos::High),
            (2, Qos::Normal),
            (1, Qos::Normal),
            (1, Qos::Low),
        ];
        assert_eq!(
            *served.lock(),
            order.map(|(tenant, class)| (tenant, class, Ok(1)))
        );
        assert_eq!((setup.waiting(), setup.held()), (0, [0, 0]));
    }

    #[tokio::test(start_paused = true)]
    async fn a_waiter_that_leaves_passes_its_slot_on() {
        for given in [false, true] {
            let setup = Setup::new(&[server(1)]);
            let want = setup.want("");
            let mut running = Some(setup.now(&want));
            let other = Want {
                tenant: 1,
                class: Qos::High,
                ..setup.want("s")
            };
            let mut gone = Some(Box::pin(setup.acquire(&other, Qos::High)));
            let mut next = pin!(setup.acquire(&want, Qos::Low));
            assert!(poll!(gone.as_mut().expect("waits")).is_pending());
            assert!(poll!(&mut next).is_pending());
            drop(running.take_if(|_| given));
            drop(gone.take_if(|_| !given));
            let state = (setup.waiting(), setup.held(), setup.running(1));
            assert_eq!(state, (1, [1, 0], 1), "given: {given}");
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

    #[tokio::test(start_paused = true)]
    async fn a_request_that_was_passed_over_follows_a_later_one_of_its_session() {
        for (session, expected) in [("s", Ok(2)), ("t", Err(NoSlot::Busy))] {
            let setup = Setup::new(&[server(1), server(2)]);
            let on = |only, session| Want {
                forced: Some(only),
                ..setup.want(session)
            };
            let (_on_1, _on_2) = (setup.now(&on(1, "s")), setup.now(&on(2, "")));
            advance(SECOND).await;
            let (pinned, retry) = (setup.want("s"), on(2, session));
            let mut pinned = pin!(setup.acquire(&pinned, Qos::High));
            let mut retry = pin!(setup.acquire(&retry, Qos::Low));
            assert!(poll!(&mut pinned).is_pending() && poll!(&mut retry).is_pending());
            setup.balancer.refresh(&catalog(&[server(1), unlimited(2)]));
            let retry = retry.now_or_never().expect("woken");
            assert_eq!(endpoint(&retry), Ok(2), "{session}");
            let pinned = pinned.now_or_never().unwrap_or(Err(NoSlot::Busy));
            assert_eq!(endpoint(&pinned), expected, "{session}");
        }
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

    #[tokio::test(start_paused = true)]
    async fn health_flags_track_every_transition_and_never_skip_recovery() {
        let setup = Setup::new(&[unlimited(1), unlimited(2)]);
        let flags = || {
            (
                setup.balancer.has_degraded.load(Ordering::Acquire),
                setup.balancer.inner.lock().pool.down > 0,
            )
        };
        assert_eq!(flags(), (false, false));
        setup.balancer.report(1, true, Instant::now());
        assert_eq!(flags(), (false, false));

        // Global 1 failure -> recovery -> 2 more failures must stay healthy.
        setup.fail(1, 1);
        assert_eq!(flags(), (true, false));
        setup.balancer.report(1, true, Instant::now());
        assert_eq!(flags(), (false, false));
        setup.fail(1, 2);
        assert_eq!(endpoint(&setup.now(&setup.on(0, 1))), Ok(1));

        // 3 global failures -> Down; healthy report on another endpoint keeps flags set.
        setup.fail(1, 1);
        assert_eq!(flags(), (true, true));
        setup.balancer.report(2, true, Instant::now());
        assert_eq!(flags(), (true, true));
        assert!(!setup.balancer.load(1).healthy);
        setup.balancer.report_answer(1, None, true, Instant::now());
        assert_eq!(flags(), (false, false));

        // Per-tenant 1 failure -> recovery -> 2 more failures must stay healthy.
        setup.answer(1, false);
        assert_eq!(flags(), (true, false));
        setup.answer(1, true);
        assert_eq!(flags(), (false, false));
        setup.answer(1, false);
        setup.answer(1, false);
        assert_eq!(endpoint(&setup.now(&setup.on(1, 1))), Ok(1));

        // Per-tenant Down cleared by retain_tenants.
        setup.answer(1, false);
        assert_eq!(flags(), (true, true));
        setup.balancer.retain_tenants(|tenant, _| tenant != 1);
        assert_eq!(flags(), (false, false));

        // refresh removing a degraded idle endpoint clears flags.
        setup.fail(2, 1);
        assert_eq!(flags(), (true, false));
        setup.balancer.refresh(&catalog(&[unlimited(1)]));
        assert_eq!(flags(), (false, false));

        // refresh keeps an unavailable degraded/down endpoint until its last lease drops.
        for failures in [1, 3] {
            setup.balancer.refresh(&setup.catalog);
            let lease = setup.now(&setup.on(0, 2));
            setup.fail(2, failures);
            let expected = (true, failures == 3);
            assert_eq!(flags(), expected, "failures={failures}");
            setup.balancer.refresh(&catalog(&[unlimited(1)]));
            assert_eq!(flags(), expected, "still running, failures={failures}");
            drop(lease);
            assert_eq!(flags(), (false, false), "released, failures={failures}");
        }

        // Partial recovery across two endpoints leaves remaining degraded state set.
        setup.balancer.refresh(&setup.catalog);
        setup.fail(2, 1);
        setup.fail(1, 3);
        assert_eq!(flags(), (true, true));
        setup.balancer.report(1, true, Instant::now());
        assert_eq!(flags(), (true, false));
        let lease = setup.now(&setup.on(0, 1));
        setup.fail(1, 3);
        setup.balancer.refresh(&catalog(&[unlimited(2)]));
        assert_eq!(flags(), (true, true));
        drop(lease);
        assert_eq!(flags(), (true, false));
        setup.balancer.report(2, true, Instant::now());
        assert_eq!(flags(), (false, false));

        // Partial recovery within one endpoint's health_of leaves remaining entries set.
        setup.balancer.refresh(&setup.catalog);
        setup.answer(1, false);
        for _ in 0..3 {
            setup.answer(2, false);
        }
        assert_eq!(flags(), (true, true));
        setup.answer(1, true);
        assert_eq!(flags(), (true, true));
        setup.answer(1, false);
        assert_eq!(flags(), (true, true));
        setup.balancer.retain_tenants(|tenant, _| tenant != 2);
        assert_eq!(flags(), (true, false));
        setup.answer(1, true);
        assert_eq!(flags(), (false, false));
    }

    #[tokio::test(start_paused = true)]
    async fn waiting_skips_drop_lock_when_resolved_and_cleans_up_otherwise() {
        let setup = Setup::new(&[server(1)]);
        let want = setup.want("");
        let deadline = want.arrived + WAIT;

        // Resolved waiter must not lock balancer.inner in Waiting::drop.
        let running = setup.now(&want);
        let waiting = setup
            .balancer
            .enter(&want, Qos::Normal)
            .ok()
            .expect("waits");
        drop(running);
        let handle = tokio::runtime::Handle::current();
        let (tx, rx) = std::sync::mpsc::channel();
        let resolve = || {
            let _entered = handle.enter();
            let answer = waiting.answer(deadline).now_or_never().expect("ready");
            _ = tx.send(answer);
        };
        std::thread::scope(|scope| {
            let guard = setup.balancer.inner.lock();
            scope.spawn(resolve);
            let result = rx.recv_timeout(5 * SECOND);
            drop(guard);
            let answer = result.expect("Waiting::drop must not lock once resolved");
            assert_eq!(endpoint(&setup.balancer.pick(answer)), Ok(1));
        });

        // Unresolved waiter dropped before answer() leaves queue and releases any sent grant.
        let running = setup.now(&want);
        let cancelled = setup
            .balancer
            .enter(&want, Qos::Normal)
            .ok()
            .expect("waits");
        assert_eq!(setup.waiting(), 1);
        drop(cancelled);
        assert_eq!((setup.waiting(), setup.running(1)), (0, 1));

        let uncollected = setup
            .balancer
            .enter(&want, Qos::Normal)
            .ok()
            .expect("waits");
        drop(running);
        assert_eq!((setup.waiting(), setup.running(1)), (0, 1));
        drop(uncollected);
        assert_eq!((setup.waiting(), setup.running(1)), (0, 0));
    }

    #[tokio::test(start_paused = true)]
    async fn waiting_uses_initial_recovery_and_rechecks_after_first_pause() {
        let setup = Setup::new(&[server(1), server(2), server(3)]);
        let (_on_1, _on_3) = (setup.now(&setup.on(9, 1)), setup.now(&setup.on(9, 3)));
        setup.fail(1, 3);
        advance(5 * SECOND).await;
        setup.fail(2, 3);
        advance(5 * SECOND).await;

        let want = setup.of(1);
        let waiting = setup
            .balancer
            .enter(&want, Qos::Normal)
            .ok()
            .expect("waits");

        // Endpoint 1 wakes first at t=30s while still full; waiter re-checks and gets 2 at t=35s.
        let answer = waiting.answer(want.arrived + 40 * SECOND).await;
        assert_eq!(endpoint(&setup.balancer.pick(answer)), Ok(2));
        assert_eq!(want.arrived.elapsed(), 25 * SECOND);
    }
}
