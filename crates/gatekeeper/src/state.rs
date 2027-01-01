//! What every connection and request shares: with all of the server, and with those of its realm.

use std::{
    ops::Deref,
    sync::{
        Arc, OnceLock, Weak,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::Context as _;
use arc_swap::ArcSwap;
use foldhash::HashMap;
use gk_policy::{Counters, Engine, PolicySet};
use jiff::{Timestamp, tz::TimeZone};
use rusqlite::Transaction;
use russh::keys::ssh_key::Fingerprint;
use tokio::sync::{AcquireError, OwnedSemaphorePermit, Semaphore, watch};
use tracing::Span;

use crate::{
    audit::{Audit, Event},
    catalog::{Catalog, Endpoint, Model},
    config::{Config, PublicAddress},
    conns::{self, Conns},
    db::Db,
    discovery::user_lists::UserLists,
    end_date,
    error::ApiError,
    ledger::Ledger,
    proxy::{ProxyState, balance::Balancer, meter::ReadOns},
    public_ip::{self, NotPublic, PublicOnly},
    realm::{Realm, Refusal, Standing},
    seal::Cipher,
    store::{invites::Origin, mirror, settings},
    tenants::Tenants,
};

pub use crate::snapshot::{Globals, Snapshot};

/// Usage reports and database reads of the access review at once. One can take half a second, and
/// any key may ask for as many as it likes.
const MAX_REPORTS: usize = 4;
/// The same for all realms together.
const MAX_ALL_REPORTS: usize = 8;
/// Lists of a user's monthly limits worked out at once. Kept separate from [`MAX_REPORTS`] so
/// limit checks and `/me/budgets/events` streams cannot stall usage reports or access reviews.
const MAX_LIMIT_CHECKS: usize = 4;
/// The same for all realms together.
const MAX_ALL_LIMIT_CHECKS: usize = 8;
/// Lists of models asked for at once (with a user's token, or by Test and Discover): one user or
/// admin may start many at the same moment, and each answer holds up to 8 MiB and more once it is
/// parsed.
const MAX_LISTS: usize = 16;
/// The same for all realms together.
const MAX_ALL_LISTS: usize = 32;
/// Joins and looks at invites at once. Each waits for its turn at the realm's database, also after
/// its client has hung up.
const MAX_JOINS: usize = 32;

#[expect(
    clippy::disallowed_types,
    reason = "held while the database is read or a tenant changed"
)]
pub(crate) type AsyncLock<T = ()> = tokio::sync::Mutex<T>;

#[expect(clippy::disallowed_types, reason = "held while a change is written")]
pub type Rights = tokio::sync::RwLock<()>;

const SHARDS: usize = 8;
/// The idle connections that a client keeps per host.
const MAX_IDLE_PER_HOST: usize = 32;
/// HTTP/2 receive window per stream. It limits a large answer from far away: 2 MiB per round trip.
const H2_STREAM_WINDOW: u32 = 2 << 20;
/// How many unread answers a connection has room for before they stall its other requests.
const H2_UNREAD: u32 = 8;

struct Shard {
    client: reqwest::Client,
    running: Running,
}

/// Every request holds a clone; the shard counts them.
#[derive(Clone)]
pub struct Running(Arc<()>);

impl Running {
    fn count(&self) -> usize {
        Arc::strong_count(&self.0) - 1
    }
}

/// A client for one request, which counts there until this or the body of its answer is dropped.
pub struct Client<'a> {
    client: &'a reqwest::Client,
    running: Running,
}

impl Client<'_> {
    /// Moves the request's count onto `answer`, so it stays until the body is dropped.
    pub fn answered(self, mut answer: reqwest::Response) -> reqwest::Response {
        answer.extensions_mut().insert(self.running);
        answer
    }
}

impl Deref for Client<'_> {
    type Target = reqwest::Client;

    fn deref(&self) -> &Self::Target {
        self.client
    }
}

struct ClientPool {
    shards: Box<[Shard]>,
}

/// The clients for all requests to endpoints. [`AppState::client`] picks one.
pub struct Upstreams {
    any: ClientPool,
    /// Connects to public addresses only. It has connections of its own, so none that `any` has
    /// opened is used again.
    public: ClientPool,
}

/// What all realms share.
pub struct Shared {
    pub config: Config,
    /// Of the SSH host key; every invite carries it.
    pub host_fingerprint: Fingerprint,
    /// The server's, by which reports are cut into hours and days and the ledger into days.
    pub zone: TimeZone,
    /// Every invite carries it: the setting of the service, else the config's.
    pub public_address: ArcSwap<PublicAddress>,
    pub upstream: Upstreams,
    /// Beside [`AppState::reports`].
    pub reports: Arc<Semaphore>,
    /// Beside [`AppState::limit_checks`].
    pub limit_checks: Arc<Semaphore>,
    /// Beside [`AppState::lists_at_once`].
    pub lists_at_once: Arc<Semaphore>,
    /// Which tenants there are.
    pub service_db: Arc<Db>,
    pub conn_ids: Arc<AtomicU64>,
    /// Held for reading from the check of a service admin's key until the change in a tenant is
    /// committed, for writing by every change in the service: once that is answered, no change
    /// that it has forbidden can still be made. A change in a tenant takes it when its turn at the
    /// tenant's writer has come, so whoever holds it for writing must not wait for such a writer.
    pub rights: Arc<Rights>,
    /// What the service offers its tenants, put into force by the [`AppState::reload`] of the
    /// service.
    pub globals: ArcSwap<Globals>,
    /// Of the service's endpoints, which the tenants share.
    pub balancer: Arc<Balancer>,
    /// Of all request bodies held across all realms.
    pub upload_memory: Arc<Semaphore>,
    /// What the tenants use of the service's models.
    pub ledger: Ledger,
    /// Answers whose client left that are read on for their usage.
    pub read_ons: ReadOns,
}

impl Shared {
    pub fn new(
        config: Config,
        service_db: Arc<Db>,
        host_fingerprint: Fingerprint,
    ) -> anyhow::Result<Self> {
        let balancer = Balancer::new(session_idle(&config));
        let upload_memory = crate::proxy::uploads::memory(config.upload_memory_bytes());
        let zone = TimeZone::get(&config.timezone).context("the timezone of the config")?;
        Ok(Self {
            ledger: Ledger::new(Arc::clone(&service_db), zone.clone()),
            zone,
            public_address: ArcSwap::from_pointee(config.public_address.clone()),
            config,
            host_fingerprint,
            upstream: Upstreams::new()?,
            reports: Arc::new(Semaphore::new(MAX_ALL_REPORTS)),
            limit_checks: Arc::new(Semaphore::new(MAX_ALL_LIMIT_CHECKS)),
            lists_at_once: Arc::new(Semaphore::new(MAX_ALL_LISTS)),
            service_db,
            conn_ids: conns::ids(Timestamp::now()),
            rights: Arc::default(),
            globals: ArcSwap::default(),
            balancer: Arc::new(balancer),
            read_ons: ReadOns::default(),
            upload_memory,
        })
    }
}

/// One realm. What works on it does not need to know which.
pub struct AppState {
    pub shared: Arc<Shared>,
    pub realm: Realm,
    pub standing: ArcSwap<Standing>,
    pub db: Arc<Db>,
    pub audit: Audit,
    pub conns: Arc<Conns>,
    /// A usage report or access-review database read holds a permit until it has left the blocking
    /// pool, which logins and [`Self::reload`] need too.
    pub reports: Arc<Semaphore>,
    /// A list of a user's monthly limits holds a permit until it is worked out. Separate from
    /// [`Self::reports`] so limit-event fanout cannot stall database reports or access reviews.
    pub limit_checks: Arc<Semaphore>,
    /// A list asked for with a user's token, Test, or Discover holds a permit until its answer is
    /// stored or discarded. The five-minute discovery round takes none.
    pub lists_at_once: Arc<Semaphore>,
    /// Those lists, for the lists of models that `GateKeeper` shows.
    pub user_lists: UserLists,
    /// A join or a look at an invite holds a permit until its answer is worked out. There is no
    /// second one of all realms: a realm whose database is stuck must not hold up the others.
    pub joins: Arc<Semaphore>,
    pub cipher: Cipher,
    /// What the policies have counted; goes on over a [`Self::reload`].
    pub counters: Counters,
    /// Of the realm's own endpoints.
    pub balancer: Arc<Balancer>,
    pub proxy: ProxyState,
    /// Load it once per request: two loads may see different states.
    pub live: ArcSwap<Snapshot>,
    /// A charge that brought a monthly limit to its warning level or used it up sends it, and so does
    /// every [`Self::reload`]: always after that is in force. Each open stream of
    /// `/me/budgets/events` waits for it, then works out its user's limits.
    pub limits_changed: watch::Sender<()>,
    /// Keeps an older read of the database from replacing a newer one, and merges waiting callers
    /// into one follow-up read.
    reload: Reloads,
    /// Set only for the service, once they are served.
    pub tenants: OnceLock<Weak<Tenants>>,
}

impl AppState {
    /// Grants nothing until the first [`Self::reload`]. `db` and `cipher` are those of `realm`.
    pub fn new(
        shared: Arc<Shared>,
        (realm, standing): (Realm, Standing),
        db: Arc<Db>,
        cipher: Cipher,
    ) -> Self {
        let balancer = match realm {
            Realm::Service => Arc::clone(&shared.balancer),
            Realm::Tenant(_) => Arc::new(Balancer::new(session_idle(&shared.config))),
        };
        Self {
            realm,
            standing: ArcSwap::from_pointee(standing),
            audit: Audit::new(Arc::clone(&db)),
            db,
            conns: Arc::new(Conns::new(Arc::clone(&shared.conn_ids))),
            reports: Arc::new(Semaphore::new(MAX_REPORTS)),
            limit_checks: Arc::new(Semaphore::new(MAX_LIMIT_CHECKS)),
            lists_at_once: Arc::new(Semaphore::new(MAX_LISTS)),
            user_lists: UserLists::default(),
            joins: Arc::new(Semaphore::new(MAX_JOINS)),
            cipher,
            counters: Counters::default(),
            balancer,
            proxy: ProxyState::new(&shared),
            live: ArcSwap::from_pointee(Snapshot {
                policy: Engine::compile(&PolicySet::default()),
                catalog: Catalog::default(),
                tokens: HashMap::default(),
                warn_percent: settings::DEFAULT_WARN_PERCENT,
                block_names: HashMap::default(),
                mirrored: Vec::new(),
            }),
            limits_changed: watch::Sender::default(),
            reload: Reloads::default(),
            tenants: OnceLock::new(),
            shared,
        }
    }

    /// The tenant's slug; `None` for the service.
    pub fn tenant(&self) -> Option<Arc<str>> {
        match self.realm {
            Realm::Service => None,
            Realm::Tenant(_) => Some(Arc::clone(&self.standing.load().slug)),
        }
    }

    /// For an invite that is created now.
    pub fn invite_origin(&self) -> Origin {
        Origin {
            tenant: self.standing.load().slug.as_ref().to_owned(),
            address: PublicAddress::clone(&self.shared.public_address.load()),
            host_fingerprint: self.shared.host_fingerprint,
        }
    }

    /// Names the realm in every log line of what runs in it: ids are those of its own database. It
    /// has no parent, because a connection is the service's until its login.
    pub fn span(&self) -> Span {
        // The level of the worst line: a filter that hides the span would hide the name in all.
        tracing::error_span!(parent: None, "realm", name = %self.standing.load().slug)
    }

    /// Why nobody may be connected to the realm at `now`.
    pub fn refusal(&self, now: Timestamp) -> Option<Refusal> {
        let standing = self.standing.load();
        if standing.suspended {
            Some(Refusal::Suspended)
        } else if end_date::is_over(standing.ends_at, now) {
            Some(Refusal::Ended)
        } else {
            None
        }
    }

    /// The client for a request to the endpoint, which belongs to the service if it `is_global`.
    pub fn client(&self, endpoint: &Endpoint, is_global: bool) -> Result<Client<'_>, NotPublic> {
        let Upstreams { any, public } = &self.shared.upstream;
        if is_global || !self.standing.load().public_only {
            return Ok(any.pick());
        }
        // The resolver of the client sees names only.
        public_ip::check_url(endpoint.base_url())?;
        Ok(public.pick())
    }

    /// The balancer that knows the endpoints of the model.
    pub fn balancer_of(&self, model: &Model) -> &Arc<Balancer> {
        if model.global.is_some() {
            &self.shared.balancer
        } else {
            &self.balancer
        }
    }

    /// [`Audit::note`] for a caller that does not run in [`Self::span`].
    pub fn note(&self, event: &Event<'_>) {
        self.span().in_scope(|| self.audit.note(event));
    }

    /// Puts the stored policies, groups, models, endpoints, prices, user tokens and the warning
    /// level into force, and for the service the public address and what is assigned to tenants, with
    /// a [`Tenants::reload`]. Call it after every commit that changes one of them. After an error the
    /// previous state stays in force; discovery calls it again every few minutes, so a committed
    /// change is not lost.
    pub async fn reload(&self) -> Result<(), ApiError> {
        self.reload_alone().await?;
        if let Some(tenants) = self.tenants.get().and_then(Weak::upgrade) {
            tenants.reload().await;
        }
        Ok(())
    }

    /// [`Self::reload`] of this realm only.
    pub(crate) async fn reload_alone(&self) -> Result<(), ApiError> {
        self.reload.run(self.put_in_force()).await
    }

    async fn put_in_force(&self) -> Result<(), ApiError> {
        if let Realm::Tenant(id) = self.realm {
            self.mirror(id).await?;
        }
        let cipher = self.cipher.clone();
        let (shared, realm) = (Arc::clone(&self.shared), self.realm);
        let read = self.db.read(move |conn| -> rusqlite::Result<_> {
            let snapshot = Snapshot::read(conn, &cipher, realm, &shared.globals.load())?;
            let of_service = match realm {
                Realm::Service => Some((
                    settings::public_address(conn, &shared.config)?,
                    Globals::read(conn, &snapshot.catalog, &shared.zone)?,
                )),
                Realm::Tenant(_) => None,
            };
            Ok((snapshot, of_service))
        });
        let (snapshot, of_service) = read.await?;
        if let Some((_, globals)) = &of_service {
            let is_assigned = |tenant, provider| globals.assignment(tenant, provider).is_some();
            self.balancer.retain_tenants(is_assigned);
        }
        // Before any request sees the new endpoints: the balancer refuses those it does not know.
        self.balancer.refresh(&snapshot.catalog);
        self.live.store(Arc::new(snapshot));
        if let Some((address, globals)) = of_service {
            self.shared.public_address.store(Arc::new(address));
            self.shared.globals.store(Arc::new(globals));
        }
        self.limits_changed.send_replace(());
        Ok(())
    }

    /// Brings the mirrors of the tenant `id` in line with what is assigned to it.
    async fn mirror(&self, id: i64) -> Result<(), ApiError> {
        let shared = Arc::clone(&self.shared);
        let is_current =
            move |conn: &_| mirror::is_current(conn, shared.globals.load().offered(id));
        // A busy writer holds up only a tenant with something to write.
        if !self.db.read(is_current).await? {
            let shared = Arc::clone(&self.shared);
            // What is assigned when its turn comes: a reload that was given up leaves its write in
            // the queue, and that must not bring an older state back.
            let write =
                move |t: &Transaction<'_>| mirror::write(t, shared.globals.load().offered(id));
            self.db.write(write).await?;
        }
        Ok(())
    }
}

fn session_idle(config: &Config) -> Duration {
    Duration::from_mins(config.session_idle_minutes.get().into())
}

/// Waits for `permits` of a realm and then for `permits` of all realms: a realm with too many of
/// its own waits without taking places from the others.
pub async fn both_permits(
    own: &Arc<Semaphore>,
    all: &Arc<Semaphore>,
    permits: u32,
) -> Result<[OwnedSemaphorePermit; 2], AcquireError> {
    let own = Arc::clone(own).acquire_many_owned(permits).await?;
    Ok([own, Arc::clone(all).acquire_many_owned(permits).await?])
}

impl ClientPool {
    fn new(mut build: impl FnMut() -> reqwest::Result<reqwest::Client>) -> anyhow::Result<Self> {
        let shards = (0..SHARDS)
            .map(|_| {
                Ok(Shard {
                    client: build().context("creating the HTTP clients for endpoints")?,
                    running: Running(Arc::new(())),
                })
            })
            .collect::<anyhow::Result<Box<[_]>>>()?;
        Ok(Self { shards })
    }

    /// The client with the fewest requests, the first of several: what comes one after the other
    /// keeps one connection warm, and what runs at once is spread, because one HTTP/2 connection
    /// serves its requests far more slowly than several do.
    fn pick(&self) -> Client<'_> {
        let shard = self
            .shards
            .iter()
            .min_by_key(|shard| shard.running.count())
            .unwrap_or(&self.shards[0]);
        Client {
            client: &shard.client,
            running: shard.running.clone(),
        }
    }
}

fn client_builder() -> reqwest::ClientBuilder {
    let builder = reqwest::Client::builder();
    #[cfg(feature = "bench")]
    let builder = if std::env::var_os("BENCH_HTTP2").is_some() {
        builder.http2_prior_knowledge()
    } else {
        builder
    };
    builder
        .connect_timeout(Duration::from_secs(10))
        .pool_max_idle_per_host(MAX_IDLE_PER_HOST)
        .http2_initial_stream_window_size(H2_STREAM_WINDOW)
        .http2_initial_connection_window_size(H2_STREAM_WINDOW * H2_UNREAD)
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
}

impl Upstreams {
    fn new() -> anyhow::Result<Self> {
        Ok(Self {
            any: ClientPool::new(|| client_builder().build())?,
            public: ClientPool::new(|| client_builder().dns_resolver(PublicOnly).build())?,
        })
    }

    #[cfg(test)]
    pub(crate) fn running(&self) -> usize {
        let count = |pool: &ClientPool| {
            pool.shards
                .iter()
                .map(|shard| shard.running.count())
                .sum::<usize>()
        };
        count(&self.any) + count(&self.public)
    }
}

/// Serialises reloads of one realm and merges callers that arrive while one is running.
///
/// [`AppState::put_in_force`] only produces [`ApiError::Internal`] (via `rusqlite::Error`), and
/// callers sharing a failed reload receive its error wrapped in [`ApiError::Internal`].
#[derive(Default)]
struct Reloads {
    asked: AtomicU64,
    last: AsyncLock<LastReload>,
}

/// Outcome of the most recent completed reload. `answers` is how many had asked when it began.
#[derive(Default)]
struct LastReload {
    answers: u64,
    failed: Option<Arc<ApiError>>,
}

impl Reloads {
    async fn run(
        &self,
        reload: impl Future<Output = Result<(), ApiError>>,
    ) -> Result<(), ApiError> {
        let ticket = self.asked.fetch_add(1, Ordering::AcqRel) + 1;
        let mut last = self.last.lock().await;
        if last.answers < ticket {
            // Taken before the mirror and the read, so anyone who asks later gets a fresh one.
            let answers = self.asked.load(Ordering::Acquire);
            let failed = reload.await.err().map(Arc::new);
            *last = LastReload { answers, failed };
        }
        last.failed.as_ref().map_or(Ok(()), |error| {
            Err(anyhow::Error::from(Arc::clone(error)).into())
        })
    }
}

#[cfg(test)]
mod tests {
    use std::{future::pending, net::Ipv4Addr, pin::pin, sync::atomic::AtomicUsize};

    use futures_util::{FutureExt as _, future::join_all};
    use gk_policy::Qos;
    use tokio::{
        io::{AsyncReadExt as _, AsyncWriteExt as _},
        net::{TcpListener, TcpStream},
        sync::Notify,
        task::yield_now,
        time::{Instant, advance, pause, resume},
    };

    use super::*;
    use crate::{
        catalog::{Api, AuthStyle, Credential},
        prices::Prices,
        proxy::balance::Want,
        server::testing::{self, state},
        store::{
            models,
            prices::{self, PriceRow},
            providers::OnNewHost,
            testing::{
                ADMIN, NOW, add_endpoint, add_endpoint_with, add_model, add_policy, add_provider,
                add_user, endpoint, grant, model, require_tokens, set_token, token_options, write,
            },
        },
    };

    /// What a request of `user` for `name` finds: the upstream name and output price, if allowed.
    fn found(state: &AppState, user: i64, name: &str) -> Option<(String, Option<i64>)> {
        let live = state.live.load();
        let model = live.catalog.by_name(name)?;
        let route = &model.routes[0];
        live.policy
            .can_use(user, model.id)
            .then(|| (route.upstream_name.to_string(), model.prices.output))
    }

    #[tokio::test]
    async fn a_reload_puts_every_change_into_force_at_once_or_none() {
        let dir = tempfile::tempdir().expect("temp dir");
        let state = state(&dir);
        let db = &state.db;
        let alice = add_user(db, "alice").await;
        let local = add_provider(db, "local").await;
        let gpu = add_endpoint(db, local, "gpu").await;
        let qwen = add_model(db, local, "qwen", &[gpu]).await;
        let mut hidden = model("hidden", &[gpu]);
        hidden.published = false;
        write(db, move |t| models::create(t, NOW, ADMIN, local, &hidden))
            .await
            .expect("a new model");
        let all = add_policy(db, grant(alice, local)).await.expect("valid");
        assert_eq!(found(&state, alice, "qwen"), None, "not in force yet");
        state.reload().await.expect("reloads");
        assert_eq!(
            found(&state, alice, "qwen"),
            Some(("qwen".to_owned(), None))
        );
        assert_eq!(found(&state, alice, "hidden"), None);

        let running = state.live.load_full();
        let published = running.catalog.by_name("qwen").expect("published");
        let shown = [
            &published.display_name,
            &published.description,
            &published.provider,
        ];
        assert_eq!(
            shown.map(|text| &**text),
            ["qwen (shown)", "About qwen.", "local"]
        );
        let want = Want {
            tenant: 0,
            class: Qos::Normal,
            user: alice,
            model: published,
            api: Api::Chat,
            session: None,
            forced: None,
            tried: &[],
            arrived: Instant::now(),
        };
        let picked = state.balancer.try_pick(&want, true);
        assert!(picked.is_ok(), "the balancer knows the endpoint");
        drop(picked);

        let mut renamed = model("qwen3", &[gpu]);
        "Qwen/Qwen3".clone_into(&mut renamed.endpoints[0].upstream_name);
        write(db, move |t| {
            models::update(t, NOW, ADMIN, qwen, &renamed)?;
            let prices = Prices {
                output: Some(4),
                ..Prices::default()
            };
            let row = PriceRow {
                model_id: qwen,
                prices,
            };
            prices::put(t, NOW, ADMIN, &[row])?;
            // As if the row was damaged.
            t.execute("UPDATE policy_block SET settings = '{'", [])?;
            Ok(())
        })
        .await
        .expect("valid changes");
        state
            .reload()
            .await
            .expect_err("the policy is not readable");
        assert_eq!(
            found(&state, alice, "qwen"),
            Some(("qwen".to_owned(), None)),
            "the old state stays whole"
        );

        // Once the row is readable, the next reload catches up with all of it.
        let settings = serde_json::to_string(&all.blocks[1].settings).expect("serialises");
        write(db, move |t| {
            t.execute("UPDATE policy_block SET settings = ?1", [settings])?;
            Ok(())
        })
        .await
        .expect("a valid statement");
        state.reload().await.expect("reloads");
        assert_eq!(found(&state, alice, "qwen"), None);
        assert_eq!(
            found(&state, alice, "qwen3"),
            Some(("Qwen/Qwen3".to_owned(), Some(4)))
        );
        // A request that started before keeps what it was admitted with.
        assert_eq!(published.prices.output, None);
    }

    async fn assert_shared_follow_up(case: &str, failure: Option<&'static str>) {
        const WAITERS: usize = 5;

        let reloads = Reloads::default();
        let runs = AtomicUsize::new(0);
        let committed = AtomicUsize::new(1);
        let observed = AtomicUsize::new(0);
        let gate = Notify::new();

        let mut first = pin!(reloads.run(async {
            runs.fetch_add(1, Ordering::Relaxed);
            let seen = committed.load(Ordering::Acquire);
            gate.notified().await;
            observed.store(seen, Ordering::Release);
            Ok(())
        }));
        assert!(first.as_mut().now_or_never().is_none(), "{case}");
        assert_eq!(runs.load(Ordering::Relaxed), 1, "{case}");

        let mut waiters = Vec::with_capacity(WAITERS);
        for step in 2..=(WAITERS + 1) {
            committed.store(step, Ordering::Release);
            let mut waiter = Box::pin(reloads.run(async {
                runs.fetch_add(1, Ordering::Relaxed);
                observed.store(committed.load(Ordering::Acquire), Ordering::Release);
                failure.map_or(Ok(()), |msg| Err(anyhow::anyhow!(msg).into()))
            }));
            assert!(waiter.as_mut().now_or_never().is_none(), "{case}");
            waiters.push(waiter);
        }
        assert_eq!(runs.load(Ordering::Relaxed), 1, "{case}");

        gate.notify_one();
        first.await.expect("first reload succeeds");
        assert_eq!(observed.load(Ordering::Acquire), 1, "{case}");

        let results = join_all(waiters).await;
        assert_eq!(runs.load(Ordering::Relaxed), 2, "{case}");
        assert_eq!(observed.load(Ordering::Acquire), WAITERS + 1, "{case}");
        for result in results {
            match failure {
                None => assert!(result.is_ok(), "{case}: {result:?}"),
                Some(msg) => assert!(
                    matches!(
                        &result,
                        Err(ApiError::Internal(source)) if format!("{source:#}").contains(msg)
                    ),
                    "{case}: {result:?}"
                ),
            }
        }
    }

    #[tokio::test]
    async fn waiting_reloads_share_one_follow_up_and_its_outcome() {
        for (case, failure) in [("ok", None), ("error", Some("disk full"))] {
            assert_shared_follow_up(case, failure).await;
        }
    }

    #[tokio::test]
    async fn a_cancelled_running_reload_does_not_strand_waiting_callers() {
        let reloads = Reloads::default();
        let runs = AtomicUsize::new(0);
        let gate = Notify::new();

        let mut first = pin!(reloads.run(async {
            runs.fetch_add(1, Ordering::Relaxed);
            gate.notified().await;
            Err(anyhow::anyhow!("stale").into())
        }));
        assert!(first.as_mut().now_or_never().is_none());

        let mut second = Box::pin(reloads.run(async {
            runs.fetch_add(1, Ordering::Relaxed);
            pending::<()>().await;
            Ok(())
        }));
        let mut third = pin!(reloads.run(async {
            runs.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }));
        assert!(second.as_mut().now_or_never().is_none());
        assert!(third.as_mut().now_or_never().is_none());

        gate.notify_one();
        first.await.expect_err("first reload fails");

        assert!(second.as_mut().now_or_never().is_none());
        assert_eq!(runs.load(Ordering::Relaxed), 2);
        drop(second);

        third.await.expect("waiting caller runs its own reload");
        assert_eq!(runs.load(Ordering::Relaxed), 3);
    }

    #[tokio::test]
    async fn app_state_reload_merges_waiting_callers_and_puts_their_commits_in_force() {
        let dir = tempfile::tempdir().expect("temp dir");
        let state = state(&dir);
        let db = &state.db;
        let alice = add_user(db, "alice").await;
        let local = add_provider(db, "local").await;
        let gpu = add_endpoint(db, local, "gpu").await;
        add_model(db, local, "qwen", &[gpu]).await;
        add_policy(db, grant(alice, local)).await.expect("valid");
        state.reload().await.expect("initial reload");

        let held = state.db.hold_reads();
        let mut first = pin!(state.reload());
        assert!(first.as_mut().now_or_never().is_none());

        let mut second = pin!(state.reload());
        let mut third = pin!(state.reload());
        assert!(second.as_mut().now_or_never().is_none());
        assert!(third.as_mut().now_or_never().is_none());

        drop(held);
        first.await.expect("first reload succeeds");
        let after_first = state.live.load_full();
        assert_eq!(found(&state, alice, "m1"), None);

        add_model(db, local, "m1", &[gpu]).await;
        second.await.expect("second reload succeeds");
        let after_second = state.live.load_full();
        assert!(
            !Arc::ptr_eq(&after_first, &after_second),
            "waiting callers trigger a follow-up reload"
        );
        assert_eq!(found(&state, alice, "m1"), Some(("m1".to_owned(), None)));

        third.await.expect("third reload succeeds");
        let after_third = state.live.load_full();
        assert!(
            Arc::ptr_eq(&after_second, &after_third),
            "waiting callers share that one follow-up reload"
        );
    }

    /// Whether the endpoint is in use and takes user tokens, and what each user would send.
    fn sent(state: &AppState, users: [i64; 3]) -> (bool, bool, [Result<String, String>; 3]) {
        let live = state.live.load();
        let model = live.catalog.by_name("qwen").expect("published");
        let endpoint = &model.routes[0].endpoint;
        let is_per_user = matches!(endpoint.credential, Credential::PerUser(AuthStyle::Bearer));
        let tokens = users.map(|user| match live.user_token(user, model) {
            Ok(token) => Ok(token.and_then(|t| t.header(AuthStyle::Bearer)).map_or_else(
                || "none".to_owned(),
                |(_, value)| value.to_str().expect("text").to_owned(),
            )),
            Err(error) => Err(error.to_string()),
        });
        (endpoint.enabled, is_per_user, tokens)
    }

    #[tokio::test]
    async fn a_provider_with_user_tokens_needs_no_key_of_its_own_but_each_user_a_usable_one() {
        let dir = tempfile::tempdir().expect("temp dir");
        let state = state(&dir);
        let (db, cipher) = (&state.db, &state.cipher);
        let local = add_provider(db, "local").await;
        let mut gpu = endpoint("gpu");
        gpu.auth_style = AuthStyle::Bearer;
        let gpu = add_endpoint_with(db, local, gpu).await;
        add_model(db, local, "qwen", &[gpu]).await;
        let users = [
            add_user(db, "alice").await,
            add_user(db, "bob").await,
            add_user(db, "carol").await,
        ];
        let [alice, bob, _] = users;
        require_tokens(db, local, OnNewHost::Delete).await;
        for user in [alice, bob] {
            let set = set_token(db, cipher, ADMIN, (user, local), "sk-user").await;
            set.expect("the switch is on");
        }
        write(db, move |t| {
            t.execute("UPDATE endpoint SET api_key_enc = 'v1:damaged'", [])?;
            t.execute(
                "UPDATE user_token SET token_enc = 'v1:damaged' WHERE user_id = ?1",
                [bob],
            )?;
            Ok(())
        })
        .await
        .expect("valid statements");
        state.reload().await.expect("reloads");
        let missing = "The provider local needs your own token. Set it on the Models page of \
                       GateKeeper.";
        let missing = || Err(missing.to_owned());
        let expected = [Ok("Bearer sk-user".to_owned()), missing(), missing()];
        assert_eq!(sent(&state, users), (true, true, expected));

        // Without the switch the endpoint's own key counts again, and that one is damaged.
        write(db, token_options(local, false, Some(OnNewHost::Delete)))
            .await
            .expect("off with the choice");
        state.reload().await.expect("reloads");
        let none = [(); 3].map(|()| Ok("none".to_owned()));
        assert_eq!(sent(&state, users), (false, false, none));
    }

    #[tokio::test]
    async fn invites_name_the_address_of_the_service_whatever_a_tenant_has_stored() {
        let dir = tempfile::tempdir().expect("temp dir");
        let (service, tenant) = testing::states(&dir);
        let set = async |state: &AppState, value: &'static str| {
            let set = "INSERT OR REPLACE INTO setting VALUES ('public_address', ?1)";
            write(&state.db, move |t| Ok(t.execute(set, [value])?))
                .await
                .expect("a valid statement");
            let is_in_force = state.reload().await.is_ok();
            let address = service.shared.public_address.load();
            (is_in_force, address.to_string())
        };
        let named = |is_in_force, address: &str| (is_in_force, address.to_owned());
        let of_tenant = set(&tenant, r#""tenant.example:1""#).await;
        assert_eq!(of_tenant, named(true, "gate.example:2222"), "the config's");
        let of_service = set(&service, r#""[2001:db8::1]:22""#).await;
        assert_eq!(of_service, named(true, "[2001:db8::1]:22"));
        let broken = set(&service, r#""no port""#).await;
        assert_eq!(broken, named(false, "[2001:db8::1]:22"), "no fallback");
    }

    #[tokio::test]
    async fn a_realm_that_waits_for_its_own_permits_takes_none_from_the_others() {
        let all = Arc::new(Semaphore::new(2));
        let [a, b] = [(); 2].map(|()| Arc::new(Semaphore::new(1)));
        let _first = both_permits(&a, &all, 1).await.expect("never closed");
        let mut second = std::pin::pin!(both_permits(&a, &all, 1));
        assert!(second.as_mut().now_or_never().is_none());
        let of_b = both_permits(&b, &all, 1).now_or_never();
        let of_b = of_b.expect("there is a place").expect("never closed");
        let c = Arc::new(Semaphore::new(1));
        assert!(
            both_permits(&c, &all, 1).now_or_never().is_none(),
            "all taken"
        );
        drop(of_b);
        assert!(both_permits(&c, &all, 1).now_or_never().is_some());
    }

    #[tokio::test]
    async fn upstreams_reuse_the_first_shard_spread_what_runs_at_once_and_isolate_the_public_pool()
    {
        use foldhash::HashSet;

        use crate::catalog::testing::endpoint;

        let dir = tempfile::tempdir().expect("temp dir");
        let state = state(&dir);
        let private = endpoint("http://127.0.0.1:8080");
        let public = endpoint("https://api.example.com");
        let ptr = |client: &Client<'_>| std::ptr::from_ref::<reqwest::Client>(client);

        // Sequential requests reuse the first shard.
        let first = ptr(&state.client(&private, false).expect("client"));
        for _ in 0..SHARDS {
            assert_eq!(ptr(&state.client(&private, false).expect("client")), first);
        }
        assert_eq!(state.shared.upstream.running(), 0);

        // What runs at once is spread evenly.
        let all = || {
            let clients = (0..SHARDS).map(|_| state.client(&private, false).expect("client"));
            clients.collect::<Vec<_>>()
        };
        let mut held = all();
        let any_set: HashSet<_> = held.iter().map(ptr).collect();
        assert_eq!(any_set.len(), SHARDS);
        let second_round = all();
        assert_eq!(
            second_round.iter().map(ptr).collect::<HashSet<_>>(),
            any_set
        );
        let freed_ptr = ptr(&held.swap_remove(3));
        assert_eq!(
            ptr(&state.client(&private, false).expect("client")),
            freed_ptr,
            "picks the shard with the fewest running requests"
        );
        drop(second_round);
        drop(held);
        assert_eq!(state.shared.upstream.running(), 0);

        // Under `public_only`, literal private endpoints are rejected, global ones use `any`,
        // and public ones use a disjoint `public` shard set.
        let standing = Standing {
            public_only: true,
            ..Standing::service()
        };
        state.standing.store(Arc::new(standing));

        state
            .client(&private, false)
            .err()
            .expect("private endpoint blocked for public_only tenant");
        let global_ptr = ptr(&state.client(&private, true).expect("global uses any"));
        assert!(any_set.contains(&global_ptr));

        // Every public shard is disjoint from `any` and rejects resolving a private name.
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .expect("a free port");
        let address = listener.local_addr().expect("bound");
        let localhost = endpoint(&format!("http://localhost:{}/", address.port()));
        let mut held = Vec::with_capacity(SHARDS);
        let mut public_set = HashSet::default();
        for shard in 0..SHARDS {
            let client = state
                .client(&localhost, false)
                .expect("check_url allows host names");
            assert!(
                public_set.insert(ptr(&client)),
                "shard {shard} already tested"
            );
            let error = client
                .get(localhost.base_url().clone())
                .timeout(Duration::from_secs(10))
                .send()
                .await
                .expect_err("public shard refuses localhost");
            assert!(
                anyhow::Chain::new(&error).any(<dyn std::error::Error>::is::<NotPublic>),
                "shard {shard}: {error:?}"
            );
            drop(client);
            held.push(state.client(&public, false).expect("client"));
        }
        assert_eq!(public_set.len(), SHARDS);
        assert!(any_set.is_disjoint(&public_set));
        drop(held);
        assert_eq!(state.shared.upstream.running(), 0);
    }

    #[tokio::test]
    async fn unread_http2_answers_on_one_client_do_not_stall_other_requests() {
        use std::convert::Infallible;

        use bytes::Bytes;
        use http_body_util::Full;
        use hyper::service::service_fn;
        use hyper_util::rt::{TokioExecutor, TokioIo};
        use tokio::time::timeout;

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .expect("a free port");
        let address = listener.local_addr().expect("bound");
        let big = Bytes::from(vec![b'x'; 4 << 20]);
        let small = Bytes::from(vec![b'y'; 8 << 10]);
        let service = service_fn(move |request: hyper::Request<hyper::body::Incoming>| {
            let body = [&small, &big][usize::from(request.uri().path() == "/big")].clone();
            std::future::ready(Ok::<_, Infallible>(hyper::Response::new(Full::new(body))))
        });
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accepts");
            _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                .serve_connection(TokioIo::new(stream), service)
                .await;
        });

        let client = client_builder()
            .http2_prior_knowledge()
            .build()
            .expect("h2 client");
        let mut held = Vec::new();
        for _ in 1..H2_UNREAD {
            let answer = client
                .get(format!("http://{address}/big"))
                .send()
                .await
                .expect("head arrives");
            assert_eq!(answer.status(), 200);
            held.push(answer);
        }
        settle().await;

        let answer = client
            .get(format!("http://{address}/small"))
            .send()
            .await
            .expect("small head arrives");
        assert_eq!(answer.status(), 200);
        let body = timeout(Duration::from_secs(5), answer.bytes())
            .await
            .expect("small body does not stall")
            .expect("readable");
        assert_eq!(body.len(), 8 << 10);
        drop(held);
        server.abort();
    }

    /// Answers every request with "ok" and counts the connections in `opened`.
    async fn serve_ok(listener: TcpListener, opened: Arc<AtomicUsize>) {
        loop {
            let (stream, _) = listener.accept().await.expect("accepts");
            opened.fetch_add(1, Ordering::Relaxed);
            tokio::spawn(answer_ok(stream));
        }
    }

    async fn answer_ok(mut stream: TcpStream) {
        let mut request = [0; 4096];
        while stream.read(&mut request).await.is_ok_and(|read| read > 0) {
            let answer = b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok";
            stream.write_all(answer).await.expect("the client reads");
        }
    }

    /// Lets the other tasks run: a connection goes back to its pool in one of its own.
    async fn settle() {
        for _ in 0..16 {
            yield_now().await;
        }
    }

    #[tokio::test]
    async fn requests_a_few_seconds_apart_reuse_connections_to_their_endpoint() {
        const REQUESTS: usize = 24;

        let dir = tempfile::tempdir().expect("temp dir");
        let state = state(&dir);
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await;
        let listener = listener.expect("a free port");
        let address = listener.local_addr().expect("bound");
        let opened = Arc::new(AtomicUsize::new(0));
        let server = tokio::spawn(serve_ok(listener, Arc::clone(&opened)));

        let endpoint = crate::catalog::testing::endpoint(&format!("http://{address}/v1"));
        for _ in 0..REQUESTS {
            let client = state.client(&endpoint, false).expect("allowed");
            let sent = client.get(endpoint.base_url().clone()).send().await;
            let body = sent.expect("an answer").bytes().await;
            assert_eq!(body.expect("the whole answer"), "ok");
            settle().await;
            pause();
            advance(Duration::from_secs(12)).await;
            resume();
        }
        server.abort();
        let opened = opened.load(Ordering::Relaxed);
        assert!(
            opened <= REQUESTS / 2,
            "{REQUESTS} requests opened {opened} connections"
        );
    }
}
