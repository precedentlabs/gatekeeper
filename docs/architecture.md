# GateKeeper v1 architecture map

Everything below comes from reading sources. Nothing was compiled, built or run. All sizes are estimates. `R:` means `russh-0.67.1/src/`, and `K:` means `ssh-key-0.7.1/src/`.

`docs/design.md` has moved past the plan. It adds "Visual language" and step 11 (README). This map covers those too, and follows `AGENTS.md`.

## Fit

| Data / concern | Owner |
|---|---|
| Crypto profile, invite encoding, username rule, tunnel target names | `gk-proto` |
| Policy document types, graph rules, limits, counters | `gk-policy` |
| Profiles, private keys, tunnel state | `gk-client` |
| Identity | `gatekeeper/src/ssh/identity.rs` |
| SQL, HTTP, upstream traffic, usage | `gatekeeper` |

## Delete

n/a: greenfield

## Prep refactor

None. The pinned seams below take its place.

## Paths

| | A: spec layout as written | B: spec layout plus pinned seams (recommended) |
|---|---|---|
| Net code | ~14,000 (Rust ~7,000, TS ~7,000) | about the same, +150 for seams |
| Net tests | ~4,500 | ~4,500 |
| Concepts | 4 crates, 3 UI packages, 1 Tauri crate | same |
| Files edited by 4 or more steps | `ssh.rs`, router, `state.rs`, `error.rs`, `db.rs`, both lockfiles | router only, one line per step |
| Contracts changed | none | none |
| Gate sites | `cfg(unix)` file mode in `private_file.rs`; `cfg(target_os = "linux")` close-to-minimise in `src-tauri/src/window.rs` | same |

---

# 1. Module layout

**`crates/gk-proto/src/`**

| File | Responsibility |
|---|---|
| `compress.rs` | `ZstdStream<S>` (one RFC 8878 frame per direction, isolated `CCtx`/`DCtx`), `STREAM_LEVEL=1`, `SERVER_WINDOW_LOG=15` (32 KiB server encoder window), `CLIENT_WINDOW_LOG=17` (128 KiB client encoder window), `MAX_WINDOW_LOG=17` (128 KiB decoder maximum) |
| `crypto.rs` | `preferred()`, `KEY_ALGORITHM`, `fingerprint(&PublicKey)`, `generate_key()` |
| `invite.rs` | `Invite` encode/decode, `code_hash` (SHA-384) |
| `username.rs` | `[a-z0-9._-]{1,32}`, not `join` |
| `login.rs` | `<realm>/<name>`: `SERVICE`, `parse`, `format` |
| `join.rs` | Bodies and answers of `POST /join/preview` and `POST /join` |
| `limits.rs` | `MonthlyLimit`, the row of `GET /me/budgets` and of its stream |
| `sse.rs` | `Framer`: splits a server-sent event stream into events and forwards it with them edited |
| `display.rs` | `is_unsafe`: characters unsafe to display, for addresses, names and the audit log; `NAME_CHARS`: the longest name of an organization |
| `private_file.rs` | Create or replace a file with mode 0600 on Unix. Used by the server and the client |
| `lib.rs` | Constants: `TUNNEL_HOST="gatekeeper"`, `TUNNEL_ZSTD_HOST="gatekeeper-zstd"`, `JOIN_HOST="join"`, `TUNNEL_PORT=80`, `JOIN_USER="join"`; enum `ChannelMode` |

**`crates/gk-policy/src/`**

| File | Responsibility |
|---|---|
| `document.rs` | Serde types, used as DB JSON, API JSON and engine input |
| `graph.rs` | `validate` |
| `compile.rs` | `Engine`, `Compiled`: blocks and links, from which the paths of a user are worked out when asked for |
| `window.rs` | Time-window open/next-open |
| `counters.rs` | `Counters`, `Permit`: running slots, RPM log and monthly use of blocks and assignments |
| `month.rs` | `Month`, `Monthly`, `MonthlyKind`: what is limited per calendar month |
| `admit.rs` | Check order and path choice |
| `describe.rs` | Effective limits, current use, priority class |

**`crates/gk-client/src/`**

| File | Responsibility |
|---|---|
| `profile.rs` | `client.toml` read/write |
| `keys.rs` | Generate, encrypt, load |
| `session.rs` | One authenticated russh connection |
| `http.rs` | HTTP requests, each on an own channel of a `Session`: `exchange`, one decoded answer; `Events`, an answer that is a stream of server-sent events |
| `tunnel.rs` | Listener, reconnect loop, status, per-channel `ZstdStream` relay (`gatekeeper-zstd:80`) via lock-free `Pipe` |
| `backoff.rs` | Delay sequence |
| `join.rs` | Preview of an invite and join exchange, `default_name` |
| `limits.rs` | `LimitsWatch`: keeps the stream of the monthly limits open while the tunnel is connected, with the pauses of `backoff.rs` after each list and failure; reads on in a pause and keeps the newest list |

**`crates/gatekeeper/src/`** (lib plus a thin `main.rs`; `tests/` needs the lib target)

| File | Responsibility |
|---|---|
| `cli.rs`, `cli/{init,serve,invite,audit,join,connect}.rs` | Commands; the only stdout |
| `config.rs` | `gatekeeper.toml` |
| `error.rs` | `ApiError`, `Dialect` |
| `db.rs`, `schema/base.sql`, `schema/service.sql`, `schema/0004_*.sql` | Writer thread, readers, what every database starts with, what the service's has besides, and numbered migrations |
| `files.rs` | `create`, `host_key`, `database`, the paths of the data folder; `create_tenant`, `remove_tenant`: a tenant's row, folder and database |
| `realm.rs` | `Realm`: the service or a tenant, and how its logs name a user; `Standing`: what the service has decided about a tenant |
| `end_date.rs` | The end of a tenant's or a user's access: whether it has come, and whether a stored value is a time |
| `own_task.rs` | `in_own_task`: work of a request that goes on when its client hangs up |
| `tenants.rs` | `Served`: a realm and its router; `Tenants`: the realms that are served, by slug, and the tasks that write their usage records; tenants that are added, changed, closed and removed while the server runs |
| `state.rs` | `Shared`: what all realms share; `AppState`: one realm, `reload`, `span`, the signal `limits_changed` (R9 in section 9) |
| `snapshot.rs` | `Snapshot`: policies, models, user tokens and what monthly limits show (warning level, names, mirrors), of one state of the database; `Globals`: what the service offers its tenants, from the same state of its own |
| `ledger.rs` | `Ledger`: what tenants use of global models until it is written, its writer, and whether it can be written |
| `ssh.rs` | `Server`, `Handler`, channel accept (`ChannelMode` dispatch, wire byte counters, `ZstdStream` wrapping) |
| `ssh/accept.rs` | Accept loop, pre-auth permits, deadline |
| `ssh/identity.rs` | `Identity`, `JoinPeer`, `actor`: who sends a request |
| `ssh/login.rs` | Login: key check, refused logins, bursts of them |
| `conns.rs` | Live-connection registry |
| `router.rs` | Merges routers, applies the guard |
| `guard.rs` | Host, Origin, CSRF |
| `join.rs` | Join router |
| `attempts.rs` | Bounded attempt limit per key: join attempts, login bursts, changes under `/me`; `network`, the source all per-IP limits count by (IPv6: per /64) |
| `server.rs` | `start`, `Running`: builds the join router, owns every task but those of `Tenants`, and the shutdown order |
| `seal.rs` | `master.key`, encryption of API keys and user tokens (`Owner`) |
| `store/{tenants,users,keys,invites,groups,providers,models,prices,policies,settings,audit,usage,usage_report,name,column,user_tokens,secret}.rs` | SQL only, functions over `&Connection`; `secret` is the one rule for API keys and tokens |
| `store/monthly_use.rs` | What the policies counted per month: written with the usage rows, restored at start, purged; the `limit.*` audit entries |
| `store/ledger.rs` | The ledger's table: adding to it, invoices, sums by day, and what an assignment's month starts from |
| `store/assignments.rs` | What the service assigns to tenants: terms and chosen models |
| `store/mirror.rs` | The mirrors of assigned providers and models in a tenant's database; the only writer of them |
| `store/seats.rs` | Seat codes and who joined with them; one that is taken creates a user |
| `catalog.rs` | In-memory models, endpoints, prices |
| `public_ip.rs` | Which addresses are public; the DNS resolver and the URL check for endpoints that may not be internal |
| `discovery.rs`, `discovery/user_lists.rs` | 5-minute model polling, the one `GET /models`; per-token lists, their cache, `Shown` and Check |
| `export.rs` | Audit and request log as a JSON lines file, stored cursor, rotation |
| `retention.rs` | Daily purge in batches |
| `skill.rs`, `skill.md` | The skill file for AI agents and its template |
| `hours.rs` | Opening hours in words |
| `proxy.rs` | `/v1` routes and orchestration |
| `proxy/body.rs` | Top-level rewrite, input estimate |
| `proxy/json.rs` | Shared RFC 8259 scanning, container nesting, and value skipping for `body` and `usage` |
| `proxy/headers.rs` | Request/response header filters |
| `proxy/session_key.rs` | Session key |
| `proxy/balance.rs` | Pins, in-flight, health |
| `proxy/upstream.rs` | reqwest client, retry/failover |
| `proxy/upstream_error.rs` | Errors of a global model's upstream without their text |
| `proxy/usage.rs` | Per-API usage parsing, cost |
| `proxy/meter.rs` | Completion guard and response body |
| `proxy/records.rs` | Bounded queue of usage rows and their writer |
| `proxy/uploads.rs` | Request-body memory budgets (user, tenant, server), per-user decoded-byte bucket and stall limit; the body of a try, which is taken back at its end |
| `proxy/responses.rs` | Owner, endpoint and tokens of stored responses |
| `proxy/models.rs` | `/v1/models` |
| `api.rs`, `api/{commit,extract,me,users,groups,providers,models,prices,policies,usage,audit,access_review,settings,tokens,service}.rs` | Management routes, the changes that commit, their extractors and JSON types; `service`: the routes of a service admin and the way into those of a tenant |
| `api/csv.rs` | Lines of a CSV file, safe to open in a spreadsheet |
| `api/assigned.rs` | `/admin/assigned-providers` |
| `api/limits.rs` | Monthly limits of policies and assignments as the API shows them |
| `api/service/assignments.rs` | `/service/tenants/{slug}/assignments` |
| `api/service/invoices.rs` | `/service/invoices`, also as CSV, and `/service/usage` |
| `api/service/tenants.rs` | `/service/tenants` |
| `api/seats.rs` | `/admin/seat-invites` |
| `web.rs`, `../build.rs` | Embedded UI |
| `../examples/bench/` | Load bench: whole requests through real processes, alone or against another build; the feature `bench` lets it use HTTP/2 without TLS |
| `../examples/demo/` | Demo server for the browser tests and screenshots: real server, made-up company, scripted model server |

**`ui/`**

| Folder | Responsibility |
|---|---|
| `shared/src/{theme.css,components/,api.ts}` | Visual language, shadcn primitives, wire types |
| `web/src/api/` | fetch wrapper (CSRF header), query hooks |
| `web/src/pages/user/`, `pages/admin/`, `pages/service/` | One file per page; `service/Opened` frames a tenant's admin pages for a service admin |
| `web/src/charts/` | Usage range picker, series, axis ticks, charts, totals and `UsageView`, the usage report of both usage views |
| `web/src/policy/` | `graph.ts` (rules), `store.ts` (local edits), `Canvas`, `Palette`, `blocks/`, `SidePanel`, `PriorityField`, `WeekGrid` |
| `web/src/limits/` | `LimitField`: one limit in counts, tokens or USD, with Inherit, Unlimited or Value. `names.ts`: what the limits of a block and an assignment are called and count. `WholeNumberField`: a whole number in a range; `WarningLevelField`, one of them. The caller's monthly limits: `Banner` above every page, `MonthlyLimits` on the overview; `Meter`, the bar of a limit, and `LimitAmount`, it with the amounts; `view.ts`, how a limit and its state look and read |
| `web/src/end-date/` | `EndDateField`: the last day of an access that ends, a user's or a tenant's, and `endsAt`, the time it stands for; `isOver`, whether an end date has come |
| `desktop/src/` | Connections, add, edit, in-app updater (`updater.ts`, `UpdateDialog.tsx`) |
| `desktop/src-tauri/src/{main,commands,connections,error,json_file,notices,tray,updater,window,secrets}.rs` | Commands, tunnels and profiles, atomic JSON helpers, notices of monthly limits, tray, in-app updater, close behaviour, keychain |
| `e2e/` | Playwright against the demo server, screenshots |

---

# 2. Shared seams

```rust
// gk-proto
pub fn preferred() -> russh::Preferred;
pub struct Invite { … }                                                 // section 9; no Debug
impl Invite { pub fn encode(&self) -> String; pub fn decode(s: &str) -> Result<Self, InviteError>; }
pub fn code_hash(code: &[u8; 32]) -> [u8; 48];
pub fn is_valid_address(host: &str, port: u16) -> bool;                 // invite.rs; also for `public_address`
pub struct JoinRequest { … }     // join.rs, body of POST /join: section 9; no Debug
pub mod private_file { pub fn create(..); pub fn replace(path: &Path, contents: &[u8]) -> io::Result<()>; pub fn read(path: &Path) -> io::Result<..>; } // read refuses a file others can access (Unix)
```

```rust
// gatekeeper: identity, connections
#[derive(Clone)]
pub struct Identity { pub user_id: i64, pub username: Arc<str>, pub key_id: i64,
                      pub key_fingerprint: Arc<str>, pub is_admin_key: bool, pub conn_id: u64, pub ip: IpAddr, pub ip_str: Arc<str> }
/// Extension on join-only connections; never an Identity.
#[derive(Clone)]
pub struct JoinPeer { pub key: Arc<PublicKey>, pub key_fingerprint: Arc<str>, pub ip: IpAddr }   // JoinPeer::new(key, ip)

pub struct Conns { /* AtomicU64, parking_lot::Mutex<HashMap<u64, Conn>> */ }
impl Conns {
    pub fn new(started: Timestamp) -> Self;   // ids start at unix seconds x 100,000, unique across restarts
    pub fn register(self: &Arc<Self>, user_id: i64, key_id: i64) -> Option<ConnGuard>; // Drop removes; None at 16 connections of the key
    pub fn close_user(&self, user_id: i64, spared: Option<u64>); // also close_key; close_conn(conn_id)
    pub fn close_key(&self, key_id: i64);
}
pub struct ConnGuard { pub conn_id: u64, pub close: CancellationToken, /* registry */ }
```

```rust
// gatekeeper: db. Every write is one BEGIN IMMEDIATE transaction.
impl Db {
    pub fn open(path: &Path) -> anyhow::Result<Self>;
    pub async fn read<T, E>(&self, f: impl FnOnce(&Connection) -> Result<T, E> + Send + 'static) -> Result<T, E>
      where T: Send + 'static, E: From<rusqlite::Error> + Send + 'static;
    pub async fn write<T, E>(&self, f: impl FnOnce(&Transaction<'_>) -> Result<T, E> + Send + 'static) -> Result<T, E>
      where T: Send + 'static, E: From<rusqlite::Error> + Send + 'static;
    /// For Drop: never waits; failure is logged with `what`.
    pub fn write_detached(&self, what: &'static str,
        f: impl FnOnce(&Transaction<'_>) -> rusqlite::Result<()> + Send + 'static);
    pub fn close(&self);                      // blocking: drains and joins the writer thread; also on drop
}

// gatekeeper: state
pub struct AppState { pub config: Config, pub db: Arc<Db>, pub audit: Audit, pub conns: Arc<Conns>, pub cipher: Cipher,
    pub host_fingerprint: Fingerprint,        // goes into every invite
    pub counters: Counters, pub live: ArcSwap<Snapshot>, reload: Reloads,
    pub limits_changed: watch::Sender<()>,    // wakes the streams of `/me/budgets/events`; section 9, R9
    pub balancer: Arc<Balancer>, pub upstream: reqwest::Client,
    pub reports: Arc<Semaphore>, pub limit_checks: Arc<Semaphore>, pub proxy: ProxyState }   // `proxy`: response owners, usage queue, body budgets (server-wide budget in `Shared::upload_memory`)
pub struct Snapshot { pub policy: Compiled, pub catalog: Catalog,
    pub tokens: HashMap<(i64, i64), Arc<UserToken>>,   // (user_id, provider_id), only providers with the switch on
    pub warn_percent: u8,
    pub block_names: HashMap<Uuid, String>,            // what each block with a monthly limit stands for
    pub mirrored: Vec<(i64, i64)> }                    // (id at the service, id in the tenant); empty for the service
impl Snapshot { pub fn user_token(&self, user: i64, model: &Model) -> Result<Option<&Arc<UserToken>>, ApiError>; } // the one decider; section 8
impl AppState { pub async fn reload(&self) -> Result<(), ApiError>; } // call after commit

pub fn routes() -> axum::Router<Arc<AppState>>;   // exposed by proxy, api and web; api takes the state for its admin layer
```

The spec's `ArcSwap<Compiled>` becomes one swap holding policy, catalog and user tokens. A model or token change then cannot be half visible. `reload` serialises reads so an older one never overwrites a newer one, and merges callers that arrive while a reload is running into a single follow-up read that starts after their calls.

```rust
// gk-policy: document (serde; DB, API and engine)
pub struct Policy { pub id: Uuid, pub name: String, pub timezone: String, pub enabled: bool,
                    pub sort: i64, pub version: i64, pub blocks: Vec<Block>, pub edges: Vec<Edge> }
pub struct Block { pub id: Uuid, #[serde(flatten)] pub target: Target,
                   pub settings: BlockSettings, pub x: f64, pub y: f64 }
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Target { User { user_id: i64 }, Group { group_id: i64 },
                  Provider { provider_id: i64 }, Model { model_id: i64 } }
pub struct Edge { pub from: Uuid, pub to: Uuid }
/// All four limit keys are required in JSON; `null` means inherit.
pub struct BlockSettings { pub rpm: Option<Limit>, pub concurrency: Option<Limit>,
    pub windows: Option<Windows>, pub qos: Option<Qos>, pub all_models: bool, pub counting: Counting }
pub enum Limit { Unlimited, Max(NonZeroU32) }     // "unlimited" | n; 0 is rejected, no access means no path
pub enum Windows { Any, Only(Vec<Window>) }       // "any" | [..]
pub struct Window { pub days: Vec<Weekday>, pub from: Time, pub to: Time }
pub enum Qos { High, Normal, Low }                // Ord: High first; default Normal
pub enum Counting { PerMember, Shared }

pub struct PolicySet { pub policies: Vec<Policy>, pub group_members: foldhash::HashMap<i64, Vec<i64>>,
                       pub published: foldhash::HashMap<i64, i64> }      // model_id -> provider_id
pub fn validate(p: &Policy, model_provider: &HashMap<i64, i64>) -> Result<(), GraphError>;
pub struct GraphError { pub block: Option<Uuid>, pub rule: GraphRule }

// gk-policy: engine
impl Engine { pub fn compile(set: &PolicySet) -> Compiled; }
impl Compiled {
    pub fn admit(&self, c: &Counters, user: i64, model: i64, now: Timestamp) -> Result<Permit, Denial>;
    pub fn check_open(&self, user: i64, model: i64, now: Timestamp) -> Result<(), Denial>; // count_tokens
    pub fn can_use(&self, user: i64, model: i64) -> bool;
    pub fn has_access(&self, user: i64, provider: i64) -> bool;              // to any model of it
    pub fn models(&self, user: i64) -> impl Iterator<Item = i64> + '_;
    pub fn describe(&self, c: &Counters, user: i64, now: Timestamp) -> impl Iterator<Item = ModelAccess<'_>>;   // one model at a time; borrows windows and names
    pub fn describe_model(&self, c: &Counters, user: i64, model: i64, now: Timestamp) -> impl Iterator<Item = PathAccess<'_>>;   // paths of one model; used by streamed listings (`api::pieces`)
    pub fn links(&self, user: i64, model: i64) -> impl Iterator<Item = Link> + use<>;   // one for each path, borrowing nothing: the access review describes one path at a time
    pub fn describe_link(&self, c: &Counters, of: (i64, i64, Link), now: Timestamp) -> Option<PathAccess<'_>>;   // user, model and one of their links
}
pub enum Denial { NoAccess, OutsideWindow { opens: Option<ZonedDateTime> }, Concurrency, Rate { retry_in: Duration } }

#[derive(Clone, Default)] pub struct Counters(Arc<Sharded>);  // 64 shards, locked in ascending order
pub struct Permit { /* class, Option<Counters>, path/assigned limits */ }  // finish records spend & frees slots; Drop frees slots
pub const CONCURRENCY_RETRY: Duration;            // the `retry-after` of a full concurrency limit
impl Permit { pub fn qos(&self) -> Qos; }
```

`Uuid` is `Copy`, so counter keys allocate nothing in `admit`.

```rust
// gatekeeper: catalog, balance
pub enum Api { Chat, Completions, Responses, Messages, Embeddings, Rerank }
pub struct Endpoint { pub id: i64, pub name: Box<str>, pub kind: Kind, pub urls: EndpointUrls,
    pub credential: Credential, pub apis: ApiSet,
    pub priority: i64, pub weight: u32, pub enabled: bool }      // no Debug; base_url() & url(EndpointRoute)
pub enum Credential { None, Shared(HeaderName, HeaderValue), PerUser(AuthStyle) }   // no Debug; section 8
pub struct Route { pub endpoint: Arc<Endpoint>, pub upstream_name: Box<str> }
pub struct Model { pub id: i64, pub provider_id: i64, pub public_name: Box<str>, pub display_name: Box<str>,
    pub description: Box<str>, pub provider: Box<str>, pub per_user_token: bool, pub prices: Prices,
    pub routes: Vec<Route> }
impl Catalog { pub fn by_name(&self, n: &str) -> Option<&Arc<Model>>; pub fn models(&self) -> impl Iterator<Item = &Arc<Model>>; }

pub struct Want<'a> { pub user: i64, pub model: &'a Model, pub api: Api,
    pub session: Option<SessionKey>, pub forced: Option<i64>, pub tried: &'a [i64],
    pub arrived: Instant }                    // decides which pins existed before the request
impl Balancer {
    pub fn pick(self: &Arc<Self>, w: &Want<'_>, now: Instant) -> Option<Pick>;  // stores/moves the pin
    pub fn report(&self, endpoint: i64, up: bool, now: Instant);
    pub fn health(&self, endpoint: i64, now: Instant) -> Health;
}
pub struct Pick { pub route: usize, pub was_pinned: bool, pub lease: Lease }   // Lease Drop: in_flight -= 1

// gatekeeper: usage
#[derive(Default, Clone, Copy)]
pub struct Usage { pub input_uncached: u64, pub cache_read: u64, pub cache_write: u64, pub output: u64 }
impl Prices { pub fn cost_nusd(&self, u: &Usage) -> i64; }
pub struct Completion { /* what one `usage` row is written from */ }
```

```rust
// gatekeeper: the one HTTP error type
#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    HostNotAllowed, OriginNotAllowed, CsrfRequired,
    ModelNotFound, Denied(Denial), UserTokenRequired { provider: Box<str> }, UnsupportedApi, UnsupportedEndpoint, NoEndpoint,
    InvalidRequest(&'static str), TooLarge, UnsupportedParameter(&'static str), PreviousResponseNotFound,
    InvalidInvite, JoinRateLimited, TooManyChanges, AdminKeyRequired, NotFound, NameTaken,
    InvalidPolicy(GraphError), PolicyChanged, LastAdminKey, UnsupportedKeyType,
    Internal(#[source] anyhow::Error),          // detail is logged, never rendered
}
pub enum Dialect { OpenAi, Anthropic }
impl ApiError { pub fn render(&self, d: Dialect) -> Response; }
impl IntoResponse for ApiError { /* OpenAi; management adds error.block_id */ }
```

`Denied(Denial::NoAccess)` renders exactly as `ModelNotFound`.

```rust
// gk-client (CLI and Tauri)
#[derive(Clone, Serialize, Deserialize)] pub struct Profile { /* spec fields */ }
pub struct Profiles; impl Profiles { pub fn open(dir: &Path) -> Result<Self, ClientError>;
    pub fn list(&self) -> &[Profile]; pub fn save(&mut self, p: Profile) -> Result<(), ClientError>;
    pub fn delete(&mut self, id: &str) -> Result<(), ClientError>; }
#[derive(Clone, Serialize)] #[serde(tag = "state", rename_all = "snake_case")]
pub enum TunnelState { Disconnected, Connecting, Connected,
    Reconnecting { attempt: u32, next_in_ms: u64 }, Failed { cause: Failure, reason: String } }
pub enum Failure { HostKeyChanged, LoginRejected, WrongServer, PortInUse, Other }   // snake_case; what the user acts on differently
pub struct Algorithms { pub kex: String, pub host_key: String, pub cipher: String }
pub fn load_key(p: &Profile, passphrase: Option<&str>) -> Result<Arc<PrivateKey>, ClientError>; // blocking
impl Tunnel {
    pub fn start(profile: Profile, key: Arc<PrivateKey>) -> Self;
    pub fn state(&self) -> watch::Receiver<TunnelState>;
    pub fn local_addr(&self) -> Option<SocketAddr>;      // tests bind port 0
    pub fn algorithms(&self) -> Option<Algorithms>;
    pub async fn stop(self);
}
pub struct NewProfile<'a> { pub dir: &'a Path, pub name: &'a str, pub key_name: &'a str,
    pub bind_addr: IpAddr, pub bind_port: u16 }
/// Creates and registers the key; the caller saves the returned profile.
pub async fn join(…) -> Result<Profile, ClientError>;     // section 9
// paths: gk_client::{profile::{Profile, Profiles, default_dir}, keys::load_key, tunnel::Tunnel, join::join}; Tunnel::start needs a Tokio runtime
```

**`ui/shared/src/api.ts`** mirrors `api/*.rs`. The seam card commits golden JSON in `ui/shared/fixtures/`. Rust tests serialise to it, and TS checks it with `satisfies`.

```ts
type ApiErrorBody = { error: { message: string; type: string; param: null; code: string; block_id?: string } }
type Me = /* section 9 */
type PathLimits = { policy: string; rpm: LimitUse|null; concurrency: LimitUse|null; open_now: boolean; opens_at: number|null;
                    qos: 'high'|'normal'|'low' }
type LimitUse = { limit: number; used: number }
type MyModel = { id: number; public_name: string; display_name: string; description: string; provider: string; paths: PathLimits[] }
type AuditEvent = { id: number; ts: number; severity: 'info'|'warning'; kind: string; user_id: number|null; username: string|null;
                    key_fingerprint: string|null; conn_id: number|null; ip: string|null; target: string|null;
                    detail: Record<string, unknown>; count: number; hash: string }
type AuditPage = { events: AuditEvent[]; next_before: number|null }
type SettingsUpdate, Settings, ServiceSettings = /* section 9 */
type AccessReview = { generated_at: number; users: { user_id: number; username: string; display_name: string; enabled: boolean;
                    groups: string[]; last_login: number|null;
                    keys: { name: string; fingerprint: string; is_admin: boolean; created_at: number; last_used_at: number|null; stale: boolean }[];
                    models: { public_name: string; provider: string; via: 'user'|'group'; policy: string; block_id: string;
                              rpm: number|null; concurrency: number|null; windows: string; qos: Qos; token_missing: boolean }[] }[] }
type UsageBucket = { ts: number; key: string|null; requests: number; tok_in: number; tok_cache_read: number;
                     tok_cache_write: number; tok_out: number; cost_nusd: number }
type User = { id: number; username: string; display_name: string; enabled: boolean; created_at: number; group_ids: number[] }
type UserKey = { id: number; name: string; fingerprint: string; is_admin: boolean; created_at: number; last_used_at: number|null }
type InviteCreated = { invite: string; expires_at: number }            // shown once
type Group = { id: number; name: string; user_ids: number[] }
type GroupUpdate = { name: string; add_user_ids: number[]; remove_user_ids: number[] } // PUT /admin/groups/{id}; POST keeps { name, user_ids }
type Endpoint = { id: number; provider_id: number; name: string; kind: Kind; base_url: string; has_api_key: boolean;
                  auth_style: 'bearer'|'x-api-key'|'none'; apis: Api[]; priority: number; weight: number; enabled: boolean;
                  health: 'healthy'|'unhealthy'; discovered: { upstream_name: string; last_seen: number }[] }
type Provider = { id: number; name: string; endpoints: Endpoint[] }     // section 8 adds the token fields
type Model = PriceFields & { id: number; provider_id: number; public_name: string; display_name: string; description: string;
               published: boolean; unpriced: boolean; endpoints: { endpoint_id: number; upstream_name: string }[] }
type Policy = /* exact serde shape of gk_policy::Policy */
```

---

# 3. Request lifecycle: streamed `POST /v1/chat/completions`

| # | Module | Action |
|---|---|---|
| 1 | `ssh.rs` | Channel stream wrapped in wire byte counters (`InspectReader`/`InspectWriter`), then `ZstdStream` for `gatekeeper-zstd:80` (at most 512 per key across its connections), served by hyper h1 (120 s idle close, cleanly ended); `Identity` inserted as an extension |
| 2 | `guard.rs` | Host, Origin |
| 3 | `proxy.rs` | Read the body up to `max_body_mib` (user, tenant and server memory budgets, incremental for unknown lengths; 64 MiB/s per-user byte bucket; 5 s first-byte and 256 KiB per 30 s progress), else 413 / 429 / 503 / 400 |
| 4 | `proxy/body.rs` | Validate the JSON body in one pass; extract `model`, `stream`, `stream_options` and the eight inspected fields (falling back to `IndexMap` on duplicate or escaped decided keys) |
| 5 | `proxy.rs` | Load `Snapshot` once. Unknown model or `!can_use` → 404. Missing per-user token → 403 (`Snapshot::user_token`). No route speaks the API → 400 |
| 6 | `gk-policy` | `admit` → `Permit` |
| 7 | `proxy/meter.rs` | Build `Meter`, which takes the `Permit`. From here every exit records |
| 8 | `proxy/session_key.rs`, `balance.rs` | `pick` → `Pick`; its `Lease` moves into `Meter` |
| 9 | `proxy/body.rs`, `headers.rs` | Render the body for this route's upstream name; filter headers; add the credential (`to_upstream`: the endpoint's key, or the user's token for `PerUser`) |
| 10 | `proxy/upstream.rs` | Send. Connect error or 502/503/504: wait 250 ms, retry once, `report(down)`, pick again with `tried`; at most 3 endpoints. The old lease drops on switch. 429/529 passes through if `was_pinned`, else tries another endpoint; the last such response is returned if none is left |
| 11 | `proxy/upstream.rs` | Headers received: `report(up)`. No failover after this point |
| 12 | `proxy/meter.rs` | `MeteredBody { upstream, meter }` forwards `Bytes` and feeds the parser. It frames events only when the usage event must be hidden |
| 13 | `Meter::drop` | See below |

**Guards**

| Guard | Owner | On drop |
|---|---|---|
| `Permit` | `Meter` | Frees the concurrency slot |
| `Lease` | `Meter` | `in_flight -= 1` |
| Upstream response | `MeteredBody` | Closes the upstream request |
| `Meter` | Handler until step 12, then `MeteredBody`, which `read_on` may keep after the client has left | Final or estimated usage → cost → a place in the usage queue (`proxy/records.rs`) |
| `ConnGuard` | Connection task | Removes the registry entry |

`Meter::drop` is the only completion path. Normal end, client abort, upstream error and handler cancellation all go through it.

**Client disconnect.** Local TCP closes, the client sends channel EOF, and hyper sees EOF mid-message (`hyper-1.13.1/src/proto/h1/conn.rs:496-509`). It then drops the handler or body; a body whose usage is still to come goes to the task `read_on` in `proxy/meter.rs` (limits: `docs/design.md`, step 3). `half_close` must stay `false`, its default (`server/conn/http1.rs:247`).

---

# 4. Hot files

| File | Reduction |
|---|---|
| Root `Cargo.toml`, `Cargo.lock` | The foundation card adds every Rust dependency. Only the desktop card adds one member line |
| `ui/package-lock.json` | The foundation card installs all npm dependencies |
| `gatekeeper/src/lib.rs` | The foundation card declares all modules except `web` |
| `router.rs` | One `.merge(x::routes())` per card |
| `error.rs`, `ui/shared/src/api.ts` | Written complete in the foundation card |
| `schema/base.sql`, `schema/service.sql` | Free to change until a release contains them; after that a schema change is a numbered migration run after them |
| `state.rs` | Step-specific state sits in `ProxyState`, owned by the proxy card |
| `store/*`, `api/*`, `cli/*` | One file per entity |

---

# 5. Dependency DAG

| Card | Content | Needs | Est. code / tests |
|---|---|---|---|
| **F** | Workspace, all deps, `gk-proto`, `document.rs`, `error.rs`, `db.rs`, schema, `state.rs` skeleton, `api.ts`, fixtures | – | 1,100 / 350 |
| **P** | `gk-policy` engine | F | 900 / 900 |
| **C** | `gk-client` | F | 800 / 250 |
| **S** | `ssh`, `accept`, `conns`, `guard`, `join`, user/key/invite stores, `init`/`serve`/`invite` | F | 1,100 / 300 |
| **X** | Proxy pure parts: `body`, `headers`, `session_key`, `sse`, `usage`, `balance` | F | 900 / 800 |
| **G** | `seal`, `catalog`, `discovery`, provider/model stores | F | 650 / 300 |
| **U** | `ui/shared` theme and components, web shell | F | 900 / 100 |
| **T** | Test harness, tunnel tests, CLI `join`/`connect` | C, S | 150 / 600 |
| **H** | Proxy pipeline, `meter`, `responses`, `/v1/models`, usage store | P, X, G, T | 800 / 800 |
| **A** | Management API, group/policy stores | P, G, T | 1,000 / 600 |
| **W** | User and admin pages | U | 2,600 / 300 |
| **E** | Policy editor | U | 1,900 / 400 |
| **D** | Desktop | C, U | 1,200 / 100 |
| **M** | `web.rs`, `build.rs`, Playwright | H, A, W, E | 200 / 350 |
| **R** | README | M, D | docs |

- **Parallel sets:** {P, C, S, X, G, U}, then {T, W, E, D} as inputs land, then {H, A}.
- **Longest chain:** F → C or S → T → H or A → M → R (6 cards).
- **Merged:** steps 3 and 4 pure code into X; steps 4 and 6 wiring into H, because both edit `meter` and `upstream`.
- **C and S** run in parallel against the pinned seams. Their shared behaviour is tested in T, so the harness exists once.

---

# 6. Spec check

## russh and ssh-key facts

| Item | Finding |
|---|---|
| `MLKEM1024NISTP384_SHA384` | Exists, needs `kex-mlkem-nistp`. `R:kex/mod.rs:292-294` |
| `EXTENSION_*` | All four exist. `R:kex/mod.rs:334-340` |
| `AES_256_GCM`, `compression::NONE` | Exist. `R:cipher/mod.rs:116`, `R:compression.rs:58` |
| `Algorithm::MlDsa87P384` | Exists, wire name `ssh-mldsa87-p384`. `K:algorithm.rs:125,180` |
| `Preferred` | Exactly the spec's fields: `kex, key, host_key_certificates, cipher, mac, compression`. `R:negotiation.rs:75-103` |
| Trimmed features | All five names exist in russh's `Cargo.toml`. Compilation not tried |
| `Config` (server and client) | `#[non_exhaustive]`: start from `default()` and assign fields. `R:server/mod.rs:65`, `R:client/mod.rs:3470` |
| Offered key | `auth_publickey_offered(&mut self, user: &str, offer: PublicKeyOffer<'_>)`; `auth_publickey(.., key: VerifiedPublicKey<'_>)`. Both have `.public_key` and `.algorithm`. `R:server/mod.rs:224-250,310,328` |
| Certificates | Separate callback, rejects by default. `R:server/mod.rs:374-380` |
| `ChannelOpenHandle` | `accept(self)` and `reject(self, reason)` are async. Dropping it rejects as `AdministrativelyProhibited`, so only `channel_open_direct_tcpip` needs overriding. `R:lib_inner.rs:603-625` |
| `check_server_key` | Takes `&PublicKeyOrCertificate`; variants `PublicKey { key, hash_alg }` and `Certificate`. `R:client/mod.rs:3577`, `R:cert.rs:12-18` |
| `PrivateKey::random` | `R: CryptoRng + ?Sized`; russh itself passes `&mut rand::rng()` with rand 0.10. `K:private.rs:646`, `R:server/encrypted.rs:240` |
| `kex_done` | **Client handler only.** `names: &Names`, with public `kex`, `key`, `client_cipher`, `server_cipher`. `R:client/mod.rs:3644`, `R:negotiation.rs:40-60` |
| `server::Handle::disconnect` | Exists, but only queues a message. `R:server/session.rs:468-482` |

## Problems that need a different implementation

**B1. `handle.disconnect` cannot guarantee "drops within 1 s".**
- The message is not read while a key exchange runs or any channel has unsent data (`R:server/session.rs:692,813`).
- After disconnecting, the session waits for the client to close. With `inactivity_timeout: None` that wait has no limit (`:867-889`, `R:lib_inner.rs:555-562`).
- **Resolution:** the registry holds a `CancellationToken`. The connection task tries `disconnect` for at most 500 ms, then drops the session future.

**B2. `run_stream` cannot be dropped to end a session.**
- It spawns the session and keeps a join handle (`R:server/mod.rs:1189-1191`). A Tokio join handle detaches when dropped.
- **Resolution:** use its public sibling `start_stream`. "Dropping the future drops the stream and ends the session" (`:1194`).

**B3. The 20 s limit must also cover `start_stream`.** With no inactivity timeout, reading the client's SSH id has none either (`R:server/mod.rs:1253-1257`).

**B4. `join` bypasses the pre-auth limits.**
- Any key authenticates as `join`, so counting such a connection as authenticated gives anonymous clients unlimited idle connections.
- **Resolution:** join-only connections keep their pre-auth permit and the 20 s deadline until they close.

**B5. A dropped connection during login looks like a rejection.**
- russh returns `AuthResult::Failure` with empty `remaining_methods` when the session dies (`R:client/mod.rs:489-494`). The client would then stop with `Failed`.
- **Resolution:** empty `remaining_methods` means reconnect. A real rejection still lists `publickey` (`R:server/encrypted.rs:1372-1383`).

**B6. Disable can race with login.** Commit first, then close connections. In `auth_succeeded`, register and then re-read the key row.

**B7. Hiding the usage event conflicts with "bytes are forwarded as they arrive".** Buffer to event boundaries only for streamed chat and completions where GateKeeper added `include_usage`, and for streams of global models. Hold non-streamed 200 answers of global models up to 1 MiB until complete, passing leading whitespace through. Forward events and answers above 1 MiB raw. Everything else stays a plain tee.

**B8. `build.rs` requiring `ui/web/dist` breaks steps 1-7.** Add `build.rs`, `web.rs` and `rust-embed` only in card M.

## Contradictions and gaps

| # | Issue | Conservative resolution |
|---|---|---|
| G1 | `raw_value` changes how `serde_json::Value` parses: an object with the `$serde_json::private::RawValue` key (at any position when serde removes earlier keys via `flatten` or `tag`) is parsed again with a fresh recursion limit and can smuggle policy-decided fields into a Rust upstream | Never parse client data into `Value`; use typed structs or `RawValue`, and refuse any request object with a key that decodes to `$serde_json::private::RawValue` (plain or escaped, at any position, anywhere in the body) |
| G2 | "gk-client never parses HTTP" (spec, `AGENTS.md`), but join needs a status and JSON body | hyper's client in `join.rs` only. The rule covers tunnel traffic only |
| G3 | The guard applies to every route, but the join channel's host is `join` | The client sends `Host: localhost` |
| G4 | `/v1/models` needs `created`; the schema has no such column | Return `0` |
| G5 | Model names may contain `/` (`<provider>/<name>`) | Route `/v1/models/{*id}` |
| G6 | "Model block has exactly one parent" vs "unlinked blocks are saved" | At most one parent |
| G7 | A linked model block under an `all_models` provider gives two paths | One path, through the model block |
| G10 | Estimating usage for upstream error replies would charge for failures | Estimate only for 2xx, or when the client aborts after the request was sent. Other failures cost 0 |
| G11 | No status defined for a client abort | Row with status 499 and `client_closed` (not if the answer ended within the time it was read on) |
| G12 | `previous_response_id` forces an endpoint that may be down or not serve the model | 503 `no_endpoint_available`; 400 `previous_response_not_found` |
| G13 | Whether a session's first request counts as pinned on 429 is undefined | Pinned only if the pin was set by a request that arrived earlier |
| G14 | Session key 4 breaks if a client moves `cache_control` between turns `[INFERENCE]` | Hash role and text parts only |
| G16 | Deleting a user could remove the last admin key | Same 409 `last_admin_key` |
| G17 | OpenAI `type` values are not listed | 400/403/404/413 `invalid_request_error`, 429 `rate_limit_error`, 5xx `server_error` |
| G18 | Codes missing for CSRF, not found, duplicate name, join limit, internal | `csrf_header_required`, `not_found`, `name_taken`, `join_rate_limited`, `internal_error` |
| G19 | The step 2 test disables a user, but that API is step 7 | Test through the lib: `store::users::update` plus `conns.close_user` |
| G20 | Client keepalive 15 s with `keepalive_max` 2 fails on the third tick, about 45 s (`R:client/mod.rs:1557-1558`) | Keep it. The manual "20 s offline" check may show an uninterrupted connection instead of a reconnect |
| G21 | Desktop needs clipboard and browser opening, but only two plugins are listed | Add the official Tauri opener and clipboard-manager plugins |
| G22 | Passphrase prompt has no crate | `rpassword`; read one stdin line when there is no terminal |
| G23 | Needed crates are not in the version table | `parking_lot`, `uuid`, plus G21 and G22 |
| G24 | Containers may lack a timezone database | Enable jiff's `tzdb-bundle-always` |
| G25 | `gatekeeper invite` writes from a second process | Set SQLite `busy_timeout` |
| G26 | The API-key AAD is the endpoint id, unknown before insert | Insert, then seal and update in the same transaction |
| G27 | `.gitignore` covers `ui/web/test-results`, but tests live in `ui/e2e` | Point Playwright's output there |

## Risks

- **Coverage:** there is none yet. P and X carry the riskiest logic and are pure, so table tests come with the code. B1-B6 need tests in T, including a client that stalls a channel window and is then disabled.
- **Memory:** a 64 MiB body is held raw and re-rendered per attempt. Render lazily, and drop the previous render before failover.
- **Seam drift:** C, S, X, G and U build against section 2 at the same time. A signature change goes through Main.
- **Order:** F must land complete. A late dependency or error variant reopens the hot files.

PATH: bolt-on

---

# 7. Amendments: prices, queue

This section applies where it differs from sections 1-6. Monthly limits on cost and tokens, and one set of prices per model, came later: section 9.

## Prices

A model has one set of prices, whichever endpoint serves it: `model.price_*`, `catalog::Model.prices`. A request is priced with the model it was admitted with, so a later price change does not touch it. There is no separate price table.

```rust
// gatekeeper/src/prices.rs: the only place that knows NULL vs 0 and the cost formula
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Prices { pub input: Option<i64>, pub cache_read: Option<i64>,
                    pub cache_write: Option<i64>, pub output: Option<i64> }   // micro-USD per 1M
impl Prices {
    pub const fn unpriced(&self) -> bool;          // input or output is None
    pub fn cost_nusd(&self, u: &Usage) -> i64;     // None counts as 0; i128 inside, saturates to i64
}

// gatekeeper/src/store/prices.rs
pub struct PriceRow { pub model_id: i64, pub prices: Prices }
pub fn put(t: &Transaction<'_>, now: Timestamp, actor: Actor<'_>, rows: &[PriceRow]) -> Result<(), ApiError>;   // all or nothing

// gatekeeper/src/error.rs: 400 `invalid_price`
InvalidPrice { model_id: i64 }
```

`PUT /admin/prices` runs `store::prices::put` in one write transaction, then `state.reload()`, then answers all models. Recorded costs are never recalculated.

| # | Issue | Resolution |
|---|---|---|
| P1 | "Publishing a model asks for its prices in the same form" suggests a second way to write prices | `/admin/prices` is the only price writer. The form creates the model unpublished, puts its prices, then publishes. A failure midway leaves it unpublished |
| P3 | A non-integer price must name its row, but typed `i64` parsing fails before the row is known | Read each price as `Option<serde_json::Number>`, then validate per row |
| P4 | A missing price key would silently become `null` and clear the price | All four keys are required; a missing one is 400 `invalid_request` |
| P5 | Unknown or repeated models in one `PUT` are undefined | 400 `invalid_price` naming the row; nothing is applied |
| P8 | Embeddings and rerank have no output tokens, but an empty output price still flags them | Follow the spec; the page hints to enter `0` |

## Queue

The queue is part of the balancer, because both decide which endpoint a request gets, under the provider's shard lock.

```rust
// gatekeeper/src/catalog.rs: Endpoint gains
pub max_running: Option<NonZeroU32>

// gatekeeper/src/proxy/balance.rs: replaces `pick` of section 2
pub enum NoSlot { NoEndpoint, Busy }               // 503 no_endpoint_available, 429 endpoint_busy
impl Balancer {
    /// Waits for a slot by class of the tenant, turns between tenants, priority class, then arrival (section 9). Dropping the future leaves the queue.
    pub async fn acquire(self: &Arc<Self>, w: &Want<'_>, qos: Qos, deadline: Instant) -> Result<Pick, NoSlot>;
    /// Never waits: `count_tokens` (takes no slot) and the retry after 429/529.
    pub fn try_pick(self: &Arc<Self>, w: &Want<'_>, slot: bool) -> Result<Pick, NoSlot>;
    pub fn load(&self, endpoint: i64) -> Load;     // running, health
    pub fn waiting(&self, provider: i64) -> usize;
    /// Just before a new snapshot is swapped in, because unknown endpoints are refused. A raised limit
    /// or a removed endpoint wakes or fails waiting requests.
    pub fn refresh(&self, catalog: &Catalog);
}
```

- `Lease::drop` hands the slot to the first waiting request that can use the endpoint. If that request is gone, its lease drops and the next one gets it, so no slot is lost.
- The handler computes one deadline (30 s) and passes it to every `acquire` of the request. `queued_ms` is the summed waiting time.
- In lifecycle step 8, `acquire` replaces `pick`. The `Permit` is taken before and held while waiting.

## Audit log

```rust
// gatekeeper/src/audit.rs: event types, canonical JSON, hash chain, flood control
pub struct Event<'a> { pub kind: Kind, pub severity: Severity, pub actor: Actor<'a>, pub target: Option<Cow<'a, str>>,
                       pub detail: serde_json::Map<String, serde_json::Value> }   // built by the server, never parsed client data
#[derive(Clone, Default)]
pub struct Actor<'a> { pub user_id: Option<i64>, pub username: Option<&'a str>, pub key_fingerprint: Option<&'a str>,
                       pub conn_id: Option<u64>, pub ip: Option<IpAddr> }          // From<&Identity>
/// Inside the caller's transaction: a change and its entry commit together or not at all.
pub fn append(t: &Transaction<'_>, now: Timestamp, e: &Event<'_>) -> rusqlite::Result<i64>;
pub fn verify(c: &Connection) -> rusqlite::Result<Result<u64, Broken>>;            // entries checked | the first broken entry, or an anchor without its purge entry
pub const REASON: &str = "reason";                                                 // key flood control groups refusals by
pub struct Record { /* one row; its JSON is exactly what the hash covers */ }      // COLUMNS, from_row
impl Audit {                                                                       // in AppState
    pub fn new(db: Arc<Db>) -> Self;
    /// Everything that is not a change: returns at once, coalesces repeats, writes through the writer thread.
    pub fn note(&self, e: &Event<'_>);
    pub fn write_due(&self);                                                       // every few seconds: counts whose 60 s are over
    pub fn flush(&self);                                                           // all open counts, at shutdown before Db::close
}
```

`target` is the attempted username (`login.refused`), the username (`login.burst` by username), the invited user (`invite.*`; of a seat code the username that was asked for, none when it is created), the changed object's name (`admin.changed`; a key as `<username>/<key name>`, an endpoint as `<provider>/<endpoint>`, a price as the model's name, a seat code as its id), a user token as `<username>/<provider>` (`token.changed`) or the requested model (`access.refused`), else `null`. Keys of `detail`:

| Kind | `detail` |
|---|---|
| `login.accepted` | `client_version`, `is_admin`, `new_ip` |
| `login.refused` | `reason`: `unknown_key`, `wrong_user`, `user_disabled`, `too_many_connections`; the offered key is in `key_fingerprint` |
| `login.burst` | `by`: `ip`, `username`; `attempts` |
| `login.preauth_dropped` | `reason`: `timeout`, `ip_limit`, `total_limit` |
| `connection.closed` | `reason`: `client`, `keepalive`, `disabled`, `key_removed`, `shutdown`; `duration_ms`, wire `bytes_in`, `bytes_out` as seen by the server |
| `tunnel.refused` | `channel`, `host?`, `port?` |
| `invite.created` | `is_admin`; of a seat code also `seat_invite` (its id), `seats`, `expires_at`, `access_ends_at`, `groups`; the actor is the creator, none for the command line |
| `invite.used` | `is_admin`; of a seat code also `seat_invite` and `created_by`; the joining key is in `key_fingerprint` |
| `invite.refused` | `reason`: `unknown`, `used`, `expired`, `user_disabled`, `rate_limited`; `is_admin?`; of a seat code also `seat_invite` and `created_by`; more reasons in section 9 |
| `guard.blocked` | `reason`: `host`, `origin`, `csrf`; `value?` |
| `admin.denied` | `method`, `path` |
| `admin.changed` | `object`: `user`, `key`, `group`, `provider`, `endpoint`, `model`, `price`, `policy`, `setting`, `seat_invite`; `old`, `new` with changed fields only; `old: null` created, `new: null` deleted; an API key only as `new.api_key: "changed"`; a group membership change writes only `members_added` and `members_removed` in `new` (creation and deletion keep `members`); an endpoint write on a new host adds `user_tokens`: `deleted` or `sent to a new host` (severity warning) |
| `token.changed` | `object`: `token`; set `old: null, new: {token: "set"}`, replaced `old: {}, new: {token: "changed"}`, removed `old: {token: "set"}, new: null`; written by `store::Change` with its `kind` |
| `access.refused` | `reason`: `unknown_model`, `not_allowed`, `outside_window`, `rate`, `streams`, `endpoint_busy`, `no_token` |
| `audit.purged` | `entries`, `from`, `to` (ms), `anchor` (id of the last removed entry) |
| any refusal merged by flood control | only `reason` and `since` (ms); no target or connection id. `reason` is `too_many_sources` when sources beyond the bound share one count |

- In the access review, `windows` is text: `always`, or like `mon-fri 22:00-06:00; sat, sun 00:00-00:00 UTC`.
- Every mutating store function takes the `Actor` and appends its entry itself, so no caller can forget it.
- `gatekeeper/src/export.rs` follows `audit_event` and `usage` by id; `gatekeeper/src/retention.rs` purges both daily, reading the periods from `gatekeeper/src/store/settings.rs` at each run. An entry not yet exported is not purged while the export is on.
- `gatekeeper/src/store/settings.rs` owns all settings; `public_address(conn, config)` gives the effective address from the service's database. The service's `reload` puts it into force for the invites of all realms (`Shared::public_address`); the command line reads it itself.
- `gatekeeper/src/store/audit.rs` holds the filtered page query, `gatekeeper/src/api/{audit,access_review}.rs` the routes.

## JSON types

```ts
type Qos = 'high' | 'normal' | 'low'
type PriceFields = { price_in: number|null; price_cache_read: number|null;
                     price_cache_write: number|null; price_out: number|null }
type PriceUpdate = PriceFields & { model_id: number }                            // PUT takes PriceUpdate[], answers Model[]
type ModelEndpoint = { endpoint_id: number; upstream_name: string }              // Model gains PriceFields and unpriced: boolean
// Endpoint gains:  max_running: number|null; running: number
// Provider gains:  waiting: number
// UsageBucket gains: queued_ms: number (sum)
// ApiErrorBody.error gains: model_id?: number
```

---

# 8. Amendment: per-user provider tokens

Decision text: `docs/design.md` steps 2 (Per-user tokens, New host), 3 (headers, discovery, `/v1/models`, errors), 7, 8, 12 and 13. Where this section differs from sections 1-7, this section applies.

```rust
// gatekeeper/src/schema/base.sql: provider.per_user_token, provider.tokens_on_new_host, table user_token (AUTOINCREMENT)

// gatekeeper/src/seal.rs
pub enum Owner { Endpoint(i64), UserToken { user_id: i64, provider_id: i64 } }
// associated data: Endpoint = the 8 bytes of the id (as before); UserToken = b"user-token" ++ user_id.to_be_bytes() ++ provider_id.to_be_bytes()
impl Cipher { pub fn seal(&self, owner: Owner, plain: &str) -> anyhow::Result<String>; pub fn open(&self, owner: Owner, sealed: &str) -> anyhow::Result<String>; }

// gatekeeper/src/store/secret.rs: the one rule for API keys and tokens
pub(super) fn valid(text: &str) -> Result<&str, ApiError>;   // trimmed, not empty, ≤ 8,192 bytes, valid header value

// gatekeeper/src/store/providers.rs
#[serde(rename_all = "snake_case")] pub enum OnNewHost { Delete, Keep }      // stored by name
// Provider gains: per_user_token: bool, tokens_on_new_host: Option<OnNewHost>
#[derive(Serialize)] pub struct TokenOptions { pub per_user_token: bool, pub tokens_on_new_host: Option<OnNewHost> }
pub fn set_token_options(t: &Transaction<'_>, now: Timestamp, actor: Actor<'_>, id: i64,
                         options: TokenOptions) -> Result<(), ApiError>;
fn origin(url: &str) -> Option<impl Eq + use<>>;   // shared by the same-origin key rule and the new-host rule in `write_endpoint`

// gatekeeper/src/store/user_tokens.rs
pub struct StoredToken { pub provider_id: i64, pub provider: String, pub set_at: Option<i64> }
pub fn list(c: &Connection, cipher: &Cipher, user_id: i64) -> Result<Vec<StoredToken>, ApiError>;
pub struct NewToken<'a> { pub user_id: i64, pub provider_id: i64, pub token: &'a str }   // no Debug
pub fn set(t: &Transaction<'_>, now: Timestamp, actor: Actor<'_>, cipher: &Cipher,
           new: &NewToken<'_>) -> Result<(), ApiError>;   // DELETE + INSERT, never an upsert
pub fn remove(t: &Transaction<'_>, now: Timestamp, actor: Actor<'_>, user_id: i64, provider_id: i64) -> Result<(), ApiError>;
pub fn all(c: &Connection, cipher: &Cipher) -> rusqlite::Result<HashMap<(i64, i64), Arc<UserToken>>>;   // for Snapshot::read

// gatekeeper/src/store.rs: Change gains `kind: Kind` (default AdminChanged); one appender for admin.changed and token.changed
// gatekeeper/src/audit.rs: Kind::TokenChanged = "token.changed", not a refusal

// gatekeeper/src/catalog.rs: owns the credential kinds; `credential(style, key)` moves here from proxy/headers.rs
pub enum Credential { None, Shared(HeaderName, HeaderValue), PerUser(AuthStyle) }
pub struct UserToken { pub id: i64, /* sensitive header values for bearer and x-api-key */ }   // no Debug
impl UserToken { pub fn header(&self, style: AuthStyle) -> Option<(HeaderName, HeaderValue)>; }
// Snapshot endpoints of a provider with the switch on carry PerUser(auth_style) and never open the shared key;
// discovery and Test keep Shared for every provider.

// gatekeeper/src/proxy/headers.rs: the only place that puts a credential on a request
pub fn to_upstream(client: &HeaderMap, endpoint: &Endpoint, token: Option<&UserToken>) -> HeaderMap;
// Shared → the endpoint's key; PerUser + token → the token; PerUser without token, None → no credential
// proxy::find_model returns (model, token); relay keeps the Arc<UserToken>, because it drops the snapshot before sending; upstream::Outgoing borrows it.

// gatekeeper/src/api/commit.rs
pub trait Right { fn check(t: &Transaction<'_>, id: &Identity) -> Result<(), ApiError>; }
pub struct Admin; pub struct Own;          // Admin: the key exists, is an admin key and its user is enabled, else AdminKeyRequired; Own: key exists, user enabled, else NotFound
pub struct Commit<R: Right = Admin> { .. } // every existing handler stays admin; only /me handlers say Commit<Own>
// The layer on me::routes() holds Attempts<i64> (20 per user and minute, non-GET); AppState gains user_lists

// gatekeeper/src/discovery.rs: request and list take the user token (Option<&UserToken>) and the timeout
// (discovery: None, 30 s; lists and Check: the token, 5 s); list also reports whether the answer was complete.

// gatekeeper/src/discovery/user_lists.rs
pub struct UserLists { /* moka::sync::Cache<(token_id, endpoint_id), _>, 5 min, weighed by its real size, 64 MiB; one permit per key for the running fetch */ }
pub enum Outcome { Accepted, Refused, Unknown }       // snake_case
pub async fn check(state: &Arc<AppState>, live: &Snapshot, user: i64, provider_id: i64) -> Result<Outcome, ApiError>;   // ≤ 8 at once, 5 s each; NotFound without a usable token
// every fetch with a user's token, Test and Discover takes a permit of AppState.lists_at_once and Shared.lists_at_once (16 per realm, 32 in all) via discovery::place
pub async fn shown<'a>(state: &Arc<AppState>, live: &'a Snapshot, user: i64) -> Shown<'a>;   // waits at most 5 s in total; a request already sent goes on and is kept for the next answer, one still waiting is not sent
pub struct Shown<'a> { .. }
impl Shown { pub fn shows(&self, m: &Model) -> bool; }   // the one rule for /v1/models, /me/models and the skill (the last two through api::shown_models)

// gatekeeper/src/error.rs
UserTokenRequired { provider: Box<str> }   // 403 user_token_required, Anthropic permission_error
TooManyChanges                             // 429 too_many_changes, retry-after: 60
```

- `api/tokens.rs` serves `/me/tokens…` and `/admin/users/{id}/tokens…` over one set of functions; the user id comes from `Identity` under `/me` and from the path under `/admin`. `TokenInput` has no `Debug`.
- Requests, `GET /v1/models/{id}`, the access review and `tokens_missing` use only the synchronous `Snapshot::user_token`; only `Shown` looks at per-token lists.
- The new field `AppState.user_lists` adds the edge state → discovery beside the existing discovery → state, the same kind as state ↔ proxy.

```ts
// Provider gains:  per_user_token: boolean; tokens_on_new_host: 'delete' | 'keep' | null;
//                  tokens_missing: { user_id: number; username: string }[]
type ProviderInput = Pick<Provider, 'name' | 'per_user_token' | 'tokens_on_new_host'>    // all required
type ProviderToken = { provider_id: number; provider: string; has_access: boolean; set_at: number | null }
type TokenInput = { token: string }
type TokenCheck = { outcome: 'accepted' | 'refused' | 'unknown' }
// AccessReview model rows gain: token_missing: boolean
```

| Route | Answer |
|---|---|
| `GET /me/tokens`, `GET /admin/users/{id}/tokens` | `ProviderToken[]` by provider name; providers with the switch on; for `/me` only those with `has_access` or a stored token |
| `PUT …/tokens/{provider_id}` with `TokenInput` | the `ProviderToken`; 404 for an unknown user or provider, a switch that is off, and for `/me` a provider without access |
| `DELETE …/tokens/{provider_id}` | 204; 404 without a stored token |
| `POST …/tokens/{provider_id}/check` | `TokenCheck`; 404 without a usable token |

---

# 9. Amendment: tenants, global providers, monthly limits

Decision text: `docs/design.md` step 15 and what it changed in steps 2-12. Where this section differs from sections 1-8, this section applies.

**Shape.** One `AppState` per **realm** (the service, or one tenant), all on the same base schema, over one `Shared`. Every store function and route works on a realm without knowing which. Global providers are **mirrored** into the tenant's `provider` and `model` rows (`service_id`), so policies, counters, usage and the access review keep the tenant's own ids; mirrors are never deleted. One `Balancer` per owner of endpoints: each tenant's and the service's. All limits, those of assignments too, are counted in the tenant's sharded `gk_policy::Counters`, locking involved shards in ascending order. Changes of a service admin inside a tenant pass a gate (`Shared::rights`): when the change's turn at the tenant's writer has come, the gate is taken for reading, the key is checked in `service.db`, and the gate is held until the commit; every change in the service realm holds it for writing. Lock order: a tenant's writer, then the gate; so no change of the service waits for a tenant's writer while it holds the gate. No per-endpoint prices.

## Data flow

**Start.** 
1. Open `service.db` and load the service's snapshot and assignments.
2. Finish interrupted deletions.
3. For each tenant: open the database, restore the counters, `reload`.
4. Start the listener and the shared loops.

**Login.**
1. `login::parse(user)` gives `join`, `service/<name>` or `<slug>/<name>`.
2. The realm is looked up in `Tenants`.
3. `keys::owner` runs on that realm's database.
4. `conns.register(max)`.
5. The key row and the tenant's standing are read again.
6. The connection serves that realm's `router`.

**A service admin in a tenant.**
1. `/gatekeeper/api/service/tenants/{slug}/admin/{*path}` on the service router.
2. Look up the tenant; the first visit of this connection writes `admin.opened` to the tenant's log.
3. Build a **new** request (method, headers, body, `Identity`) for `/gatekeeper/api/admin/{path}` and `oneshot` the tenant's router.
4. A new request is required. axum appends outer path parameters to inner ones, which would break `Ids<i64>`. An outer `nest` would also change the audited path.

**A change.** Gate, check the key, change, commit, cut, `reload`, answer; callers waiting while a reload runs share one follow-up read of that realm. A change in the service realm then reloads the service snapshot, refreshes the global balancer, swaps, and reloads the tenants (8 at once).

**A request to a global model.**
1. `find_model` on the tenant's snapshot.
2. 503 if the ledger is not writable.
3. `admit(.., Some(&assigned))`: policy and assignment in one step.
4. `shared.balancer.acquire`.
5. Send with the unrestricted client.
6. `Meter::drop`: `Permit::finish` records monthly spend and frees the running slots atomically under the same sorted shard locks, then `ledger.add` and queue the usage row.

**Join.** Preview on one join-only connection, join on a second one. Such a connection lives 20 s, too short for typing a name.

## State and realms

```rust
// realm.rs
#[derive(Clone, Copy, PartialEq, Eq, Hash)] pub enum Realm { Service, Tenant(i64) }
pub struct Standing { pub slug: Arc<str>, pub name: Arc<str>, pub suspended: bool, pub ends_at: Option<i64>, // unix ms
    pub max_users: Option<u32>, pub max_connections: Option<u32>, pub max_providers: Option<u32>, // 0 is allowed
    pub public_only: bool }

// state.rs
pub struct Shared {
    pub config: Config, pub host_fingerprint: Fingerprint, pub zone: TimeZone,
    pub public_address: ArcSwap<PublicAddress>,       // service setting, else the config's
    pub upstream: Upstreams,                          // section "Public addresses"
    pub reports: Arc<Semaphore>,                      // 8 in all; per tenant 4 as today
    pub limit_checks: Arc<Semaphore>,                 // 8 in all; per tenant 4 (monthly limits and /me/budgets/events)
    pub lists_at_once: Arc<Semaphore>,                // 32 in all; per tenant 16 (user lists, Test, Discover)
    pub upload_memory: Arc<Semaphore>,                // request bodies, in KiB; per tenant half
    pub service_db: Arc<Db>,
    pub rights: Arc<tokio::sync::RwLock<()>>,              // the gate, see Shape
    pub globals: ArcSwap<Globals>, pub balancer: Arc<Balancer>,   // endpoints of the service
    pub ledger: Ledger, pub conn_ids: Arc<AtomicU64>,
    pub read_ons: ReadOns,                            // answers read on for their usage (`docs/design.md`, step 3)
}
pub struct Globals { pub models: HashMap<i64, Arc<Model>>,        // published, by service model id
                     pub assignments: HashMap<i64, Vec<Arc<Assignment>>> }  // by tenant
pub struct AppState { pub shared: Arc<Shared>, pub realm: Realm, pub standing: ArcSwap<Standing>,
    /* db, audit, conns, reports, limit_checks, lists_at_once, user_lists, cipher, counters, balancer, proxy, live, reload: as today, per realm;
       joins: Arc<Semaphore>, 32 per realm and no limit for all */
    // `Snapshot` gains warn_percent: u8, the tenant's setting
    tenants: OnceLock<Weak<Tenants>> }                // set only for the service: whom its reload reloads

// tenants.rs
pub struct Served { pub state: Arc<AppState>, pub router: Router }
pub struct Tenants { pub service: Arc<Served>, /* ArcSwap<Realms>: those served by slug, and the deleted ones that are still closing; change lock, TaskTracker, stop */ }
impl Tenants { pub fn new(service: Served, tenants: impl IntoIterator<Item = Served>) -> Arc<Self>;
    pub fn get(&self, slug: &str) -> Option<Arc<Served>>; pub fn realms(&self) -> Vec<Arc<AppState>>;
    pub async fn turn(&self) -> OwnedMutexGuard<()>;   // held from before the commit of a tenant's change until it is in force
    pub async fn open(&self, tenant: &Tenant) -> anyhow::Result<()>; pub fn apply(&self, tenant: &Tenant);
    pub fn close_ended(&self, now: Timestamp); pub fn close(self: &Arc<Self>, id: i64) -> JoinHandle<()>; }
// open, apply and close are the step of `Commit::run_and`: after the commit, before the reload of the service, which may fail

// ssh/identity.rs: Identity gains `realm: Realm`; for a service admin `username` is "service/<name>"
// Actor::from(&Identity): user_id is None for a service admin, in every log
// conns.rs: one `Conns` per realm, all with Shared.conn_ids
pub fn register(self: &Arc<Self>, who: Holder, max: Option<u32>) -> Result<ConnGuard, Full>; // Full::{Key, Tenant}
pub struct Holder { pub user_id: i64, pub key_id: i64, pub ends_at: Option<Timestamp> }
pub fn close_all(&self);  pub fn close_ended(&self, now: Timestamp);  pub fn set_end(&self, user: i64, ends_at: Option<Timestamp>);  pub fn first_visit(&self, conn_id: u64, tenant: i64) -> bool;

// seal.rs: associated data = b"service" or b"tenant" ++ id (big-endian i64), then today's bytes
impl MasterKey { pub fn load(path: &Path) -> anyhow::Result<Self>; pub fn cipher(&self, realm: Realm) -> Cipher; }
// files.rs; `server` re-exports these, for whoever starts a server from code
pub struct FirstTenant<'a> { pub slug: &'a str, pub name: &'a str }
pub fn create(config: &Config, first: &FirstTenant<'_>) -> anyhow::Result<()>;
// server.rs
impl Running { pub fn tenants(&self) -> &Arc<Tenants>; }
```

- **`Right::check`** takes `&Connection`.

## Policy engine

```rust
pub struct Monthly<T> { pub budget: T, pub tokens_in: T, pub tokens_out: T }  // one container for all three
pub type Spent = Monthly<u64>;                          // nano-USD, tokens, tokens
pub enum MonthlyKind { Budget, TokensIn, TokensOut }    // "budget" | "tokens_in" | "tokens_out"
pub enum Limit<N = NonZeroU32> { Unlimited, Max(N) }
// BlockSettings gains, required in JSON: budget (micro-USD), tokens_in, tokens_out: Option<Limit<NonZeroU64>>; compile turns the budget into nano-USD
pub struct Month { pub year: i16, pub month: i8 }       // text "2027-01"
pub struct Assigned { pub provider: i64, pub rpm: Option<NonZeroU32>, pub concurrency: Option<NonZeroU32>,
                      pub monthly: Monthly<Option<NonZeroU64>>, pub zone: TimeZone, pub warn_percent: u8 }
pub enum Counted { Block { block: Uuid, scope: Scope }, Assigned { provider: i64 } }   // the key
pub enum Scope { User(i64), Group(i64) }

pub fn admit(&self, c: &Counters, user: i64, model: i64, assigned: Option<&Assigned>, now: Timestamp) -> Result<Permit, Denial>;
impl Permit { pub fn finish(mut self, spent: Spent, warn_percent: u8) -> Vec<Crossed>;  // records spend & frees slots atomically; no allocation when nothing is crossed
              pub fn charges(&self) -> Monthly<Option<(Counted, Month)>>; }           // what tenant.db stores
pub struct Crossed { pub of: Counted, pub kind: MonthlyKind, pub used_up: bool, pub limit: u64, pub used: u64, pub month: Month }
impl Counters { pub fn restore(&self, of: Counted, month: Month, spent: Spent); }
Denial::Monthly { kind: MonthlyKind, resets: ZonedDateTime, by_assignment: bool }
// PathAccess gains monthly: Vec<MonthlyUse { of: Counted, kind, limit: u64, used: u64, month: Month, resets: ZonedDateTime }>
```

- **Take, under sorted shard locks:** first check everything (running, monthly, rpm; path and assignment), then count everything. `Use::count` splits into check and push, because today it does both.
- **Month:** a request counts in the month it was admitted. The entry keeps the label, its end follows from the present timezone; a zone change with the same label keeps the sum; a clock set back never resets it.
- **An assignment is always counted**, also without a limit, so a budget set later covers the whole month. Its key is the service's provider id, so withdrawing and assigning again resets nothing.

## Balancer

```rust
pub struct Want<'a> { pub tenant: i64, pub class: Qos, /* rest as today */ }
// shard key: model.pool(); pin key gains tenant; session pin cache lives outside shard locks
shards: ArcSwap<Routing>      // by_provider + by_endpoint -> Arc<ProviderShard> (one lock per provider)
struct Queue { lanes: BTreeMap<(Qos /*class*/, u64 /*served*/, i64 /*tenant*/), BTreeMap<Turn, Waiter>>, tenants: HashMap<i64, TenantMeta>, waiting: usize,
    sessions: HashMap<PinKey, Session> }   // of the waiting requests: a copy of each session's latest Pin
impl Balancer {
    pub fn report(&self, endpoint: i64, up: bool, now: Instant);   // connect errors: for all
    pub fn report_answer(&self, endpoint: i64, tenant: Option<i64>, up: bool, now: Instant);   // the tenant if the endpoint is global
    pub fn is_healthy(&self, model: &Model, tenant: i64) -> bool;   // `load` tells it for every tenant together
}
```

- `tenants[tenant].served` gets the next number at **every** slot taken, also one taken without waiting, and stays when the lane empties. Otherwise a tenant that re-enters with one request at a time would always be first and starve a backlog.
- **Health:** an endpoint has one for all and, while a tenant's last answers were 502, 503 or 504, one for that tenant, each with its own pause. It serves a tenant if both allow it. After a pause each tenant has one trial at a time. A good answer ends the first and that tenant's own. A tenant waits for its trial at an endpoint that the others keep full only when no other endpoint is usable, and, if the endpoint is unhealthy for all, only while another tenant has a trial there.
- **Limits:** 256 per provider and tenant; at 4,096 per provider only tenants with fewer than 16 waiting get in. `serve` scans once per event, not once per answer, and once more only when a moved pin concerns a request it has passed, so 200 × 256 waiters would mean a long scan under the lock.
- **Starvation:** none inside a class. A lower class can starve behind a higher one until its 30 s end in `endpoint_busy`, as with the priority class of requests today.

## Catalog and proxy

```rust
pub struct Route { pub endpoint: Arc<Endpoint>, pub upstream_name: Box<str> }
pub struct Model { /* as today */ pub prices: Prices, pub routes: Arc<[Route]>, pub global: Option<Global> }
pub struct Global { pub provider_id: i64, pub model_id: i64, pub assignment: Arc<Assignment> }   // service ids
// The catalog may be old: `Globals::in_force` gives each request the assignment, prices and endpoints that are in force.
impl Model { pub fn pool(&self) -> i64; }                       // provider id at the owner
pub struct EndpointKey { pub global: bool, pub id: i64 }        // in proxy::responses::Owner
```

- **`EndpointKey` is a security fix.** `relay` accepts a stored response when the endpoint *id* matches. Own endpoint 3 and service endpoint 3 would match, and a tenant admin's own endpoint can return any response id, including another tenant's.
- **`to_client`** passes only a short list of headers for global models. The others can show the shared account, its use or the upstream's address.
- **`upstream_error`** takes the text out of errors of global models (401 to 404, 429, 5xx, and errors at the top, under `response`, or in `choices[]` of a stream or a 200 answer up to 1 MiB) and keeps `type` and `code` if they are plain names.

## Public addresses

```rust
// public_ip.rs
pub fn is_public(ip: IpAddr) -> bool;
pub struct PublicOnly;  impl reqwest::dns::Resolve for PublicOnly { .. }  // at most 64 lookups at once for the server; blocking task holds the permit to its end
pub fn check_url(url: &Url) -> Result<(), NotPublic>;   // a literal address
pub struct NotPublic;   // the error, found again in the source chain by Test
// state.rs
pub struct Upstreams { any: ClientPool, public: ClientPool }   // 8 clients each: fewest running, first of several (32 idle/host; HTTP/2 2 MiB stream / 16 MiB conn)
impl AppState { pub fn client(&self, endpoint: &Endpoint, is_global: bool) -> Result<Client<'_>, NotPublic>; }
// `Client::answered` moves `Running` into the response's extensions, and `proxy/upstream.rs` the `Try` whose end takes the request body back; splitting a response (as `Meter::relay` does) must keep the extensions until the body drops.
```

Facts of reqwest 0.13.5: `ClientBuilder::dns_resolver` takes a `reqwest::dns::Resolve`, and the connector connects to exactly the addresses it returned; a literal IP in the URL **never reaches the resolver**; `connector_layer` cannot see the target.

- So `client()` calls `public_ip::check_url` for a literal, and the resolver filters names. Both request sites go through it: `proxy/upstream.rs` and `discovery.rs`.
- **Reuse after the switch:** `any` and `public` have separate client pools. The public one never opened a private connection, so nothing needs flushing. Running requests finish.
- **IPv4 refused:** 0/8, 10/8, 100.64/10, 127/8, 169.254/16, 172.16/12, 192.0.0/24, 192.0.2/24, 192.88.99/24, 192.168/16, 198.18/15, 198.51.100/24, 203.0.113/24, 224/3, and 168.63.129.16 (Azure's host service).
- **IPv6:** only 2000::/3, without 2001::/23, 2001:db8::/32, 2002::/16 (6to4) and 3fff::/20. IPv4-mapped and 64:ff9b::/96 are judged by the IPv4 address inside; 64:ff9b:1::/48 is refused.

## SQL

`schema/base.sql` = the schema of v0.2.0 with these changes. Both databases start with it. In `service.db` the group, policy, token and usage tables stay empty.

```sql
user:      + ends_at INTEGER                      -- NULL = no end
provider:  + service_id INTEGER UNIQUE            -- NULL = own;  name no longer UNIQUE
model:     + service_id INTEGER UNIQUE, + price_in, price_cache_read, price_cache_write, price_out;  public_name no longer UNIQUE
model_endpoint: - the four prices
usage:     + global INTEGER NOT NULL
CREATE UNIQUE INDEX provider_name ON provider (name) WHERE service_id IS NULL;
CREATE UNIQUE INDEX model_name ON model (public_name) WHERE service_id IS NULL;
CREATE TABLE monthly_use (block_id TEXT NOT NULL, scope TEXT NOT NULL, scope_id INTEGER NOT NULL, month TEXT NOT NULL,
  cost_nusd INTEGER NOT NULL, tokens_in INTEGER NOT NULL, tokens_out INTEGER NOT NULL,
  PRIMARY KEY (block_id, scope, scope_id, month)) STRICT, WITHOUT ROWID;     -- no foreign key: saving a policy re-inserts its blocks
CREATE TABLE seat_invite (id INTEGER PRIMARY KEY AUTOINCREMENT, code_hash BLOB NOT NULL UNIQUE, seats INTEGER NOT NULL,
  expires_at INTEGER NOT NULL, access_ends_at INTEGER, created_at INTEGER NOT NULL, created_by TEXT, closed_at INTEGER) STRICT;
CREATE TABLE seat_invite_group (invite_id INTEGER NOT NULL REFERENCES seat_invite (id) ON DELETE CASCADE,
  group_id INTEGER NOT NULL REFERENCES grp (id) ON DELETE CASCADE, PRIMARY KEY (invite_id, group_id)) STRICT, WITHOUT ROWID;
CREATE TABLE seat (id INTEGER PRIMARY KEY, invite_id INTEGER NOT NULL REFERENCES seat_invite (id) ON DELETE CASCADE,
  user_id INTEGER REFERENCES user (id) ON DELETE SET NULL, username TEXT NOT NULL, joined_at INTEGER NOT NULL) STRICT;
CREATE INDEX seat_invite_id ON seat (invite_id);
CREATE INDEX policy_block_policy ON policy_block (policy_id);
CREATE INDEX policy_edge_policy ON policy_edge (policy_id);
CREATE INDEX policy_edge_to ON policy_edge (to_block);
```

`schema/service.sql`, after the base:

```sql
CREATE TABLE tenant (id INTEGER PRIMARY KEY AUTOINCREMENT, slug TEXT NOT NULL, name TEXT NOT NULL, company TEXT NOT NULL,
  contact TEXT NOT NULL, email TEXT NOT NULL, note TEXT NOT NULL, created_at INTEGER NOT NULL, suspended INTEGER NOT NULL,
  ends_at INTEGER, deleted_at INTEGER, max_users INTEGER, max_connections INTEGER, max_providers INTEGER,
  public_only INTEGER NOT NULL) STRICT;                          -- a deleted row stays, contact fields emptied
CREATE UNIQUE INDEX tenant_slug ON tenant (slug) WHERE deleted_at IS NULL;
CREATE TABLE assignment (tenant_id INTEGER NOT NULL REFERENCES tenant (id), provider_id INTEGER NOT NULL REFERENCES provider (id) ON DELETE CASCADE,
  all_models INTEGER NOT NULL, rpm INTEGER, concurrency INTEGER, budget INTEGER, tokens_in INTEGER, tokens_out INTEGER, -- NULL = unlimited
  class TEXT NOT NULL, warn_percent INTEGER NOT NULL, PRIMARY KEY (tenant_id, provider_id)) STRICT, WITHOUT ROWID;
CREATE TABLE assignment_model (tenant_id INTEGER NOT NULL, provider_id INTEGER NOT NULL, model_id INTEGER NOT NULL REFERENCES model (id) ON DELETE CASCADE,
  PRIMARY KEY (tenant_id, model_id), FOREIGN KEY (tenant_id, provider_id) REFERENCES assignment ON DELETE CASCADE) STRICT, WITHOUT ROWID;
CREATE TABLE ledger (tenant_id INTEGER NOT NULL, day TEXT NOT NULL, provider_id INTEGER NOT NULL, model_id INTEGER NOT NULL,
  provider_name TEXT NOT NULL, model_name TEXT NOT NULL, requests INTEGER NOT NULL, estimated INTEGER NOT NULL, tok_in INTEGER NOT NULL,
  tok_cache_read INTEGER NOT NULL, tok_cache_write INTEGER NOT NULL, tok_out INTEGER NOT NULL, cost_nusd INTEGER NOT NULL,
  PRIMARY KEY (tenant_id, day, provider_id, model_id)) STRICT, WITHOUT ROWID;   -- day in the server's timezone
```

- `ON CONFLICT (name)` and `ON CONFLICT (public_name)` need the index's `WHERE service_id IS NULL`.
- Mirrors must be excluded in `providers::{list,get,provider_name,set_token_options}`, `models::{list,get,catalog}`. Then every change to one is 404.

## Routes and JSON

| Connection | Routes under `/gatekeeper/api` |
|---|---|
| Service admin | `/me`, `/me/keys`; `/service/{users,providers,endpoints,models,prices,audit,settings}…` (today's modules); `/service/tenants`, `/service/tenants/{slug}/assignments`, `/service/invoices`, `/service/usage`; `/service/tenants/{slug}/admin/*` |
| Tenant | Today's, plus `GET /me/budgets`, `GET /me/budgets/events`, `GET /admin/assigned-providers`, `/admin/seat-invites`. `/service/*` answers 403 `service_admin_required` and is audited as `admin.denied` |

```ts
type Me = { role: 'user' | 'admin' | 'service'; user_id: number; username: string; display_name: string; key_id: number;
            organization: { slug: string; name: string } | null }        // null: service admin; `is_admin_key` goes
type User   // gains ends_at: number | null; UserCreate and UserUpdate require it
type BlockSettings   // gains budget, tokens_in, tokens_out: Limit | null

// GET, POST /service/tenants; PUT, DELETE /service/tenants/{slug}; PUT …/{slug}/suspended { suspended: boolean }
type TenantUpdate = { name: string; company: string; contact: string; email: string; note: string; ends_at: number | null;
                      max_users: Limit; max_connections: Limit; max_providers: Limit; public_only: boolean }
type TenantCreate = TenantUpdate & { slug: string }
type Tenant = TenantUpdate & { suspended: boolean; id: number; slug: string; created_at: number; status: 'active' | 'suspended' | 'ended' | 'unavailable';
                               users: number | null; connections: number; providers: number | null } // null: not countable now

// GET /service/tenants/{slug}/assignments; PUT, DELETE …/assignments/{provider_id}. budget is micro-USD
type AssignmentInput = { models: 'all' | number[]; rpm: Limit; concurrency: Limit; budget: Limit; tokens_in: Limit; tokens_out: Limit;
                         class: Qos; warn_percent: number }
type Assignment = AssignmentInput & { tenant: string; provider_id: number; provider: string; monthly: MonthlyLimit[] }

// GET /me/budgets: MonthlyLimit[]. GET /me/budgets/events: text/event-stream, the `data` of each event is a whole MonthlyLimit[]; no names, ids or comments
// id is stable: "<block>:<user|group>:<id>:<kind>" or "assignment:<provider_id>:<kind>", with the provider's id in the realm that is asked
// limit and used: micro-USD for `budget`, else tokens; the server decides `state` on nano-USD
type MonthlyLimit = { id: string; source: 'policy' | 'assignment'; name: string; kind: 'budget' | 'tokens_in' | 'tokens_out'; shared: boolean;
                      limit: number; used: number; month: string; resets_at: number; warn_percent: number; state: 'ok' | 'warning' | 'used_up' }

// GET /admin/assigned-providers. Ids are the tenant's, as policies use them
type AssignedProvider = { id: number; name: string; assigned: boolean; health: 'healthy' | 'unhealthy';
  rpm: LimitUse | null; concurrency: LimitUse | null; monthly: MonthlyLimit[];
  models: (PriceFields & { id: number; public_name: string; display_name: string; description: string; apis: Api[];
                           assigned: boolean; hidden_by_own: boolean })[] }

type PriceUpdate = PriceFields & { model_id: number }                   // PUT …/prices answers Model[]; GET …/prices and PriceListing go
type ModelEndpoint = { endpoint_id: number; upstream_name: string }      // Model gains PriceFields and unpriced: boolean
type EndpointTest   // gains not_public: boolean

// GET, POST /admin/seat-invites; POST /admin/seat-invites/{id}/close
type SeatInviteCreate = { seats: number; expires_at: number; access_ends_at: number | null; group_ids: number[] }   // answer: InviteCreated
type SeatInvite = SeatInviteCreate & { id: number; used: number; created_at: number; created_by: string | null; closed_at: number | null;
                                       joined: { username: string; joined_at: number; deleted: boolean }[] }

// GET /service/invoices?month=2027-01[&tenant=acme] and /service/invoices.csv. The CSV has a column `month` before the fields
// below; its name is invoices-2027-01.csv or invoices-2027-01-acme.csv
type InvoiceRow = { tenant_id: number; tenant: string; name: string; provider: string; model: string; requests: number; estimated: number;
                    tok_in: number; tok_cache_read: number; tok_cache_write: number; tok_out: number; cost_nusd: number }
// GET /service/usage?from&to&group_by=tenant|provider|model → UsageBucket[], by day, queued_ms 0. The key of a tenant is its slug, of a deleted one
// `<slug> (deleted)`; deleted ones with the same slug have a bucket each
// /service/settings: { public_address, audit_retention_days }; /admin/settings: { audit_retention_days, usage_retention_days, warn_percent }
```

- **An admin invite for a tenant** needs no new route: `/service/tenants/{slug}/admin/users`, then `/users/{id}/invites`.
- **New errors:**
  - 403 `monthly_limit_reached`, 403 `service_admin_required`
  - 409 `quota_reached`, `tenant_active` (delete before suspend), `last_tenant`, `tenant_folder_in_use`, `prices_missing` (publishing a global model without all four)
- **Ledger not writable:** existing 503 `no_endpoint_available`; the reason is only logged.
- **New audit kinds:** `admin.opened`, `limit.warning`, `limit.used_up`.
- Detail of `limit.*`: `limit` (kind), `source`, `shared`, `amount` (the limit) and `used` in the units of `MonthlyLimit`, `month`; the target is the policy block's or provider's name, the actor the user whose request crossed it. `admin.opened` has no detail.
- **New reasons:**
  - login: `not_an_admin_key` (service only), `unknown_tenant`, `tenant_suspended`, `tenant_ended`, `access_ended`, `tenant_connections`
  - close: `tenant_suspended`, `tenant_ended`, `access_ended`
  - invite: `unknown_tenant`, `tenant_suspended`, `tenant_ended`, `full`, `closed`, `name_taken`, `quota`
  - access: `monthly_limit`

## Invite and join (`gk-proto`)

```rust
// login.rs: owns "<realm>/<name>"
pub const SERVICE: &str = "service";
pub fn parse(login: &str) -> Option<(&str, &str)>;  pub fn format(realm: &str, name: &str) -> String;
// username.rs: pub fn is_valid_slug(s: &str) -> bool;     // is_valid, starts with a letter or digit, and not SERVICE
// invite.rs: "gk2_" + base64url of {"h","p","f","t","c"} plus {"u","a"} for one person; without "u" it is a seat
pub struct Invite { pub host: String, pub port: u16, pub fingerprint: Fingerprint, pub tenant: String, pub code: [u8; 32], pub kind: InviteFor }
pub enum InviteFor { Person { username: String, is_admin: bool }, Seat }
InviteError::Old   // "gk1_": "this invite is from an older version of GateKeeper, ask for a new one"
// join.rs, both on the channel to `join:80`
// POST /join/preview {tenant, code}                    → {organization: string | null}        null: the service
// POST /join {tenant, code, key_name, person: {first_name, last_name, username} | null}
//                                                      → {login, is_admin}       login: "acme/alice", "service/anna"
```

Refusals: 400 `invalid_invite` (also for an unknown, suspended or ended tenant), 409 `name_taken` or `quota_reached` (seat code only, no seat used), 429 `join_rate_limited`.

## Client

```rust
// gk-client
pub async fn look_up(invite: &Invite) -> Result<Preview, ClientError>;   // POST /join/preview with a throwaway key
pub async fn join(invite: &Invite, new: NewProfile<'_>, person: Option<Person>, passphrase: Option<&str>) -> Result<Profile, ClientError>;
pub fn default_name(invite: &Invite) -> String;      // "acme", "acme-admin", "gate.example-service"
impl Profiles { pub fn free_port(&self, is_admin: bool) -> u16; }
impl Tunnel { pub fn limits(&self) -> LimitsWatch; }
impl LimitsWatch { pub async fn next(&mut self) -> Option<Vec<MonthlyLimit>>; }   // None: the tunnel is over
// desktop
pub enum Change { Status(Status), Profiles, Limits { id: String, limits: Vec<MonthlyLimit> } }
impl Notices { pub fn open(dir: &Path) -> Self;
    pub fn due<'a>(&mut self, server: &Fingerprint, tenant: &str, limits: &'a [MonthlyLimit]) -> Vec<&'a MonthlyLimit>; } // recorded before it returns
pub mod json_file { pub fn read<T: DeserializeOwned + Default>(path: &Path, lost_message: &str) -> T;
    pub fn write<T: Serialize>(path: &Path, value: &T) -> io::Result<()>; } // used by notices and updater
pub struct UpdateWatches { pub state: watch::Receiver<UpdaterSnapshot>, pub tray: watch::Receiver<Option<String>> }
impl Updater { pub fn new(dir: &Path) -> (Self, UpdateWatches); } // watches consumed by main::follow
pub async fn shutdown(app: &AppHandle); // stops tunnels before Exit or updater::install restart
```

`Profile.username` holds the whole login (`acme/alice`); the profile file keeps its fields.

## Web UI

| Base | Who | API | Page |
|---|---|---|---|
| `admin/` | tenant admin | `/gatekeeper/api/admin/users` | `/gatekeeper/admin/users` |
| `service/` | service admin | `/gatekeeper/api/service/providers` | `/gatekeeper/service/providers` |
| `service/tenants/<slug>/admin/` | service admin in a tenant | the same with this prefix | the same with this prefix |

```ts
// api/scope.ts
export type Base = "admin/" | "service/" | `service/tenants/${string}/admin/`;
export const ScopeContext = createContext<Base>("admin/");
// api/query.ts
useAdminGet<T>(path: string, refetchInterval?: number)            // request and cache key: base + path
useAdminWrite<T, V>(write: (api: Api, input: V) => Promise<T>)    // `api` is bound to the base
```

- The provider of the context has `key={base}`: nothing typed in one tenant's page survives into another's.
- The shell asks `GET /me` first. Role `service` outside `/service` goes to `/service/tenants`.

## Tenant life

| Step | Order | After a crash |
|---|---|---|
| Create | In one `service.db` transaction: insert the row, create `tenants/<id>/tenant.db`, audit, commit; then start it | The row is gone and the id is free again. An existing folder for the newly assigned id is replaced only when it holds no database or an empty or schema-only one (no `user` or `audit_event` row); otherwise creation is refused (409 `tenant_folder_in_use`) and logged with the folder path |
| Suspend, end | Commit, store `Standing`, `close_all` | Start reads the row |
| End date (tenant, user) | The 5 s loop compares `Standing.ends_at` and `Holder.ends_at` in memory; an edited user date updates the open connections | – |
| Delete | Set `deleted_at` and delete its assignments, remove from the registry, wait for its connections and its records task, flush ledger, audit and export, close the database, remove the folder. A ledger that cannot be written or a failing export holds up the removal, not the answer | Start goes on at the wait for the export; a database that cannot be opened is removed without it |

**Shutdown order:** connections → each tenant's records task and the ledger's writer (both of `Tenants`, so they write while connections drain) → ledger flush → audit counts of all realms → export → tenant databases → `service.db` last.

## Cost of an idle tenant (200 tenants)

| Item | Before | With tenants |
|---|---|---|
| Export | Polls each second, two reads per database: 400 reads/s | One loop; skips a database whose in-process commit counter has not moved; full look once a minute, for the command line |
| Idle readers | Up to 8 connections each: 1,600 | Closed after 1 minute unused. Per realm at most 16 reads at once, so one tenant cannot fill the blocking pool that logins need |
| Threads | 1 writer | 1 writer, blocked on its channel |
| Discovery, retention, audit counts | 1 task each | Shared loops, 16 tenants at once for discovery; suspended tenants are not asked |
| moka caches | 5; each allocates two channels of 384 slots at creation | Same, per tenant: isolation by construction |

Measured with 200 idle tenants (debug build): 0.8 MB, one thread and 4 to 5 file descriptors each, 1,024 descriptors at the peak after the start, which takes about a second. That is the usual soft limit of Linux and leaves no room for connections, so `serve` raises its own to the hard one before it opens a database. A hard limit below 5 descriptors per tenant plus one per connection has to be raised for the service.

**One realm holds up no other one:** each shared loop gives a realm a limited time and then goes on. Export, also the last one at shutdown: 2 s for each wait for its database; a realm that took longer is tried again after 10 s. Discovery: 4 minutes per round. Retention: 5 minutes per turn. Reload of the tenants after a change in the service: 2 s each, 8 at once; the answer waits 5 s for all, and the rest goes on in a task that ends with the server. A tenant that took longer catches up with its next reload.

**Log lines:** ids start at 1 in every database, so whatever works for a realm runs in its span, `realm{name=<slug>}` or `realm{name=service}`. `Db` takes the caller's span along to its writer thread and the blocking pool; a task that is spawned for a realm has to take it along too.

## Monthly limits

| Question | Answer |
|---|---|
| What `Meter` reports | Existing `usage`, `cost_nusd`, `now`, plus `permit.charges()` |
| Restart | Policy use from `monthly_use`; assignment use = ledger sum of tenant and provider for days of this month |
| Ledger write | `Ledger::add` merges into a map in memory, bounded by tenants × models × days. A task writes the whole map in one transaction as soon as there is something |
| Write fails | The map is merged back and retried each second; until one succeeds, new requests to global models get 503 |
| Crash between the databases | The two writes do not depend on each other. Each loses at most what was not committed; nothing counts twice. Ledger and usage can differ by the last batch |
| Tenant write fails | As today the usage batch is lost and logged; memory still counts it until a restart |

## Join limits for a class of 20

- **Attempts:** `allow` counts before the outcome is known, so the sixth person is refused. Ask `is_full` before and call `allow` after an invalid code or body. The code is looked up and counted in a task of its own, so hanging up saves no attempt. At most 32 of them run at once per realm (`AppState.joins`). There is no limit for all realms together: a realm whose database is stuck would use it up and hold up the joins of the others.
- **Refused joins with a working code:** 60 per code and minute, whatever the reason, then every join with that code is 429 before its name is looked at, because the answers tell which login names exist. Previews and joins that succeed do not count: a class of any size can join at once.
- **Pre-auth:** 8 per IP and 64 in total. Twenty people clicking at once exceed 8. Use 32 per IP and 256 in total, the same ratio as today. A join-only connection is closed once it has sent more than 64 KiB on its channels in all, and with the first extended data, for which russh keeps far more memory than was sent. 256 of them with all their data unread take about 50 MiB (measured); the 20 s limit frees it.

## Resolved details

| # | Issue | Resolution |
|---|---|---|
| R1 | Saving a policy deletes and inserts its blocks; a foreign key would erase the month | `monthly_use` has no foreign keys |
| R2 | Rate limit of joins counts before the outcome is known | Check whether the source is full before, count after a failure |
| R4 | Retry of a join could take a second seat | Retry only before the code of `POST /join` was sent |
| R5 | A lost notification or a repeated one | The desktop records first (`notified.json`: host fingerprint, tenant, limit id, state, month end; this and last month are kept, at most 1,000 per server and tenant), then shows; the banner is the reliable place |
| R6 | Linux notification services may read markup; names come from admins | Escape `&`, `<`, `>` there |
| R7 | "Access ends" picked as a day | The UI sends the end of that day in the browser's timezone and shows date and time |
| R8 | Reading logs of bursts by IP | Counted per realm, and once for the service over all realms |
| R9 | What wakes a stream of limit events, and what it compares | One `watch` signal per realm, sent after a charge that crossed a level and after each new snapshot is in force; every open stream works out its own user's list from memory, with the function that `GET /me/budgets` uses, and sends it when the `(id, state, resets_at)` of its limits, in any order, differ from what it sent last. No database read, so no share of the realm's 16 and no error while it runs; it holds a place of `limit_checks` (4 per realm, 8 in all, separate from `reports` so limit-event fanout cannot stall usage reports or access-review reads) while it works the list out, reads `now` only after acquiring that place, and lets other tasks run after every 16 models (`YIELD_BATCH`), because there can be as many paths as groups times models. An event that says nothing new would tell a user that someone else crossed a limit |

**Process.** Architecture map: a=yes b=yes c=yes (4 crates, 4 UI packages) d=yes → this section. Decomposition: plan `.develop-loop/tenants.plan.md` (local, not committed). Limit events (R9): a=no b=yes c=yes (3 crates) d=no → refactor first (the two stored facts of a limit's row go into `Snapshot`, the event stream parser into `gk-proto`; the user agreed), then the feature; no decomposition, two units in sequence.
