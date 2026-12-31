//! Decides which endpoint serves a request, and lets requests wait for a free slot.
//!
//! One lock per provider covers that provider's slots, health, and queue, and no waiting request
//! can be served at the moment it is released: everything that can change what a waiting request
//! gets (a freed slot, a change of health, a moved pin, a new catalog) serves the queue before it
//! lets go of the shard lock, then updates the shared session-pin cache and wakes waiters outside
//! the lock. The end of an unhealthy endpoint's pause takes effect under the shard lock when a new
//! request or the timer of a waiting one finds that the time has come.

use std::{
    collections::{BTreeMap, VecDeque},
    hash::{DefaultHasher, Hash as _, Hasher as _},
    num::NonZeroU32,
    ops::Bound::{Excluded, Unbounded},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};

use arc_swap::ArcSwap;
use foldhash::{HashMap, HashMapExt as _};
use gk_policy::Qos;
use moka::{ops::compute::Op, sync::Cache};
use parking_lot::{Mutex, MutexGuard};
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
/// Flushed pin writes retained per shard so concurrent `lock_with_pin` calls stay linearizable
/// without looping under high pin-move churn.
const MAX_RECENT_FLUSHES: usize = 256;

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
    shard: Arc<ProviderShard>,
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
    shards: ArcSwap<Routing>,
    pins: Arc<Cache<PinKey, Pin>>,
    /// Number of shards whose `has_degraded` is `true`.
    degraded_shards: Arc<AtomicUsize>,
    /// Monotonic tie-breaker for [`Pin::turn`], shared across shards and `refresh` recreations.
    pin_turn: Arc<AtomicU64>,
    /// Serializes `refresh` and `retain_tenants`; never locked on request paths.
    /// Lock order: `admin` -> at most one `shard.inner` at a time.
    admin: Mutex<()>,
}

struct Routing {
    by_provider: HashMap<i64, Arc<ProviderShard>>,
    by_endpoint: HashMap<i64, Arc<ProviderShard>>,
}

struct ProviderShard {
    inner: Mutex<ShardInner>,
    /// `true` whenever any endpoint in this shard has failures > 0 or a non-empty `health_of`.
    has_degraded: AtomicBool,
    /// Incremented under `inner` whenever a batch of pin writes finishes flushing to `pins`.
    flush_epoch: AtomicU64,
    pins: Arc<Cache<PinKey, Pin>>,
}

struct ShardInner {
    pool: Pool,
    queue: Queue,
    /// Numbers the requests that wait, the slots that tenants take, and the passes over the queue.
    last_turn: u64,
    /// Scratch map for [`Self::serve_inner`]: how far the lanes were asked that went behind the
    /// others because of a slot.
    asked: HashMap<(Qos, i64), Turn>,
    /// Pin writes emitted under this lock that have not yet finished flushing to `moka`.
    /// Empty on steady-state pinned hits.
    pending_pins: HashMap<PinKey, (Pin, usize)>,
    /// Bounded tail of recently flushed `(flush_epoch, key, pin)` entries so concurrent readers
    /// that loaded `flush_epoch` before a flush can fold it without retrying.
    recent_flushes: VecDeque<(u64, PinKey, Pin)>,
    /// Highest `flush_epoch` evicted from `recent_flushes`.
    evicted_epoch: u64,
    /// Mirrors [`ProviderShard::flush_epoch`].
    flush_epoch: u64,
}

struct Enqueued {
    ticket: Ticket,
    answer: oneshot::Receiver<Answer>,
    next_recovery: Option<Instant>,
    wakes: Wakes,
    pin_writes: PinWrites,
}

/// The requests waiting for a provider, in one lane per tenant and class.
#[derive(Default)]
struct Queue {
    /// None is empty.
    lanes: BTreeMap<LaneKey, BTreeMap<Turn, Waiter>>,
    /// Per-tenant fairness counter and waiting counts.
    tenants: HashMap<i64, TenantMeta>,
    /// In all lanes.
    waiting: usize,
    /// Those the waiting requests belong to.
    sessions: HashMap<PinKey, Session>,
}

#[derive(Default, Clone, Copy)]
struct TenantMeta {
    /// The number of the last slot the tenant took. It outlives the tenant's lanes: otherwise one
    /// that always comes back with a single request would go before a backlog every time.
    served: u64,
    /// Requests of the tenant waiting across all classes.
    waiting: usize,
    /// Bitmask of active [`Qos`] classes with non-empty lanes for the tenant.
    classes: u8,
}

struct Session {
    /// Its latest pinned [`Pin`]. Kept updated under the shard lock because [`Balancer::pins`]
    /// is read outside the lock.
    pin: Option<Pin>,
    /// Requests waiting.
    waiting: usize,
    /// The last pass that left one of them waiting.
    passed: u64,
}

/// Position of a lane: by class of the tenant, then by [`TenantMeta::served`].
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

struct Pending {
    answer: oneshot::Sender<Answer>,
    result: Answer,
    candidates: Vec<Candidate>,
}

/// Side effects collected under a shard lock to flush after releasing it.
#[derive(Default)]
enum Batch<T> {
    #[default]
    None,
    One(T),
    Many(Vec<T>),
}

type Wakes = Batch<Pending>;
type PinWrites = Batch<(PinKey, Pin)>;

type Answer = Result<Grant, NoSlot>;

/// A slot that was taken. It must end up in a [`Lease`] or in [`ShardInner::release`].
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
    last_trial: u64,
    /// Counts of endpoint `health` and `health_of` entries not in `Health::UP`, or in `Down`.
    degraded: usize,
    down: usize,
    degraded_shards: Arc<AtomicUsize>,
    pin_turn: Arc<AtomicU64>,
}

struct Endpoint {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Pin {
    endpoint: i64,
    /// When the request that set it arrived.
    arrived: Instant,
    /// Global monotonic turn when the pin was written; breaks ties for equal `arrived`.
    turn: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResolvedPin {
    Pin(Option<Pin>),
    Retry,
}

impl Pin {
    fn is_newer_than(self, other: Self) -> bool {
        (self.arrived, self.turn) > (other.arrived, other.turn)
    }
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
            shards: ArcSwap::from_pointee(Routing {
                by_provider: HashMap::new(),
                by_endpoint: HashMap::new(),
            }),
            pins: Arc::new(
                Cache::builder()
                    .max_capacity(MAX_PINS)
                    .time_to_idle(session_idle)
                    .build(),
            ),
            degraded_shards: Arc::new(AtomicUsize::new(0)),
            pin_turn: Arc::new(AtomicU64::new(0)),
            admin: Mutex::new(()),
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
        let Some(shard) = self.shard_for(want.model.pool()) else {
            return Err(NoSlot::NoEndpoint);
        };
        let answer = match Self::enter_shard(&shard, want, qos) {
            Ok(waiting) => waiting.answer(deadline).await,
            Err(answer) => answer,
        };
        pick(shard, answer)
    }

    /// Never waits. Without `slot`, the request does not count as running, a full endpoint can
    /// serve it too, and it leaves the session's pin alone.
    pub fn try_pick(self: &Arc<Self>, want: &Want<'_>, slot: bool) -> Result<Pick, NoSlot> {
        let routing = self.shards.load();
        let Some(shard) = routing.by_provider.get(&want.model.pool()) else {
            return Err(NoSlot::NoEndpoint);
        };
        let (placed, wakes, pin_writes) = {
            let (mut inner, pre_pin) = shard.lock_with_pin(want.pin_key());
            inner.place(want, slot, pre_pin)
        };
        shard.flush(&pin_writes, wakes);
        pick(Arc::clone(shard), placed.unwrap_or(Err(NoSlot::Busy)))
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
        if up && self.degraded_shards.load(Ordering::Acquire) == 0 {
            return;
        }
        let routing = self.shards.load();
        let Some(shard) = routing.by_endpoint.get(&endpoint) else {
            return; // removed meanwhile
        };
        if up && !shard.has_degraded.load(Ordering::Acquire) {
            return;
        }
        let (wakes, pin_writes) = shard.report_answer(endpoint, tenant, up, now);
        shard.flush(&pin_writes, wakes);
    }

    /// Forgets what tenants found at a provider that they may not use any more. Call it before
    /// [`Self::refresh`], which serves the queue.
    pub fn retain_tenants(&self, may_use: impl Fn(i64, i64) -> bool) {
        let _admin = self.admin.lock();
        let routing = self.shards.load();
        for (&provider, shard) in &routing.by_provider {
            let mut inner = shard.inner.lock();
            let mut changed = false;
            for endpoint in inner.pool.endpoints.values_mut() {
                let before = endpoint.health_of.len();
                endpoint
                    .health_of
                    .retain(|&tenant, _| may_use(tenant, provider));
                changed |= endpoint.health_of.len() != before;
            }
            if changed {
                inner.pool.sync_health(&shard.has_degraded);
            }
        }
    }

    /// An endpoint that is not in the catalog is idle and healthy.
    pub fn load(&self, endpoint: i64) -> Load {
        const IDLE: Load = Load {
            running: 0,
            healthy: true,
        };
        let routing = self.shards.load();
        let Some(shard) = routing.by_endpoint.get(&endpoint) else {
            return IDLE;
        };
        shard
            .inner
            .lock()
            .pool
            .endpoints
            .get(&endpoint)
            .map_or(IDLE, |endpoint| Load {
                running: endpoint.running,
                healthy: endpoint.health.is_up() && endpoint.health_of.values().all(Health::is_up),
            })
    }

    /// Whether the model has an enabled endpoint that works for the tenant.
    pub fn is_healthy(&self, model: &Model, tenant: i64) -> bool {
        let enabled = model.routes.iter().map(|route| &route.endpoint);
        let mut enabled = enabled.filter(|endpoint| endpoint.enabled);
        let routing = self.shards.load();
        let Some(shard) = routing.by_provider.get(&model.pool()) else {
            return enabled.next().is_some();
        };
        let inner = shard.inner.lock();
        enabled.any(|endpoint| {
            let state = inner.pool.endpoints.get(&endpoint.id);
            state.is_none_or(|state| state.health_for(tenant).all(Health::is_up))
        })
    }

    /// How many requests wait for an endpoint of the provider.
    pub fn waiting(&self, provider: i64) -> usize {
        self.shards
            .load()
            .by_provider
            .get(&provider)
            .map_or(0, |shard| shard.inner.lock().queue.waiting)
    }

    /// Takes over the endpoints of `catalog`, without those of global models, which belong to the
    /// balancer of the service. Call it before requests see the new catalog: an endpoint that is not
    /// known here is not used. Requests that wait for a removed or disabled endpoint go elsewhere or
    /// fail; a raised limit lets some of them start.
    pub fn refresh(&self, catalog: &Catalog) {
        let admin = self.admin.lock();
        let old = self.shards.load();
        let mut catalog_eps: HashMap<i64, Vec<(i64, bool, Option<NonZeroU32>)>> = HashMap::new();
        for model in catalog.models().filter(|model| model.global.is_none()) {
            for route in &*model.routes {
                catalog_eps.entry(model.provider_id).or_default().push((
                    route.endpoint.id,
                    route.endpoint.enabled,
                    route.endpoint.max_running,
                ));
            }
        }
        let mut new_routing = Routing {
            by_provider: HashMap::with_capacity(catalog_eps.len()),
            by_endpoint: HashMap::new(),
        };
        let mut to_flush = Vec::new();
        let mut refresh_one = |provider, shard: Arc<ProviderShard>, updates: &[_]| {
            let (wakes, pin_writes, kept) =
                shard.refresh_endpoints(updates, &mut new_routing.by_endpoint);
            if kept {
                new_routing.by_provider.insert(provider, Arc::clone(&shard));
            }
            if !wakes.is_empty() || !pin_writes.is_empty() {
                to_flush.push((shard, pin_writes, wakes));
            }
        };
        for (&provider, old_shard) in &old.by_provider {
            let updates = catalog_eps.remove(&provider).unwrap_or_default();
            refresh_one(provider, Arc::clone(old_shard), &updates);
        }
        for (provider, updates) in catalog_eps {
            let shard = Arc::new(ProviderShard::new(
                Arc::clone(&self.pins),
                Arc::clone(&self.degraded_shards),
                Arc::clone(&self.pin_turn),
            ));
            refresh_one(provider, shard, &updates);
        }
        self.shards.store(Arc::new(new_routing));
        drop(old);
        drop(admin);
        for (shard, pin_writes, wakes) in to_flush {
            shard.flush(&pin_writes, wakes);
        }
    }

    fn shard_for(&self, provider: i64) -> Option<Arc<ProviderShard>> {
        self.shards
            .load()
            .by_provider
            .get(&provider)
            .map(Arc::clone)
    }

    /// Answers at once if possible, else joins the provider shard's queue.
    fn enter_shard(
        shard: &Arc<ProviderShard>,
        want: &Want<'_>,
        qos: Qos,
    ) -> Result<Waiting, Answer> {
        let (mut inner, pre_pin) = shard.lock_with_pin(want.pin_key());
        let (placed, mut wakes, mut pin_writes) = inner.place(want, true, pre_pin);
        if let Some(answer) = placed {
            drop(inner);
            shard.flush(&pin_writes, wakes);
            return Err(answer);
        }
        let effective_pin = inner.effective_pin(want.pin_key(), pre_pin);
        let enqueued = inner.enqueue(want, qos, effective_pin);
        drop(inner);
        let result = enqueued.map(|enqueued| {
            wakes.extend(enqueued.wakes);
            pin_writes.extend(enqueued.pin_writes);
            Waiting {
                shard: Arc::clone(shard),
                ticket: enqueued.ticket,
                answer: enqueued.answer,
                next_recovery: enqueued.next_recovery,
                resolved: false,
            }
        });
        shard.flush(&pin_writes, wakes);
        result
    }
}

impl Want<'_> {
    fn pin_key(&self) -> Option<PinKey> {
        self.session.map(|session| PinKey {
            tenant: self.tenant,
            user: self.user,
            model: self.model.id,
            session,
        })
    }
}

fn pick(shard: Arc<ProviderShard>, answer: Answer) -> Result<Pick, NoSlot> {
    answer.map(|grant| Pick {
        route: grant.route,
        was_pinned: grant.was_pinned,
        lease: Lease { shard, grant },
    })
}

impl ProviderShard {
    fn new(
        pins: Arc<Cache<PinKey, Pin>>,
        degraded_shards: Arc<AtomicUsize>,
        pin_turn: Arc<AtomicU64>,
    ) -> Self {
        Self {
            inner: Mutex::new(ShardInner {
                pool: Pool {
                    endpoints: HashMap::new(),
                    last_trial: 0,
                    degraded: 0,
                    down: 0,
                    degraded_shards,
                    pin_turn,
                },
                queue: Queue::default(),
                last_turn: 0,
                asked: HashMap::new(),
                pending_pins: HashMap::new(),
                recent_flushes: VecDeque::new(),
                evicted_epoch: 0,
                flush_epoch: 0,
            }),
            has_degraded: AtomicBool::new(false),
            flush_epoch: AtomicU64::new(0),
            pins,
        }
    }

    /// Reads the latest pin for `key` outside the shard lock, then acquires `self.inner` while
    /// preserving linearizability against concurrent in-flight and just-flushed pin writes.
    fn lock_with_pin(&self, key: Option<PinKey>) -> (MutexGuard<'_, ShardInner>, Option<Pin>) {
        let Some(key) = key else {
            return (self.inner.lock(), None);
        };
        loop {
            let epoch = self.flush_epoch.load(Ordering::Acquire);
            let pre_pin = self.pins.get(&key);
            let inner = self.inner.lock();
            if let ResolvedPin::Pin(pin) = inner.resolve_pin(key, epoch, pre_pin) {
                return (inner, pin);
            }
            drop(inner);
        }
    }

    fn release_locked(&self, grant: Grant) -> (Wakes, PinWrites) {
        self.inner.lock().release(grant, &self.has_degraded)
    }

    fn release_and_flush(&self, grant: Grant) {
        let (wakes, pin_writes) = self.release_locked(grant);
        self.flush(&pin_writes, wakes);
    }

    fn refresh_endpoints(
        self: &Arc<Self>,
        updates: &[(i64, bool, Option<NonZeroU32>)],
        by_endpoint: &mut HashMap<i64, Arc<Self>>,
    ) -> (Wakes, PinWrites, bool) {
        let mut inner = self.inner.lock();
        let endpoints = &mut inner.pool.endpoints;
        for endpoint in endpoints.values_mut() {
            endpoint.available = false;
        }
        for &(id, enabled, max_running) in updates {
            let endpoint = endpoints.entry(id).or_insert_with(|| Endpoint {
                available: false,
                max_running: None,
                running: 0,
                health: Health::UP,
                health_of: HashMap::new(),
            });
            endpoint.available = enabled;
            endpoint.max_running = max_running;
        }
        let before = endpoints.len();
        endpoints.retain(|_, endpoint| endpoint.is_needed());
        if endpoints.len() != before {
            inner.pool.sync_health(&self.has_degraded);
        }
        for &id in inner.pool.endpoints.keys() {
            by_endpoint.insert(id, Arc::clone(self));
        }
        let kept = !inner.pool.endpoints.is_empty();
        let (wakes, pin_writes) = inner.serve();
        drop(inner);
        (wakes, pin_writes, kept)
    }

    fn report_answer(
        &self,
        endpoint: i64,
        tenant: Option<i64>,
        up: bool,
        now: Instant,
    ) -> (Wakes, PinWrites) {
        let mut inner = self.inner.lock();
        let Some(state) = inner.pool.endpoints.get_mut(&endpoint) else {
            return (Wakes::None, PinWrites::None); // removed meanwhile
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
        inner
            .pool
            .adjust_health(global.0, global.1, &self.has_degraded);
        inner
            .pool
            .adjust_health(per_tenant.0, per_tenant.1, &self.has_degraded);
        if has_changed {
            inner.serve()
        } else {
            (Wakes::None, PinWrites::None)
        }
    }

    fn flush_pins(&self, writes: &PinWrites) {
        let entries = writes.as_slice();
        if entries.is_empty() {
            return;
        }
        for &(key, pin) in entries {
            write_pin(&self.pins, key, pin);
        }
        let mut inner = self.inner.lock();
        inner.flush_epoch += 1;
        let epoch = inner.flush_epoch;
        for &(key, pin) in entries {
            inner.finish_flushed_pin(epoch, key, pin);
        }
        self.flush_epoch.store(inner.flush_epoch, Ordering::Release);
    }

    fn flush(&self, pin_writes: &PinWrites, mut pending: Wakes) {
        self.flush_pins(pin_writes);
        loop {
            let list = match pending {
                Wakes::None => return,
                Wakes::One(item) => {
                    pending = self.send_one(item);
                    continue;
                }
                Wakes::Many(list) => list,
            };
            pending = Wakes::None;
            for item in list {
                pending.extend(self.send_one(item));
            }
        }
    }

    fn send_one(&self, item: Pending) -> Wakes {
        let Pending {
            answer,
            result,
            candidates,
        } = item;
        drop(candidates);
        if let Err(Ok(grant)) = answer.send(result) {
            let (wakes, pin_writes) = self.release_locked(grant);
            self.flush_pins(&pin_writes);
            wakes
        } else {
            Wakes::None
        }
    }
}

impl<T> Batch<T> {
    const fn is_empty(&self) -> bool {
        matches!(self, Self::None)
    }

    fn as_slice(&self) -> &[T] {
        match self {
            Self::None => &[],
            Self::One(item) => std::slice::from_ref(item),
            Self::Many(list) => list,
        }
    }

    fn push(&mut self, item: T) {
        match std::mem::take(self) {
            Self::None => *self = Self::One(item),
            Self::One(first) => *self = Self::Many(vec![first, item]),
            Self::Many(mut list) => {
                list.push(item);
                *self = Self::Many(list);
            }
        }
    }

    fn extend(&mut self, other: Self) {
        match other {
            Self::None => {}
            Self::One(item) => self.push(item),
            Self::Many(items) => match std::mem::take(self) {
                Self::None => *self = Self::Many(items),
                Self::One(first) => {
                    let mut list = Vec::with_capacity(1 + items.len());
                    list.push(first);
                    list.extend(items);
                    *self = Self::Many(list);
                }
                Self::Many(mut existing) => {
                    existing.extend(items);
                    *self = Self::Many(existing);
                }
            },
        }
    }
}

fn write_pin(pins: &Cache<PinKey, Pin>, key: PinKey, new_pin: Pin) {
    pins.entry(key).and_compute_with(|existing| {
        let keep_existing = existing.is_some_and(|entry| entry.into_value().is_newer_than(new_pin));
        if keep_existing {
            Op::Nop
        } else {
            Op::Put(new_pin)
        }
    });
}

fn newer_pin(a: Option<Pin>, b: Option<Pin>) -> Option<Pin> {
    match (a, b) {
        (Some(pa), Some(pb)) => Some(if pb.is_newer_than(pa) { pb } else { pa }),
        (a, b) => a.or(b),
    }
}

const fn qos_bit(class: Qos) -> u8 {
    match class {
        Qos::High => 1 << 0,
        Qos::Normal => 1 << 1,
        Qos::Low => 1 << 2,
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.shard.release_and_flush(self.grant);
    }
}

/// A request in the queue. Dropping it leaves the queue and gives back a slot that was handed over
/// but not picked up.
struct Waiting {
    shard: Arc<ProviderShard>,
    ticket: Ticket,
    answer: oneshot::Receiver<Answer>,
    next_recovery: Option<Instant>,
    resolved: bool,
}

impl Waiting {
    async fn answer(mut self, deadline: Instant) -> Answer {
        let mut recovery = self.next_recovery.take();
        loop {
            let until = recovery.map_or(deadline, |at| at.min(deadline));
            match timeout_at(until, &mut self.answer).await {
                Ok(answer) => {
                    self.resolved = true;
                    return answer.unwrap_or(Err(NoSlot::Busy));
                }
                Err(_) if until == deadline => return Err(NoSlot::Busy),
                Err(_) => recovery = self.poll_recovery(),
            }
        }
    }

    fn poll_recovery(&self) -> Option<Instant> {
        let mut guard = self.shard.inner.lock();
        let (wakes, pin_writes) = guard.serve_recovered();
        let recovery = guard.next_recovery(self.ticket);
        drop(guard);
        self.shard.flush(&pin_writes, wakes);
        recovery
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        if self.resolved {
            return;
        }
        let removed = self.shard.inner.lock().queue.leave(self.ticket);
        if removed.is_some() {
            return;
        }
        // `leave` returned `None`, so this waiter was already popped for a wake.
        // Closing before `try_recv` ensures either we reclaim the grant here or the waker
        // observes `Err(Ok(grant))` and releases it.
        self.answer.close();
        if let Ok(Ok(grant)) = self.answer.try_recv() {
            self.shard.release_and_flush(grant);
        } else {
            #[cfg(test)]
            tests::after_empty_drop_try_recv();
        }
    }
}

impl Queue {
    fn lane_key(&self, class: Qos, tenant: i64) -> LaneKey {
        let served = self.tenants.get(&tenant).map_or(0, |meta| meta.served);
        (class, served, tenant)
    }

    fn is_full_for(&self, tenant: i64) -> bool {
        let own = self.tenants.get(&tenant).map_or(0, |meta| meta.waiting);
        own >= MAX_WAITING || (self.waiting >= MAX_WAITING_TOTAL && own >= ALWAYS_WAITING)
    }

    fn get(&self, ticket: Ticket) -> Option<&Waiter> {
        let key = self.lane_key(ticket.class, ticket.tenant);
        self.lanes.get(&key)?.get(&ticket.turn)
    }

    fn session_pin(&self, key: Option<PinKey>) -> Option<Pin> {
        self.sessions.get(&key?)?.pin
    }

    fn join(&mut self, ticket: Ticket, waiter: Waiter, pre_pin: Option<Pin>) -> bool {
        let mut pin_changed = false;
        if let Some(key) = waiter.ask.pin {
            let session = self.sessions.entry(key).or_insert_with(|| Session {
                pin: None,
                waiting: 0,
                passed: 0,
            });
            let next_pin = newer_pin(session.pin, pre_pin);
            pin_changed = session.waiting > 0 && next_pin != session.pin;
            session.pin = next_pin;
            session.waiting += 1;
        }
        let meta = self.tenants.entry(ticket.tenant).or_default();
        let key = (ticket.class, meta.served, ticket.tenant);
        self.lanes
            .entry(key)
            .or_default()
            .insert(ticket.turn, waiter);
        meta.waiting += 1;
        meta.classes |= qos_bit(ticket.class);
        self.waiting += 1;
        pin_changed
    }

    fn leave(&mut self, ticket: Ticket) -> Option<Waiter> {
        let meta = self.tenants.get_mut(&ticket.tenant)?;
        let key = (ticket.class, meta.served, ticket.tenant);
        let lane = self.lanes.get_mut(&key)?;
        let waiter = lane.remove(&ticket.turn)?;
        if lane.is_empty() {
            self.lanes.remove(&key);
            meta.classes &= !qos_bit(ticket.class);
        }
        meta.waiting -= 1;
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
        let meta = self.tenants.entry(tenant).or_default();
        let old_served = meta.served;
        let classes = meta.classes;
        meta.served = number;
        if classes == 0 {
            return;
        }
        for class in [Qos::High, Qos::Normal, Qos::Low] {
            if classes & qos_bit(class) != 0
                && let Some(lane) = self.lanes.remove(&(class, old_served, tenant))
            {
                self.lanes.insert((class, number, tenant), lane);
            }
        }
    }

    /// Asks the requests of a lane that come after `asked`, up to the first one that can have a slot,
    /// and returns those that no endpoint can serve.
    fn next_to_serve(
        &mut self,
        lane: LaneKey,
        asked: Option<&Turn>,
        pass: u64,
        pool: &Pool,
    ) -> (Option<(Ticket, Candidate, Option<Pin>)>, Wakes) {
        let (class, _, tenant) = lane;
        let turns = (asked.map_or(Unbounded, Excluded), Unbounded);
        let mut failed = Vec::new();
        let mut wakes = Wakes::None;
        let Some(entries) = self.lanes.get(&lane) else {
            return (None, wakes);
        };
        let next = entries.range(turns).find_map(|(&turn, waiter)| {
            let session = waiter.ask.pin.and_then(|key| self.sessions.get_mut(&key));
            let pin = session.as_ref().and_then(|session| session.pin);
            let pinned = pin.map(|pin| pin.endpoint);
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
                .map(|to| (ticket, to, pin))
        });
        for (ticket, error) in failed {
            if let Some(waiter) = self.leave(ticket) {
                wakes.push(Pending {
                    answer: waiter.answer,
                    result: Err(error),
                    candidates: waiter.candidates,
                });
            }
        }
        (next, wakes)
    }

    /// The pin of a session moved. Returns the session if any of its requests wait.
    fn move_pin(&mut self, key: Option<PinKey>, pin: Pin) -> Option<&Session> {
        let session = self.sessions.get_mut(&key?)?;
        session.pin = newer_pin(session.pin, Some(pin));
        Some(session)
    }
}

fn record_pending_pin(
    pending_pins: &mut HashMap<PinKey, (Pin, usize)>,
    pin_writes: &mut PinWrites,
    key: PinKey,
    pin: Pin,
) {
    pending_pins
        .entry(key)
        .and_modify(|(existing, count)| {
            if pin.is_newer_than(*existing) {
                *existing = pin;
            }
            *count += 1;
        })
        .or_insert((pin, 1));
    pin_writes.push((key, pin));
}

impl ShardInner {
    fn resolve_pin(&self, key: PinKey, epoch: u64, pre_pin: Option<Pin>) -> ResolvedPin {
        let mut pin = pre_pin;
        if !self.pending_pins.is_empty()
            && let Some(&(pending, _)) = self.pending_pins.get(&key)
        {
            pin = newer_pin(pin, Some(pending));
        }
        if epoch < self.evicted_epoch {
            return ResolvedPin::Retry;
        }
        if self.flush_epoch != epoch {
            let recent = self
                .recent_flushes
                .iter()
                .rev()
                .take_while(|&&(flushed_at, _, _)| flushed_at > epoch)
                .filter(|&&(_, flushed_key, _)| flushed_key == key);
            for &(_, _, flushed_pin) in recent {
                pin = newer_pin(pin, Some(flushed_pin));
            }
        }
        ResolvedPin::Pin(pin)
    }

    fn pending_pin(&self, key: Option<PinKey>) -> Option<Pin> {
        self.pending_pins.get(&key?).map(|&(pin, _)| pin)
    }

    fn effective_pin(&self, key: Option<PinKey>, pre_pin: Option<Pin>) -> Option<Pin> {
        newer_pin(
            self.pending_pin(key),
            newer_pin(self.queue.session_pin(key), pre_pin),
        )
    }

    fn record_pin(&mut self, key: PinKey, pin: Pin, pin_writes: &mut PinWrites) {
        record_pending_pin(&mut self.pending_pins, pin_writes, key, pin);
    }

    fn finish_flushed_pin(&mut self, epoch: u64, key: PinKey, pin: Pin) {
        if let Some((_, count)) = self.pending_pins.get_mut(&key) {
            *count -= 1;
            if *count == 0 {
                self.pending_pins.remove(&key);
            }
        }
        self.recent_flushes.push_back((epoch, key, pin));
        while self.recent_flushes.len() > MAX_RECENT_FLUSHES {
            if let Some((evicted, _, _)) = self.recent_flushes.pop_front() {
                self.evicted_epoch = self.evicted_epoch.max(evicted);
            }
        }
    }

    fn enqueue(
        &mut self,
        want: &Want<'_>,
        qos: Qos,
        pre_pin: Option<Pin>,
    ) -> Result<Enqueued, Answer> {
        if self.queue.is_full_for(want.tenant) {
            return Err(Err(NoSlot::Busy));
        }
        self.last_turn += 1;
        let ticket = Ticket {
            tenant: want.tenant,
            class: want.class,
            turn: (qos, want.arrived, self.last_turn),
        };
        let (sender, answer) = oneshot::channel();
        let waiter = Waiter {
            ask: want.ask(true),
            candidates: want.candidates().collect(),
            answer: sender,
        };
        let pin_changed = self.queue.join(ticket, waiter, pre_pin);
        let (wakes, pin_writes) = if pin_changed {
            self.serve_inner(None)
        } else {
            (Wakes::None, PinWrites::None)
        };
        let next_recovery = (self.pool.down > 0)
            .then(|| self.next_recovery(ticket))
            .flatten();
        Ok(Enqueued {
            ticket,
            answer,
            next_recovery,
            wakes,
            pin_writes,
        })
    }

    /// When the next pause of an endpoint that could serve a waiting request ends; in the past if
    /// nobody has ended it yet. An endpoint that fails later is not due before the request's own
    /// deadline.
    fn next_recovery(&self, ticket: Ticket) -> Option<Instant> {
        let waiter = self.queue.get(ticket)?;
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
    fn place(
        &mut self,
        want: &Want<'_>,
        takes_slot: bool,
        pre_pin: Option<Pin>,
    ) -> (Option<Answer>, Wakes, PinWrites) {
        let (mut wakes, mut pin_writes) = self.serve_recovered();
        let ask = want.ask(takes_slot);
        let pin = self.effective_pin(ask.pin, pre_pin);
        let pinned = pin.map(|pin| pin.endpoint);
        let Some(choice) = self.pool.choose(ask, pinned, want.candidates()) else {
            return (None, wakes, pin_writes);
        };
        let to = match choice {
            Ok(to) => to,
            Err(error) => return (Some(Err(error)), wakes, pin_writes),
        };
        let (grant, pin_write) = self.pool.take(ask, pin, to);
        if !takes_slot {
            return (Some(Ok(grant)), wakes, pin_writes);
        }
        self.last_turn += 1;
        self.queue.count_slot(want.tenant, self.last_turn);
        let Some((key, new_pin)) = pin_write else {
            return (Some(Ok(grant)), wakes, pin_writes);
        };
        self.record_pin(key, new_pin, &mut pin_writes);
        // A waiting request of the session may now have an endpoint with a free slot.
        if self.queue.waiting > 0 && self.queue.move_pin(Some(key), new_pin).is_some() {
            let (more_wakes, more_pins) = self.serve_inner(None);
            wakes.extend(more_wakes);
            pin_writes.extend(more_pins);
        }
        (Some(Ok(grant)), wakes, pin_writes)
    }

    /// Lets the waiting requests go first when the pause of an endpoint is over.
    fn serve_recovered(&mut self) -> (Wakes, PinWrites) {
        if self.pool.end_pauses() {
            self.serve_inner(None)
        } else {
            (Wakes::None, PinWrites::None)
        }
    }

    /// Ends any due pauses and serves waiting requests.
    fn serve(&mut self) -> (Wakes, PinWrites) {
        self.pool.end_pauses();
        self.serve_inner(None)
    }

    /// Answers every waiting request that no longer has to wait, in the order of their turns.
    ///
    /// One pass asks each request once: a slot that was given away does not help those that were
    /// left waiting before. Only a moved pin can, and then a new pass starts. When `only_freed` is
    /// `Some(ep)`, stops once that single freed slot is filled (unless a pin moved).
    fn serve_inner(&mut self, mut only_freed: Option<i64>) -> (Wakes, PinWrites) {
        let mut wakes = Wakes::None;
        let mut pin_writes = PinWrites::None;
        if self.queue.waiting == 0 {
            return (wakes, pin_writes);
        }
        let Self {
            pool,
            queue,
            last_turn,
            asked,
            pending_pins,
            ..
        } = self;
        *last_turn += 1;
        let mut pass = *last_turn;
        let mut after = Unbounded;
        asked.clear();
        while let Some((&lane, _)) = queue.lanes.range((after, Unbounded)).next() {
            after = Excluded(lane);
            let (class, _, tenant) = lane;
            let (next, failed) = queue.next_to_serve(lane, asked.get(&(class, tenant)), pass, pool);
            wakes.extend(failed);
            let Some((ticket, to, pin)) = next else {
                continue;
            };
            let Some(waiter) = queue.leave(ticket) else {
                continue;
            };
            let ask = waiter.ask;
            let (grant, pin_write) = pool.take(ask, pin, to);
            wakes.push(Pending {
                answer: waiter.answer,
                result: Ok(grant),
                candidates: waiter.candidates,
            });
            *last_turn += 1;
            queue.count_slot(tenant, *last_turn);
            asked.insert((class, tenant), ticket.turn);
            let moved = pin_write.is_some();
            let restart = if let Some((key, new_pin)) = pin_write {
                record_pending_pin(pending_pins, &mut pin_writes, key, new_pin);
                queue
                    .move_pin(Some(key), new_pin)
                    .is_some_and(|session| session.passed == pass)
            } else {
                false
            };
            if restart {
                only_freed = None;
                *last_turn += 1;
                pass = *last_turn;
                after = Unbounded;
                asked.clear();
            } else if moved {
                only_freed = None;
            } else if let Some(freed) = only_freed
                && !pool.endpoints.get(&freed).is_some_and(|e| e.has_room(true))
            {
                break;
            }
        }
        (wakes, pin_writes)
    }

    fn release(&mut self, grant: Grant, has_degraded: &AtomicBool) -> (Wakes, PinWrites) {
        let Some(endpoint) = self.pool.endpoints.get_mut(&grant.endpoint) else {
            return (Wakes::None, PinWrites::None); // removed, and the request held no slot
        };
        let was_running = endpoint.running;
        if grant.takes_slot {
            endpoint.running -= 1;
        }
        // Without a report, for example because the client left, the tenant's next request may try.
        if let Some(trial) = grant.trial {
            endpoint.end_trial(grant.tenant, trial);
        }
        let still_needed = endpoint.is_needed();
        let freed_from_full = grant.takes_slot
            && endpoint.available
            && endpoint
                .max_running
                .is_some_and(|max| was_running == max.get());
        if !still_needed {
            self.pool.endpoints.remove(&grant.endpoint);
            self.pool.sync_health(has_degraded);
        }
        let ended_pauses = self.pool.end_pauses();
        if !ended_pauses && grant.trial.is_none() {
            return if freed_from_full {
                self.serve_inner(Some(grant.endpoint))
            } else {
                (Wakes::None, PinWrites::None)
            };
        }
        self.serve_inner(None)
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

    fn end_trial(&mut self, tenant: i64, trial: u64) {
        for trials in self.trials(tenant) {
            if trials.get(&tenant) == Some(&trial) {
                trials.remove(&tenant);
            }
        }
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
        if is_degraded && !was_degraded {
            has_degraded.store(true, Ordering::Release);
            self.degraded_shards.fetch_add(1, Ordering::Release);
        } else if !is_degraded && was_degraded {
            self.degraded_shards.fetch_sub(1, Ordering::Release);
            has_degraded.store(false, Ordering::Release);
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

    /// Makes the shard's endpoints whose pause is over due for a trial. `true` if there are any
    /// new ones: then the queue must be served.
    fn end_pauses(&mut self) -> bool {
        if self.down == 0 {
            return false;
        }
        let now = Instant::now();
        let mut ended = false;
        for health in self.endpoints.values_mut().flat_map(|endpoint| {
            std::iter::once(&mut endpoint.health).chain(endpoint.health_of.values_mut())
        }) {
            if let Health::Down { retry_at, .. } = health {
                ended |= retry_at.take_if(|at| *at <= now).is_some();
            }
        }
        ended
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

    /// Counts the request at the chosen endpoint, as its trial if that is unhealthy. Returns the
    /// pin write to flush outside the shard lock if the session's pin moved there.
    fn take(
        &mut self,
        ask: Ask,
        pin: Option<Pin>,
        to: Candidate,
    ) -> (Grant, Option<(PinKey, Pin)>) {
        let moved = ask.pin.filter(|_| {
            // A request does not undo what a later one has found out.
            ask.takes_slot
                && pin.is_none_or(|pin| pin.endpoint != to.endpoint && pin.arrived <= ask.arrived)
        });
        let pin_write = moved.map(|key| {
            let turn = self.pin_turn.fetch_add(1, Ordering::Relaxed) + 1;
            let new_pin = Pin {
                endpoint: to.endpoint,
                arrived: ask.arrived,
                turn,
            };
            (key, new_pin)
        });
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
        (grant, pin_write)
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
    const PROVIDER_B: i64 = 88;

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

    fn model(id: i64, provider_id: i64, name: &str, servers: &[Server]) -> Model {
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
        Model {
            id,
            provider_id,
            public_name: name.into(),
            display_name: name.into(),
            description: "".into(),
            provider: "p".into(),
            per_user_token: false,
            prices: Prices::default(),
            routes: routes.collect(),
            global: None,
        }
    }

    fn catalog(servers: &[Server]) -> Catalog {
        std::iter::once(model(5, PROVIDER, "m", servers)).collect()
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

        fn enter(&self, want: &Want<'_>, qos: Qos) -> Result<Waiting, Answer> {
            let shard = self
                .balancer
                .shard_for(want.model.pool())
                .ok_or(Err(NoSlot::NoEndpoint))?;
            Balancer::enter_shard(&shard, want, qos)
        }

        fn shard(&self, provider: i64) -> Arc<ProviderShard> {
            Arc::clone(&self.balancer.shards.load().by_provider[&provider])
        }

        /// Lets `count` requests of `tenant` wait.
        fn queue(&self, tenant: i64, count: usize) -> Vec<Waiting> {
            let want = self.of(tenant);
            let entered = (0..count).map(|_| self.enter(&want, Qos::Normal).ok());
            entered.map(|waiting| waiting.expect("waits")).collect()
        }

        /// Whether a request of `tenant` finds the queue full; it leaves again.
        fn is_full(&self, tenant: i64) -> bool {
            let entered = self.enter(&self.of(tenant), Qos::Normal);
            matches!(entered, Err(Err(NoSlot::Busy)))
        }

        /// How many lanes and sessions the queue holds.
        fn held(&self) -> [usize; 2] {
            let shard = self.shard(PROVIDER);
            let queue = &shard.inner.lock().queue;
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
        let enter = |want| setup.enter(want, Qos::Normal).ok();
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
            setup.enter(&want, Qos::Normal).ok()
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
            let waiting = setup.enter(&want, Qos::High).ok().expect("waits");
            // The pause ends before the waiting request has set its timer.
            advance(25 * SECOND).await;
            let newcomer = match event {
                "acquire" => setup.now(&setup.want("")),
                "try_pick" => setup.balancer.try_pick(&setup.want(""), true),
                _ => Err(NoSlot::Busy),
            };
            assert_eq!(endpoint(&newcomer), Err(NoSlot::Busy), "{event}");
            setup.fail(1, failures);
            let shard = Arc::clone(&waiting.shard);
            let answer = pick(shard, waiting.answer(want.arrived + WAIT).await);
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
        let shard_flags = |shard: &Arc<ProviderShard>| {
            let degraded = shard.has_degraded.load(Ordering::Acquire);
            let down = shard.inner.lock().pool.down > 0;
            (degraded, down)
        };
        let flags = || {
            let routing = setup.balancer.shards.load();
            let (degraded, down) = routing
                .by_provider
                .get(&PROVIDER)
                .map_or((false, false), shard_flags);
            (
                setup.balancer.degraded_shards.load(Ordering::Acquire) > 0,
                degraded,
                down,
            )
        };
        assert_eq!(flags(), (false, false, false));
        setup.balancer.report(1, true, Instant::now());
        assert_eq!(flags(), (false, false, false));

        // Global 1 failure -> recovery -> 2 more failures must stay healthy.
        setup.fail(1, 1);
        assert_eq!(flags(), (true, true, false));
        setup.balancer.report(1, true, Instant::now());
        assert_eq!(flags(), (false, false, false));
        setup.fail(1, 2);
        assert_eq!(endpoint(&setup.now(&setup.on(0, 1))), Ok(1));

        // 3 global failures -> Down; healthy report on another endpoint keeps flags set.
        setup.fail(1, 1);
        assert_eq!(flags(), (true, true, true));
        setup.balancer.report(2, true, Instant::now());
        assert_eq!(flags(), (true, true, true));
        assert!(!setup.balancer.load(1).healthy);
        setup.balancer.report_answer(1, None, true, Instant::now());
        assert_eq!(flags(), (false, false, false));

        // Per-tenant 1 failure -> recovery -> 2 more failures must stay healthy.
        setup.answer(1, false);
        assert_eq!(flags(), (true, true, false));
        setup.answer(1, true);
        assert_eq!(flags(), (false, false, false));
        setup.answer(1, false);
        setup.answer(1, false);
        assert_eq!(endpoint(&setup.now(&setup.on(1, 1))), Ok(1));

        // Per-tenant Down cleared by retain_tenants.
        setup.answer(1, false);
        assert_eq!(flags(), (true, true, true));
        setup.balancer.retain_tenants(|tenant, _| tenant != 1);
        assert_eq!(flags(), (false, false, false));

        // refresh removing a degraded idle endpoint clears flags.
        setup.fail(2, 1);
        assert_eq!(flags(), (true, true, false));
        setup.balancer.refresh(&catalog(&[unlimited(1)]));
        assert_eq!(flags(), (false, false, false));

        // refresh keeps an unavailable degraded/down endpoint until its last lease drops.
        for failures in [1, 3] {
            setup.balancer.refresh(&setup.catalog);
            let lease = setup.now(&setup.on(0, 2));
            setup.fail(2, failures);
            let expected = (true, true, failures == 3);
            assert_eq!(flags(), expected, "failures={failures}");
            setup.balancer.refresh(&catalog(&[unlimited(1)]));
            assert_eq!(flags(), expected, "still running, failures={failures}");
            drop(lease);
            assert_eq!(
                flags(),
                (false, false, false),
                "released, failures={failures}"
            );
        }

        // Partial recovery across two endpoints leaves remaining degraded state set.
        setup.balancer.refresh(&setup.catalog);
        setup.fail(2, 1);
        setup.fail(1, 3);
        assert_eq!(flags(), (true, true, true));
        setup.balancer.report(1, true, Instant::now());
        assert_eq!(flags(), (true, true, false));
        let lease = setup.now(&setup.on(0, 1));
        setup.fail(1, 3);
        setup.balancer.refresh(&catalog(&[unlimited(2)]));
        assert_eq!(flags(), (true, true, true));
        drop(lease);
        assert_eq!(flags(), (true, true, false));
        setup.balancer.report(2, true, Instant::now());
        assert_eq!(flags(), (false, false, false));

        // Partial recovery within one endpoint's health_of leaves remaining entries set.
        setup.balancer.refresh(&setup.catalog);
        setup.answer(1, false);
        for _ in 0..3 {
            setup.answer(2, false);
        }
        assert_eq!(flags(), (true, true, true));
        setup.answer(1, true);
        assert_eq!(flags(), (true, true, true));
        setup.answer(1, false);
        assert_eq!(flags(), (true, true, true));
        setup.balancer.retain_tenants(|tenant, _| tenant != 2);
        assert_eq!(flags(), (true, true, false));
        setup.answer(1, true);
        assert_eq!(flags(), (false, false, false));
    }

    #[tokio::test(start_paused = true)]
    async fn waiting_skips_drop_lock_when_resolved_and_cleans_up_otherwise() {
        let setup = Setup::new(&[server(1)]);
        let want = setup.want("");
        let deadline = want.arrived + WAIT;

        // Resolved waiter must not lock shard.inner in Waiting::drop.
        let running = setup.now(&want);
        let waiting = setup.enter(&want, Qos::Normal).ok().expect("waits");
        let shard = Arc::clone(&waiting.shard);
        drop(running);
        let handle = tokio::runtime::Handle::current();
        let (tx, rx) = std::sync::mpsc::channel();
        let resolve = || {
            let _entered = handle.enter();
            let answer = waiting.answer(deadline).now_or_never().expect("ready");
            _ = tx.send(answer);
        };
        std::thread::scope(|scope| {
            let guard = shard.inner.lock();
            scope.spawn(resolve);
            let result = rx.recv_timeout(5 * SECOND);
            drop(guard);
            let answer = result.expect("Waiting::drop must not lock once resolved");
            assert_eq!(endpoint(&pick(Arc::clone(&shard), answer)), Ok(1));
        });

        // Unresolved waiter dropped before answer() leaves queue and releases any sent grant.
        let running = setup.now(&want);
        let cancelled = setup.enter(&want, Qos::Normal).ok().expect("waits");
        assert_eq!(setup.waiting(), 1);
        drop(cancelled);
        assert_eq!((setup.waiting(), setup.running(1)), (0, 1));

        let uncollected = setup.enter(&want, Qos::Normal).ok().expect("waits");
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
        let waiting = setup.enter(&want, Qos::Normal).ok().expect("waits");
        let shard = Arc::clone(&waiting.shard);

        // Endpoint 1 wakes first at t=30s while still full; waiter re-checks and gets 2 at t=35s.
        let answer = waiting.answer(want.arrived + 40 * SECOND).await;
        assert_eq!(endpoint(&pick(shard, answer)), Ok(2));
        assert_eq!(want.arrived.elapsed(), 25 * SECOND);
    }

    std::thread_local! {
        static AFTER_EMPTY_DROP_TRY_RECV: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
            const { std::cell::RefCell::new(None) };
    }

    pub(super) fn after_empty_drop_try_recv() {
        let hook = AFTER_EMPTY_DROP_TRY_RECV.with(|slot| slot.borrow_mut().take());
        if let Some(hook) = hook {
            hook();
        }
    }

    struct DropHookGuard;

    impl DropHookGuard {
        fn install(hook: impl FnOnce() + 'static) -> Self {
            AFTER_EMPTY_DROP_TRY_RECV.with(|slot| {
                *slot.borrow_mut() = Some(Box::new(hook));
            });
            Self
        }
    }

    impl Drop for DropHookGuard {
        fn drop(&mut self) {
            AFTER_EMPTY_DROP_TRY_RECV.with(|slot| {
                _ = slot.borrow_mut().take();
            });
        }
    }

    fn take_one(inner: &mut ShardInner, want: &Want<'_>) -> Grant {
        let to = want.candidates().next().expect("candidate");
        inner.pool.take(want.ask(true), None, to).0
    }

    fn want_for(model: &Model) -> Want<'_> {
        Want {
            tenant: 1,
            class: Qos::Normal,
            user: 1,
            model,
            api: Api::Chat,
            session: None,
            forced: None,
            tried: &[],
            arrived: Instant::now(),
        }
    }

    fn two_provider_catalog(a: &[Server], b: &[Server]) -> Catalog {
        [model(1, PROVIDER, "a", a), model(2, PROVIDER_B, "b", b)]
            .into_iter()
            .collect()
    }

    #[tokio::test(start_paused = true)]
    async fn waiting_drop_vs_flush_wakes_cancellation_race() {
        // Order 1a: flush runs AFTER Waiting::drop observes empty try_recv() and BEFORE
        // self.answer drops — fails deterministically if self.answer.close() is removed.
        let setup = Setup::new(&[server(1)]);
        let shard = setup.shard(PROVIDER);
        let held = take_one(&mut shard.inner.lock(), &setup.want(""));
        let first = setup.enter(&setup.of(1), Qos::High).ok().expect("waits");
        let mut second = setup.enter(&setup.of(2), Qos::Low).ok().expect("waits");
        let (wakes, pin_writes) = shard.release_locked(held);
        assert_eq!(setup.waiting(), 1, "first popped, second still queued");
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (flushed_tx, flushed_rx) = std::sync::mpsc::channel();
        let shard_ref = &*shard;
        let run_flush = move || {
            entered_rx
                .recv_timeout(5 * SECOND)
                .expect("Waiting::drop paused after try_recv");
            shard_ref.flush(&pin_writes, wakes);
            _ = flushed_tx.send(());
        };
        let wait_flush = move || {
            _ = entered_tx.send(());
            flushed_rx
                .recv_timeout(5 * SECOND)
                .expect("flush finished before Receiver::drop");
        };
        std::thread::scope(|scope| {
            let flusher = scope.spawn(run_flush);
            let _hook = DropHookGuard::install(wait_flush);
            drop(first);
            flusher.join().expect("flusher thread");
        });
        assert_eq!(setup.running(1), 1);
        let grant_2 = second.answer.try_recv().expect("woken").expect("grant");
        assert_eq!(grant_2.endpoint, 1);
        second.resolved = true;
        drop(second);
        shard.release_and_flush(grant_2);
        assert_eq!((setup.running(1), setup.waiting()), (0, 0));

        // Order 1b: close() before send() with no second waiter returns running to 0.
        let held = take_one(&mut shard.inner.lock(), &setup.want(""));
        let only = setup.enter(&setup.of(1), Qos::Normal).ok().expect("waits");
        let (wakes, pin_writes) = shard.release_locked(held);
        drop(only);
        shard.flush(&pin_writes, wakes);
        assert_eq!((setup.running(1), setup.waiting()), (0, 0));

        // Order 2: send() before close() reclaims via try_recv() and wakes the second waiter.
        let running = setup.now(&setup.want("")).expect("slot");
        let first = setup.enter(&setup.of(1), Qos::High).ok().expect("waits");
        let mut second = setup.enter(&setup.of(2), Qos::Low).ok().expect("waits");
        drop(running);
        assert_eq!((setup.waiting(), setup.running(1)), (1, 1));
        drop(first);
        assert_eq!((setup.waiting(), setup.running(1)), (0, 1));
        let grant_2 = second.answer.try_recv().expect("woken").expect("grant");
        assert_eq!(grant_2.endpoint, 1);
        second.resolved = true;
        drop(second);
        shard.release_and_flush(grant_2);
        assert_eq!((setup.running(1), setup.waiting()), (0, 0));
    }

    #[tokio::test(start_paused = true)]
    async fn older_pin_write_never_overwrites_newer_pin() {
        let setup = Setup::new(&[server(1), server(2)]);
        let shard = setup.shard(PROVIDER);
        let key = setup.want("s").pin_key().expect("key");
        let t0 = Instant::now();
        advance(SECOND).await;
        let t1 = Instant::now();
        advance(SECOND).await;
        let t2 = Instant::now();
        let pin = |endpoint, arrived, turn| Pin {
            endpoint,
            arrived,
            turn,
        };
        let read = || {
            let got = setup.balancer.pins.get(&key).expect("cached");
            (got.endpoint, got.arrived, got.turn)
        };
        let mut writes = PinWrites::None;
        writes.push((key, pin(2, t1, 5)));
        shard.flush_pins(&writes);
        assert_eq!(read(), (2, t1, 5));

        for (case, candidate, expected) in [
            ("earlier arrived", pin(1, t0, 99), (2, t1, 5)),
            ("same arrived, lower turn", pin(1, t1, 4), (2, t1, 5)),
            ("same arrived, higher turn", pin(3, t1, 6), (3, t1, 6)),
            ("later arrived, lower turn", pin(4, t2, 1), (4, t2, 1)),
        ] {
            let mut batch = PinWrites::None;
            batch.push((key, candidate));
            shard.flush_pins(&batch);
            assert_eq!(read(), expected, "{case}");
        }

        // Batch::Many with [newer, older] preserves the newer pin.
        let mut many = PinWrites::None;
        many.push((key, pin(5, t2, 10)));
        many.push((key, pin(1, t0, 99)));
        shard.flush_pins(&many);
        assert_eq!(read(), (5, t2, 10), "Batch::Many keeps newer");

        // Under shard lock, stale pre_pin never downgrades a newer Session::pin in join or place.
        let _on_1 = setup.now(&setup.on(9, 1));
        let _on_2 = setup.now(&setup.on(9, 2));
        let newer = pin(2, t2, 20);
        let stale = pin(1, t0, 1);
        let mut inner = shard.inner.lock();
        let w1 = inner
            .enqueue(&setup.want("s"), Qos::Normal, Some(newer))
            .ok()
            .expect("enqueued");
        let w2 = inner
            .enqueue(&setup.want("s"), Qos::Normal, Some(stale))
            .ok()
            .expect("enqueued");
        assert_eq!(inner.queue.session_pin(Some(key)), Some(newer));
        // Free ep1 (stale) while ep2 (newer) stays full: place with stale pre_pin must still wait.
        inner.pool.endpoints.get_mut(&1).expect("ep 1").running = 0;
        let (placed, _, _) = inner.place(&setup.want("s"), true, Some(stale));
        assert!(
            placed.is_none(),
            "place must keep newer Session::pin over stale pre_pin"
        );
        inner.pool.endpoints.get_mut(&1).expect("ep 1").running = 1;
        drop(inner);
        shard.inner.lock().queue.leave(w1.ticket);
        shard.inner.lock().queue.leave(w2.ticket);
    }

    fn serve_with(shard: &ProviderShard, reset: &[i64], only_freed: Option<i64>) {
        let (wakes, pin_writes) = {
            let mut inner = shard.inner.lock();
            for ep in reset {
                inner.pool.endpoints.get_mut(ep).expect("ep").running = 0;
            }
            inner.serve_inner(only_freed)
        };
        shard.flush(&pin_writes, wakes);
    }

    #[tokio::test(start_paused = true)]
    async fn serve_only_freed_stops_after_one_slot_and_skips_non_slot_releases() {
        // Stops after filling the 1 freed slot, leaving other runnable waiters queued.
        let setup = Setup::new(&[server(1), server(2)]);
        let shard = setup.shard(PROVIDER);
        let _on_1 = take_one(&mut shard.inner.lock(), &setup.on(9, 1));
        let _on_2 = take_one(&mut shard.inner.lock(), &setup.on(9, 2));
        let mut w1 = setup.enter(&setup.on(1, 1), Qos::High).ok().expect("waits");
        let mut w2 = setup
            .enter(&setup.on(2, 1), Qos::Normal)
            .ok()
            .expect("waits");
        let mut w3 = setup.enter(&setup.on(3, 2), Qos::Low).ok().expect("waits");
        serve_with(&shard, &[1, 2], Some(1));
        let g1 = w1.answer.try_recv().expect("w1 woken").expect("grant");
        assert_eq!(g1.endpoint, 1);
        w1.resolved = true;
        assert!(w2.answer.try_recv().is_err(), "w2 stays queued");
        assert!(
            w3.answer.try_recv().is_err(),
            "only_freed stopped before w3"
        );
        serve_with(&shard, &[], None);
        let g3 = w3.answer.try_recv().expect("w3 woken").expect("grant");
        assert_eq!(g3.endpoint, 2);
        w3.resolved = true;
        drop(w2);
        shard.release_and_flush(g1);
        shard.release_and_flush(g3);

        // `release` skips serve when `!takes_slot`, unlimited, already-unfull, still-full, or
        // `!available`. Each case leaves `ep2` free so deleting the guard would wake `waiter`.
        let ep1_two = Server {
            max: 2,
            ..server(1)
        };
        let setup = Setup::new(&[ep1_two, server(2), unlimited(3)]);
        let shard = setup.shard(PROVIDER);
        let _on_1a = setup.now(&setup.on(9, 1));
        let _on_1b = setup.now(&setup.on(9, 1));
        let _on_2 = setup.now(&setup.on(9, 2));
        let count_only = setup
            .balancer
            .try_pick(&setup.on(1, 1), false)
            .expect("no slot");
        let mut waiter = setup
            .enter(&setup.on(1, 2), Qos::Normal)
            .ok()
            .expect("waits");
        let mut inner = shard.inner.lock();
        inner.pool.endpoints.get_mut(&2).expect("ep 2").running = 0;

        // !takes_slot while ep1 is at max (was_running == 2 == max): deleting takes_slot wakes w.
        let (wakes, _) = inner.release(count_only.lease.grant, &shard.has_degraded);
        assert!(wakes.is_empty(), "!takes_slot skips serve");

        // Unlimited endpoint skips serve.
        let unlim = Grant {
            endpoint: 3,
            takes_slot: true,
            ..count_only.lease.grant
        };
        inner.pool.endpoints.get_mut(&3).expect("ep 3").running = 1;
        let (wakes, _) = inner.release(unlim, &shard.has_degraded);
        assert!(wakes.is_empty(), "unlimited skips serve");

        let on_ep1 = Grant {
            endpoint: 1,
            takes_slot: true,
            ..count_only.lease.grant
        };
        // Already-unfull endpoint (running 1 -> 0 with max = 2) skips serve.
        inner.pool.endpoints.get_mut(&1).expect("ep 1").running = 1;
        let (wakes, _) = inner.release(on_ep1, &shard.has_degraded);
        assert!(wakes.is_empty(), "already-unfull endpoint skips serve");

        // Lowered limit still full (running 3 -> 2 with max = 2) skips serve.
        inner.pool.endpoints.get_mut(&1).expect("ep 1").running = 3;
        let (wakes, _) = inner.release(on_ep1, &shard.has_degraded);
        assert!(wakes.is_empty(), "still-full endpoint skips serve");

        // Unavailable endpoint releasing from max (2 -> 1, still needed) skips serve.
        let ep1 = inner.pool.endpoints.get_mut(&1).expect("ep 1");
        ep1.available = false;
        ep1.running = 2;
        let (wakes, _) = inner.release(on_ep1, &shard.has_degraded);
        assert!(wakes.is_empty(), "unavailable endpoint skips serve");

        // Restore running counts for drop of `_on_1a`, `_on_1b`, `_on_2`.
        let ep1 = inner.pool.endpoints.get_mut(&1).expect("ep 1");
        ep1.available = true;
        ep1.running = 2;
        inner.pool.endpoints.get_mut(&2).expect("ep 2").running = 1;
        drop(inner);
        assert!(waiter.answer.try_recv().is_err());
    }

    fn assert_woken_on(waiter: &mut Waiting, expected: i64, label: &str) {
        let ep = waiter.answer.try_recv().expect(label).map(|g| g.endpoint);
        assert_eq!(ep, Ok(expected), "{label}");
        waiter.resolved = true;
    }

    #[tokio::test(start_paused = true)]
    async fn serve_only_freed_falls_back_on_pin_move_restart_and_continue() {
        // Case 1 (restart == true): `pinned_1` and `pinned_2` (High, tried=[1]) pass before
        // `mover` (Low, forced=1) fills `ep1` and moves `"s"` from full `ep3` to `ep1`. Restart
        // must clear `only_freed` so both `pinned_1` and `pinned_2` wake onto free `ep2` (max=2).
        let ep2_two = Server {
            max: 2,
            ..server(2)
        };
        let setup = Setup::new(&[server(1), ep2_two, server(3)]);
        let on_1 = setup.now(&setup.on(9, 1)).expect("ep 1");
        let _s_on_3 = setup.now(&Want {
            forced: Some(3),
            ..setup.want("s")
        });
        advance(SECOND).await;
        let want_tried_1 = || Want {
            tried: &[1],
            ..setup.want("s")
        };
        let mut pinned_1 = setup.enter(&want_tried_1(), Qos::High).ok().expect("waits");
        let mut pinned_2 = setup.enter(&want_tried_1(), Qos::High).ok().expect("waits");
        advance(SECOND).await;
        let mut mover = setup
            .enter(
                &Want {
                    forced: Some(1),
                    ..setup.want("s")
                },
                Qos::Low,
            )
            .ok()
            .expect("waits");
        drop(on_1);
        assert_woken_on(&mut mover, 1, "mover");
        assert_woken_on(&mut pinned_1, 2, "pinned_1");
        assert_woken_on(&mut pinned_2, 2, "pinned_2");

        // Case 2 (restart == false && moved == true): `mover` (High, forced=1) runs BEFORE
        // `pinned` (Low, tried=[1]), fills `ep1`, and moves `"s"` from full `ep3` to `ep1`.
        // Clearing `only_freed` on `moved` lets the same pass continue and wake `pinned` on `ep2`.
        let setup = Setup::new(&[server(1), server(2), server(3)]);
        let on_1 = setup.now(&setup.on(9, 1)).expect("ep 1");
        let _s_on_3 = setup.now(&Want {
            forced: Some(3),
            ..setup.want("s")
        });
        advance(SECOND).await;
        let mut mover = setup
            .enter(
                &Want {
                    forced: Some(1),
                    ..setup.want("s")
                },
                Qos::High,
            )
            .ok()
            .expect("waits");
        let mut pinned = setup
            .enter(
                &Want {
                    tried: &[1],
                    ..setup.want("s")
                },
                Qos::Low,
            )
            .ok()
            .expect("waits");
        drop(on_1);
        assert_woken_on(&mut mover, 1, "mover");
        assert_woken_on(&mut pinned, 2, "pinned");
    }

    #[tokio::test(start_paused = true)]
    async fn serve_only_freed_falls_back_on_recovery_and_trial() {
        // Falls back to full serve when a pause ends during `release`.
        let setup = Setup::new(&[server(1), server(2)]);
        let on_1 = setup.now(&setup.on(9, 1)).expect("ep 1");
        setup.fail(2, 3);
        let mut w_ep1 = setup.enter(&setup.on(1, 1), Qos::High).ok().expect("waits");
        let mut w_ep2 = setup.enter(&setup.of(2), Qos::Low).ok().expect("waits");
        advance(UNHEALTHY).await;
        drop(on_1);
        assert_eq!(
            w_ep1.answer.try_recv().expect("w_ep1").map(|g| g.endpoint),
            Ok(1)
        );
        assert_eq!(
            w_ep2.answer.try_recv().expect("w_ep2").map(|g| g.endpoint),
            Ok(2)
        );
        w_ep1.resolved = true;
        w_ep2.resolved = true;

        // Trial drop triggers full serve (not limited to `only_freed`).
        let setup = Setup::new(&[server(1), server(2)]);
        let shard = setup.shard(PROVIDER);
        let _on_2 = setup.now(&setup.on(9, 2));
        setup.fail(1, 3);
        advance(UNHEALTHY).await;
        let mut inner = shard.inner.lock();
        assert!(inner.pool.end_pauses());
        let trial_grant = take_one(&mut inner, &setup.on(1, 1));
        drop(inner);
        assert!(trial_grant.trial.is_some());
        let mut w_ep2 = setup.enter(&setup.on(2, 2), Qos::Low).ok().expect("waits");
        shard
            .inner
            .lock()
            .pool
            .endpoints
            .get_mut(&2)
            .expect("ep 2")
            .running = 0;
        shard.release_and_flush(trial_grant);
        assert_eq!(
            w_ep2.answer.try_recv().expect("w_ep2").map(|g| g.endpoint),
            Ok(2)
        );
        w_ep2.resolved = true;
    }

    #[tokio::test(start_paused = true)]
    async fn serve_recovered_pin_visible_in_same_lock_for_place_and_enqueue() {
        // Part A: `place` sees a pin moved by `serve_recovered()` in the same lock acquisition.
        let setup = Setup::new(&[server(1), server(2), server(3), server(4)]);
        let _s_on_1 = setup.now(&Want {
            forced: Some(1),
            ..setup.want("s")
        });
        let _on_3 = setup.now(&setup.on(9, 3));
        setup.fail(2, 3);
        advance(SECOND).await;
        let mut w1 = setup
            .enter(
                &Want {
                    tried: &[1, 4],
                    ..setup.want("s")
                },
                Qos::Normal,
            )
            .ok()
            .expect("waits on full ep 3 while ep 2 is paused");
        advance(UNHEALTHY).await;
        let r2 = setup.balancer.try_pick(&setup.want("s"), true);
        assert_eq!(
            shown(&r2),
            Ok((4, false)),
            "r2 must not stay pinned to full ep 1 after w1 moved session to ep 2"
        );
        let g1 = w1.answer.try_recv().expect("w1").expect("grant");
        assert_eq!(g1.endpoint, 2);
        w1.resolved = true;
        drop(r2);
        setup.shard(PROVIDER).release_and_flush(g1);

        // Part B: `enter_shard` passes `serve_recovered()`'s new pin into `enqueue` too.
        let setup = Setup::new(&[server(1), server(2), server(3)]);
        let _s_on_1 = setup.now(&Want {
            forced: Some(1),
            ..setup.want("s")
        });
        let _on_3 = setup.now(&setup.on(9, 3));
        setup.fail(2, 3);
        advance(SECOND).await;
        let mut w1 = setup
            .enter(
                &Want {
                    tried: &[1],
                    ..setup.want("s")
                },
                Qos::Normal,
            )
            .ok()
            .expect("waits on full ep 3 while ep 2 is paused");
        advance(UNHEALTHY).await;
        let r2_wait = setup
            .enter(
                &Want {
                    forced: Some(1),
                    ..setup.want("s")
                },
                Qos::Normal,
            )
            .ok()
            .expect("waits on full ep 1");
        let key = setup.want("s").pin_key();
        let queued_pin = setup.shard(PROVIDER).inner.lock().queue.session_pin(key);
        assert_eq!(queued_pin.map(|p| p.endpoint), Some(2));
        let g1 = w1.answer.try_recv().expect("w1").expect("grant");
        w1.resolved = true;
        drop(r2_wait);
        setup.shard(PROVIDER).release_and_flush(g1);
    }

    #[tokio::test(start_paused = true)]
    async fn queue_join_pin_upgrade_serves_existing_waiter() {
        let setup = Setup::new(&[server(1), unlimited(2)]);
        let shard = setup.shard(PROVIDER);
        let _s_on_1 = setup.now(&Want {
            forced: Some(1),
            ..setup.want("s")
        });
        let key = setup.want("s").pin_key().expect("key");
        let old_pin = setup.balancer.pins.get(&key).expect("ep 1 pin");
        advance(SECOND).await;

        // R1 joins with stale ep1 pin while ep1 is full and ep2 is free.
        let mut r1 = {
            let mut inner = shard.inner.lock();
            inner
                .enqueue(&setup.want("s"), Qos::Normal, Some(old_pin))
                .ok()
                .expect("r1 waits")
        };
        assert!(r1.wakes.is_empty());

        // R2 moves the session to ep2 in moka while R1 is parked.
        advance(SECOND).await;
        let newer_pin = Pin {
            endpoint: 2,
            arrived: Instant::now(),
            turn: 99,
        };
        let mut writes = PinWrites::None;
        writes.push((key, newer_pin));
        shard.flush_pins(&writes);

        // R3 (forced ep1, full) enters and upgrades session.pin to ep2 -> must wake R1 onto ep2.
        let r3 = setup
            .enter(
                &Want {
                    forced: Some(1),
                    ..setup.want("s")
                },
                Qos::Normal,
            )
            .ok()
            .expect("r3 waits on ep 1");
        let g1 = r1.answer.try_recv().expect("r1 woken").expect("grant");
        assert_eq!(g1.endpoint, 2);
        drop(r3);
        shard.release_and_flush(g1);
    }

    #[tokio::test(start_paused = true)]
    async fn concurrent_pin_moves_stay_linearizable_across_lock_boundaries() {
        let two = |id| Server {
            max: 2,
            ..server(id)
        };
        let setup = Setup::new(&[two(1), two(2), two(3)]);
        let shard = setup.shard(PROVIDER);
        let _s_on_1 = setup.now(&Want {
            forced: Some(1),
            ..setup.want("s")
        });
        let key = setup.want("s").pin_key().expect("key");
        let stale_pin = setup.balancer.pins.get(&key);
        let epoch_before = shard.flush_epoch.load(Ordering::Acquire);
        advance(SECOND).await;

        // R1 moves session `"s"` to ep2 under the shard lock, but has NOT flushed to moka yet.
        let r1_want = Want {
            tried: &[1, 3],
            ..setup.want("s")
        };
        let (placed_1, wakes_1, pin_writes_1) = {
            let (mut inner, pre) = shard.lock_with_pin(r1_want.pin_key());
            inner.place(&r1_want, true, pre)
        };
        let g1 = placed_1.expect("placed").expect("grant");
        assert_eq!(g1.endpoint, 2);

        // Before R1 calls flush_pins, R2 arrives and must see R1's move to ep2 (was_pinned = true).
        advance(SECOND).await;
        let r2 = setup.balancer.try_pick(&setup.want("s"), true);
        assert_eq!(shown(&r2), Ok((2, true)), "in-flight pending pin visible");
        drop(r2);

        // R1b queues a second un-flushed move to ep3 while R1 is still un-flushed (count == 2).
        advance(SECOND).await;
        let r1b_want = Want {
            tried: &[1, 2],
            ..setup.want("s")
        };
        let (placed_1b, wakes_1b, pin_writes_1b) = {
            let (mut inner, pre) = shard.lock_with_pin(r1b_want.pin_key());
            inner.place(&r1b_want, true, pre)
        };
        let g1b = placed_1b.expect("placed").expect("grant");
        assert_eq!(g1b.endpoint, 3);

        // Flushing R1 alone must decrement pending_pins refcount without erasing R1b's ep3 pin.
        shard.flush(&pin_writes_1, wakes_1);
        shard.release_and_flush(g1);
        advance(SECOND).await;
        let r3 = setup.balancer.try_pick(&setup.want("s"), true);
        assert_eq!(
            shown(&r3),
            Ok((3, true)),
            "flushing older write must not clear newer in-flight pending pin"
        );
        drop(r3);

        // After R1b flushes, a reader holding pre-flush `(epoch_before, stale_pin)` still resolves
        // to ep3 via `recent_flushes` without retrying.
        shard.flush(&pin_writes_1b, wakes_1b);
        shard.release_and_flush(g1b);
        assert_eq!(
            shard.inner.lock().resolve_pin(key, epoch_before, stale_pin),
            ResolvedPin::Pin(Some(Pin {
                endpoint: 3,
                arrived: r1b_want.arrived,
                turn: shard.pins.get(&key).expect("flushed").turn,
            })),
            "recent_flushes covers concurrent flush after pre_pin read"
        );

        // Once > MAX_RECENT_FLUSHES entries evict `epoch_before`, `resolve_pin` requests retry.
        let other = setup.want("other").pin_key().expect("key");
        let t_late = Instant::now() + SECOND;
        let mut batch = PinWrites::None;
        for i in 1..=(MAX_RECENT_FLUSHES as u64 + 4) {
            batch.push((
                other,
                Pin {
                    endpoint: 1,
                    arrived: t_late,
                    turn: i,
                },
            ));
        }
        shard.flush_pins(&batch);
        assert_eq!(
            shard.inner.lock().resolve_pin(key, epoch_before, stale_pin),
            ResolvedPin::Retry,
            "evicted epoch triggers moka re-read"
        );
        let (inner, pin) = shard.lock_with_pin(Some(key));
        assert_eq!(pin.map(|p| p.endpoint), Some(3));
        drop(inner);
    }

    #[tokio::test(start_paused = true)]
    async fn pin_turn_stays_monotonic_across_shard_recreation() {
        fn want_in(cat: &Catalog) -> Want<'_> {
            Want {
                session: Some(SessionKey::named(b"s")),
                ..want_for(cat.by_name("m").expect("model"))
            }
        }
        let cat_1 = catalog(&[unlimited(1), unlimited(2)]);
        let cat_empty = Catalog::default();
        let cat_2 = catalog(&[unlimited(3)]);
        let balancer = Arc::new(Balancer::new(Duration::from_secs(3600)));
        balancer.refresh(&cat_1);
        // Move pin twice on shard 1 at frozen Instant t0 so pin.turn == 2 on ep 1.
        for ep in [2, 1] {
            let want = Want {
                forced: Some(ep),
                ..want_in(&cat_1)
            };
            drop(balancer.try_pick(&want, true).expect("moved"));
        }
        let key = want_in(&cat_1).pin_key().expect("key");
        assert_eq!(
            balancer.pins.get(&key).map(|p| (p.endpoint, p.turn)),
            Some((1, 2))
        );

        // Remove idle provider (dropping shard 1), re-add with ep 3 (fresh shard 2) at same t0.
        balancer.refresh(&cat_empty);
        balancer.refresh(&cat_2);
        let picked = balancer.try_pick(&want_in(&cat_2), true).expect("ep 3");
        assert_eq!(picked.lease.grant.endpoint, 3);
        assert_eq!(
            balancer.pins.get(&key).map(|p| p.endpoint),
            Some(3),
            "new shard must not drop pin at the same Instant"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn provider_shards_are_independent() {
        let cat = two_provider_catalog(&[server(1)], &[server(2)]);
        let balancer = Arc::new(Balancer::new(Duration::from_secs(3600)));
        balancer.refresh(&cat);
        let shard_a = Arc::clone(&balancer.shards.load().by_provider[&PROVIDER]);
        let want_b = want_for(cat.by_name("b").expect("model b"));
        let (tx, rx) = std::sync::mpsc::channel();
        let run_b = || {
            let picked = balancer.try_pick(&want_b, true).expect("b unblocked");
            assert_eq!(picked.lease.grant.endpoint, 2);
            drop(picked);
            balancer.report_answer(2, None, false, Instant::now());
            balancer.report_answer(2, None, true, Instant::now());
            _ = tx.send(balancer.load(2));
        };
        std::thread::scope(|scope| {
            let _guard_a = shard_a.inner.lock();
            scope.spawn(run_b);
            let load = rx
                .recv_timeout(5 * SECOND)
                .expect("provider B must not block on provider A");
            assert_eq!(
                load,
                Load {
                    running: 0,
                    healthy: true
                }
            );
        });
    }

    #[tokio::test(start_paused = true)]
    async fn refresh_preserves_shard_across_edits_remove_while_running_and_readd() {
        let both = |max_a| {
            two_provider_catalog(
                &[Server {
                    max: max_a,
                    ..server(1)
                }],
                &[server(2)],
            )
        };
        let only_b =
            || -> Catalog { std::iter::once(model(2, PROVIDER_B, "b", &[server(2)])).collect() };
        let cat = both(1);
        let balancer = Arc::new(Balancer::new(Duration::from_secs(3600)));
        balancer.refresh(&cat);
        let shard_a0 = Arc::clone(&balancer.shards.load().by_provider[&PROVIDER]);
        let shard_b0 = Arc::clone(&balancer.shards.load().by_provider[&PROVIDER_B]);
        let want_a = want_for(cat.by_name("a").expect("model a"));
        let lease = balancer.try_pick(&want_a, true).expect("slot");
        assert_eq!(balancer.load(1).running, 1);

        // Edit preserves both shards and running count.
        balancer.refresh(&both(2));
        let r = balancer.shards.load();
        assert!(Arc::ptr_eq(&r.by_provider[&PROVIDER], &shard_a0));
        assert!(Arc::ptr_eq(&r.by_provider[&PROVIDER_B], &shard_b0));
        assert_eq!(balancer.load(1).running, 1);

        // Remove provider A while running keeps its shard and endpoint in routing.
        balancer.refresh(&only_b());
        let r = balancer.shards.load();
        assert!(Arc::ptr_eq(&r.by_provider[&PROVIDER], &shard_a0));
        assert!(Arc::ptr_eq(&r.by_endpoint[&1], &shard_a0));
        assert_eq!(balancer.load(1).running, 1);
        assert_eq!(
            endpoint(&balancer.try_pick(&want_a, true)),
            Err(NoSlot::NoEndpoint)
        );

        // Re-add while running reuses the same shard with live running count.
        balancer.refresh(&both(1));
        assert!(Arc::ptr_eq(
            &balancer.shards.load().by_provider[&PROVIDER],
            &shard_a0
        ));
        assert_eq!(balancer.load(1).running, 1);

        // Remove again, drop lease, refresh drops idle removed shard from routing.
        balancer.refresh(&only_b());
        drop(lease);
        assert_eq!(balancer.load(1).running, 0);
        balancer.refresh(&only_b());
        let r = balancer.shards.load();
        assert!(!r.by_provider.contains_key(&PROVIDER));
        assert!(!r.by_endpoint.contains_key(&1));

        // Re-add creates a fresh shard and serves normally.
        balancer.refresh(&both(1));
        assert!(!Arc::ptr_eq(
            &balancer.shards.load().by_provider[&PROVIDER],
            &shard_a0
        ));
        assert_eq!(endpoint(&balancer.try_pick(&want_a, true)), Ok(1));
    }

    #[tokio::test(start_paused = true)]
    async fn degraded_shards_tracks_multiple_providers_independently() {
        let cat = two_provider_catalog(&[unlimited(1)], &[unlimited(2)]);
        let balancer = Balancer::new(Duration::from_secs(3600));
        balancer.refresh(&cat);
        let shard_a = Arc::clone(&balancer.shards.load().by_provider[&PROVIDER]);
        let shard_b = Arc::clone(&balancer.shards.load().by_provider[&PROVIDER_B]);
        let state = || {
            (
                balancer.degraded_shards.load(Ordering::Acquire),
                shard_a.has_degraded.load(Ordering::Acquire),
                shard_b.has_degraded.load(Ordering::Acquire),
            )
        };
        assert_eq!(state(), (0, false, false));

        // Degrading A leaves B on its lock-free fast path.
        balancer.report(1, false, Instant::now());
        assert_eq!(state(), (1, true, false));
        let (tx, rx) = std::sync::mpsc::channel();
        let report_b = || {
            balancer.report_answer(2, None, true, Instant::now());
            _ = tx.send(());
        };
        std::thread::scope(|scope| {
            let _guard_b = shard_b.inner.lock();
            scope.spawn(report_b);
            rx.recv_timeout(5 * SECOND)
                .expect("healthy shard B must not lock on up=true");
        });

        for _ in 0..3 {
            balancer.report(2, false, Instant::now());
        }
        assert_eq!(state(), (2, true, true));

        balancer.report(1, true, Instant::now());
        assert_eq!(state(), (1, false, true));

        balancer.report(2, true, Instant::now());
        assert_eq!(state(), (0, false, false));
    }

    #[tokio::test(start_paused = true)]
    async fn is_healthy_on_unknown_provider_reflects_enabled_routes() {
        let balancer = Arc::new(Balancer::new(Duration::from_secs(3600)));
        let enabled_model = model(1, PROVIDER, "on", &[unlimited(1)]);
        let disabled_model = model(
            2,
            PROVIDER,
            "off",
            &[Server {
                enabled: false,
                ..unlimited(2)
            }],
        );
        assert!(balancer.is_healthy(&enabled_model, 1));
        assert!(!balancer.is_healthy(&disabled_model, 1));
        let want = want_for(&enabled_model);
        assert_eq!(
            endpoint(&balancer.try_pick(&want, true)),
            Err(NoSlot::NoEndpoint)
        );
        assert_eq!(
            endpoint(
                &balancer
                    .acquire(&want, Qos::Normal, Instant::now() + WAIT)
                    .await
            ),
            Err(NoSlot::NoEndpoint)
        );
    }
}
