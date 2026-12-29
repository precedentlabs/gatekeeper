# GateKeeper v1 architecture map

Everything below comes from reading sources. Nothing was compiled, built or run. All sizes are estimates. `R:` means `russh-0.67.1/src/`, and `K:` means `ssh-key-0.7.1/src/`.

`docs/design.md` has moved past the plan. It adds "Visual language" and step 11 (README). This map covers those too, and follows `AGENTS.md`.

## Fit

| Data / concern | Owner |
|---|---|
| Crypto profile, invite encoding, username rule, tunnel target names | `gk-proto` |
| Policy document types, graph rules, limits, counters | `gk-policy` |
| Profiles, private keys, tunnel state | `gk-client` |
| Identity | `gatekeeper/src/ssh.rs` |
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
| `crypto.rs` | `preferred()`, `KEY_ALGORITHM`, `fingerprint(&PublicKey)`, `generate_key()` |
| `invite.rs` | `Invite` encode/decode, `code_hash` (SHA-384) |
| `username.rs` | `[a-z0-9._-]{1,32}`, not `join` |
| `join.rs` | Body and answer of `POST /join` |
| `display.rs` | `is_unsafe`: characters unsafe to display, for addresses, names and the audit log |
| `private_file.rs` | Create a file with mode 0600 on Unix. Used by the server and the client |
| `lib.rs` | Constants: `TUNNEL_HOST="gatekeeper"`, `JOIN_HOST="join"`, `TUNNEL_PORT=80`, `JOIN_USER="join"` |

**`crates/gk-policy/src/`**

| File | Responsibility |
|---|---|
| `document.rs` | Serde types, used as DB JSON, API JSON and engine input |
| `graph.rs` | `validate` |
| `compile.rs` | `Engine`, `Compiled`, path expansion |
| `window.rs` | Time-window open/next-open |
| `counters.rs` | `Counters`, `Permit`, RPM log, running slots |
| `admit.rs` | Check order and path choice |
| `describe.rs` | Effective limits, current use, QoS class |

**`crates/gk-client/src/`**

| File | Responsibility |
|---|---|
| `profile.rs` | `client.toml` read/write |
| `keys.rs` | Generate, encrypt, load |
| `session.rs` | One authenticated russh connection |
| `tunnel.rs` | Listener, reconnect loop, status |
| `backoff.rs` | Delay sequence |
| `join.rs` | Join exchange |

**`crates/gatekeeper/src/`** (lib plus a thin `main.rs`; `tests/` needs the lib target)

| File | Responsibility |
|---|---|
| `cli.rs`, `cli/{init,serve,invite,audit,join,connect}.rs` | Commands; the only stdout |
| `config.rs` | `gatekeeper.toml` |
| `error.rs` | `ApiError`, `Dialect` |
| `db.rs`, `schema.sql` | Writer thread, readers, the whole v1 schema |
| `state.rs` | `AppState`, `Snapshot`, `reload` |
| `ssh.rs` | Handler, `Identity`, channel accept |
| `ssh/accept.rs` | Accept loop, pre-auth permits, deadline |
| `conns.rs` | Live-connection registry |
| `router.rs` | Merges routers, applies the guard |
| `guard.rs` | Host, Origin, CSRF |
| `join.rs` | Join router |
| `attempts.rs` | Bounded attempt limit per key: join attempts, login bursts, changes under `/me`; `network`, the source all per-IP limits count by (IPv6: per /64) |
| `server.rs` | `create`, `start`, `Running`: builds both routers, owns every task and the shutdown order |
| `seal.rs` | `master.key`, encryption of API keys and user tokens (`Owner`) |
| `store/{users,keys,invites,groups,providers,models,prices,policies,settings,audit,usage,usage_report,name,column,user_tokens,secret}.rs` | SQL only, functions over `&Connection`; `secret` is the one rule for API keys and tokens |
| `catalog.rs` | In-memory models, endpoints, prices |
| `discovery.rs`, `discovery/user_lists.rs` | 5-minute model polling, the one `GET /models`; per-token lists, their cache, `Shown` and Check |
| `export.rs` | Audit and request log as a JSON lines file, stored cursor, rotation |
| `retention.rs` | Daily purge in batches |
| `skill.rs`, `skill.md` | The skill file for AI agents and its template |
| `hours.rs` | Opening hours in words |
| `proxy.rs` | `/v1` routes and orchestration |
| `proxy/body.rs` | Top-level rewrite |
| `proxy/headers.rs` | Request/response header filters |
| `proxy/session_key.rs` | Session key |
| `proxy/balance.rs` | Pins, in-flight, health |
| `proxy/upstream.rs` | reqwest client, retry/failover |
| `proxy/sse.rs`, `proxy/usage.rs` | Framing; per-API usage parsing, cost |
| `proxy/meter.rs` | Completion guard and response body |
| `proxy/records.rs` | Bounded queue of usage rows and their writer |
| `proxy/uploads.rs` | Memory budget for request bodies, per user |
| `proxy/responses.rs` | Response ownership map |
| `proxy/models.rs` | `/v1/models` |
| `api.rs`, `api/{me,users,groups,providers,models,prices,policies,usage,audit,access_review,settings,tokens}.rs` | Management routes and their JSON types |
| `web.rs`, `../build.rs` | Embedded UI |
| `../examples/demo/` | Demo server for the browser tests and screenshots: real server, made-up company, scripted model server |

**`ui/`**

| Folder | Responsibility |
|---|---|
| `shared/src/{theme.css,components/,api.ts}` | Visual language, shadcn primitives, wire types |
| `web/src/api/` | fetch wrapper (CSRF header), query hooks |
| `web/src/pages/user/`, `pages/admin/` | One file per page |
| `web/src/charts/` | Usage range picker, series, axis ticks, charts and totals |
| `web/src/policy/` | `graph.ts` (rules), `store.ts` (local edits), `Canvas`, `Palette`, `blocks/`, `SidePanel`, `WeekGrid` |
| `desktop/src/` | Connections, add, edit |
| `desktop/src-tauri/src/{main,commands,connections,error,tray,window,secrets}.rs` | Commands, tunnels and profiles, tray, close behaviour, keychain |
| `e2e/` | Playwright against the demo server, screenshots |

---

# 2. Shared seams

```rust
// gk-proto
pub fn preferred() -> russh::Preferred;
pub struct Invite { pub host: String, pub port: u16, pub fingerprint: Fingerprint,
                    pub username: String, pub code: [u8; 32], pub is_admin: bool }   // no Debug
impl Invite { pub fn encode(&self) -> String; pub fn decode(s: &str) -> Result<Self, InviteError>; }
pub fn code_hash(code: &[u8; 32]) -> [u8; 48];
pub fn is_valid_address(host: &str, port: u16) -> bool;                 // invite.rs; also for `public_address`
pub struct JoinRequest { pub code: [u8; 32], pub key_name: String }     // join.rs, body of POST /join; no Debug
pub struct JoinReply { pub username: String, pub is_admin: bool }
pub mod private_file { pub fn create(..); pub fn read(path: &Path) -> io::Result<..>; } // read refuses a file others can access (Unix)
```

```rust
// gatekeeper: identity, connections
#[derive(Clone)]
pub struct Identity { pub user_id: i64, pub username: Arc<str>, pub key_id: i64,
                      pub key_fingerprint: Arc<str>, pub is_admin_key: bool, pub conn_id: u64, pub ip: IpAddr }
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
pub struct AppState { pub config: Config, pub db: Arc<Db>, pub audit: Audit, pub conns: Arc<Conns>, pub cipher: Arc<Cipher>,
    pub host_fingerprint: Fingerprint,        // goes into every invite
    pub counters: Counters, pub live: ArcSwap<Snapshot>, reload: tokio::sync::Mutex<()>,
    pub balancer: Arc<Balancer>, pub upstream: reqwest::Client,
    pub reports: Arc<Semaphore>, pub proxy: ProxyState }   // `proxy`: response owners, usage queue, body budgets
pub struct Snapshot { pub policy: Compiled, pub catalog: Catalog,
    pub tokens: HashMap<(i64, i64), Arc<UserToken>> }   // (user_id, provider_id), only providers with the switch on
impl Snapshot { pub fn user_token(&self, user: i64, model: &Model) -> Result<Option<&Arc<UserToken>>, ApiError>; } // the one decider; section 8
impl AppState { pub async fn reload(&self) -> Result<(), ApiError>; } // call after commit

pub fn routes() -> axum::Router<Arc<AppState>>;   // exposed by proxy, api and web; api takes the state for its admin layer
```

The spec's `ArcSwap<Compiled>` becomes one swap holding policy, catalog and user tokens. A model or token change then cannot be half visible. The `reload` lock keeps an older read from overwriting a newer one.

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
    pub fn models(&self, user: i64) -> impl Iterator<Item = i64> + '_;
    pub fn describe(&self, c: &Counters, user: i64, now: Timestamp) -> Vec<ModelAccess<'_>>;   // borrows windows and names
}
pub enum Denial { NoAccess, OutsideWindow { opens: Option<ZonedDateTime> }, Concurrency, Rate { retry_in: Duration } }

#[derive(Clone, Default)] pub struct Counters(Arc<Mutex<Inner>>);
pub struct Permit { /* class, running slot (Counters + key) */ }  // Drop frees the slot
pub const CONCURRENCY_RETRY: Duration;            // the `retry-after` of a full concurrency limit
impl Permit { pub fn qos(&self) -> Qos; }
```

`Uuid` is `Copy`, so counter keys allocate nothing in `admit`.

```rust
// gatekeeper: catalog, balance
pub enum Api { Chat, Completions, Responses, Messages, Embeddings, Rerank }
pub struct Endpoint { pub id: i64, pub name: Box<str>, pub kind: Kind, pub base_url: Url,
    pub credential: Credential, pub apis: ApiSet,
    pub priority: i64, pub weight: u32, pub enabled: bool }      // no Debug
pub enum Credential { None, Shared(HeaderName, HeaderValue), PerUser(AuthStyle) }   // no Debug; section 8
pub struct Route { pub endpoint: Arc<Endpoint>, pub upstream_name: Box<str>, pub prices: Prices }
pub struct Model { pub id: i64, pub provider_id: i64, pub public_name: Box<str>, pub display_name: Box<str>,
    pub description: Box<str>, pub provider: Box<str>, pub per_user_token: bool, pub routes: Vec<Route> }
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
    pub bind_addr: IpAddr, pub bind_port: Option<u16> }          // None: 8080, admin 8081
/// Creates and registers the key; the caller saves the returned profile.
pub async fn join(invite: &Invite, new: NewProfile<'_>, passphrase: Option<&str>) -> Result<Profile, ClientError>;
// paths: gk_client::{profile::{Profile, Profiles, default_dir}, keys::load_key, tunnel::Tunnel, join::join}; Tunnel::start needs a Tokio runtime
```

**`ui/shared/src/api.ts`** mirrors `api/*.rs`. The seam card commits golden JSON in `ui/shared/fixtures/`. Rust tests serialise to it, and TS checks it with `satisfies`.

```ts
type ApiErrorBody = { error: { message: string; type: string; param: null; code: string; block_id?: string } }
type Me = { user_id: number; username: string; display_name: string; is_admin_key: boolean; key_id: number }
type PathLimits = { policy: string; rpm: LimitUse|null; concurrency: LimitUse|null; open_now: boolean; opens_at: number|null;
                    qos: 'high'|'normal'|'low' }
type LimitUse = { limit: number; used: number }
type MyModel = { id: number; public_name: string; display_name: string; description: string; provider: string; paths: PathLimits[] }
type AuditEvent = { id: number; ts: number; severity: 'info'|'warning'; kind: string; user_id: number|null; username: string|null;
                    key_fingerprint: string|null; conn_id: number|null; ip: string|null; target: string|null;
                    detail: Record<string, unknown>; count: number; hash: string }
type AuditPage = { events: AuditEvent[]; next_before: number|null }
type SettingsUpdate = Partial<{ public_address: string|null;                 // null: config file's address
                    audit_retention_days: number; usage_retention_days: number }>    // absent: unchanged
type Settings = Required<SettingsUpdate> & { config_public_address: string;
                    audit_next_purge: number; usage_next_purge: number }     // entries the next purge removes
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
type Endpoint = { id: number; provider_id: number; name: string; kind: Kind; base_url: string; has_api_key: boolean;
                  auth_style: 'bearer'|'x-api-key'|'none'; apis: Api[]; priority: number; weight: number; enabled: boolean;
                  health: 'healthy'|'unhealthy'; discovered: { upstream_name: string; last_seen: number }[] }
type Provider = { id: number; name: string; endpoints: Endpoint[] }     // section 8 adds the token fields
type Model = { id: number; provider_id: number; public_name: string; display_name: string; description: string; published: boolean;
               endpoints: { endpoint_id: number; upstream_name: string; price_in: number|null; price_cache_read: number|null;
                            price_cache_write: number|null; price_out: number|null }[] }
type Policy = /* exact serde shape of gk_policy::Policy */
```

---

# 3. Request lifecycle: streamed `POST /v1/chat/completions`

| # | Module | Action |
|---|---|---|
| 1 | `ssh.rs` | Channel stream served by hyper h1; `Identity` inserted as an extension |
| 2 | `guard.rs` | Host, Origin |
| 3 | `proxy.rs` | Read the body up to `max_body_mib`, else 413 |
| 4 | `proxy/body.rs` | Parse the top level once into `IndexMap<String, Box<RawValue>>`; take `model`, `stream`, `stream_options` |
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
| `Meter` | Handler until step 12, then `MeteredBody` | Final or estimated usage → cost → a place in the usage queue (`proxy/records.rs`) |
| `ConnGuard` | Connection task | Removes the registry entry |

`Meter::drop` is the only completion path. Normal end, client abort, upstream error and handler cancellation all go through it.

**Client disconnect.** Local TCP closes, the client sends channel EOF, and hyper sees EOF mid-message (`hyper-1.13.1/src/proto/h1/conn.rs:496-509`). It then drops the handler or body. `half_close` must stay `false`, its default (`server/conn/http1.rs:247`).

---

# 4. Hot files

| File | Reduction |
|---|---|
| Root `Cargo.toml`, `Cargo.lock` | The foundation card adds every Rust dependency. Only the desktop card adds one member line |
| `ui/package-lock.json` | The foundation card installs all npm dependencies |
| `gatekeeper/src/lib.rs` | The foundation card declares all modules except `web` |
| `router.rs` | One `.merge(x::routes())` per card |
| `error.rs`, `ui/shared/src/api.ts` | Written complete in the foundation card |
| `schema.sql` | Never changes; a schema change is a new `migration_<n>.sql` |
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

**B7. Hiding the usage event conflicts with "bytes are forwarded as they arrive".** Buffer to event boundaries only for streamed chat and completions where GateKeeper added `include_usage`. Forward events above 1 MiB raw. Everything else stays a plain tee.

**B8. `build.rs` requiring `ui/web/dist` breaks steps 1-7.** Add `build.rs`, `web.rs` and `rust-embed` only in card M.

## Contradictions and gaps

| # | Issue | Conservative resolution |
|---|---|---|
| G1 | `raw_value` changes how `serde_json::Value` parses: a client object with the private RawValue key is parsed again with a fresh recursion limit | Never parse client data into `Value`; use typed structs or `RawValue` |
| G2 | "gk-client never parses HTTP" (spec, `AGENTS.md`), but join needs a status and JSON body | hyper's client in `join.rs` only. The rule covers tunnel traffic only |
| G3 | The guard applies to every route, but the join channel's host is `join` | The client sends `Host: localhost` |
| G4 | `/v1/models` needs `created`; the schema has no such column | Return `0` |
| G5 | Model names may contain `/` (`<provider>/<name>`) | Route `/v1/models/{*id}` |
| G6 | "Model block has exactly one parent" vs "unlinked blocks are saved" | At most one parent |
| G7 | A linked model block under an `all_models` provider gives two paths | One path, through the model block |
| G10 | Estimating usage for upstream error replies would charge for failures | Estimate only for 2xx, or when the client aborts after the request was sent. Other failures cost 0 |
| G11 | No status defined for a client abort | Row with status 499 and `client_closed` |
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

# 7. Amendments: prices for reporting, QoS queue, no cost limits

GateKeeper reports cost and never limits it. There are no spend counters, no `spend` table and no budget error. Where this section differs from sections 1-6, this section applies.

## Prices

`Prices` lives in `Route`, as in section 2. A request is priced with the route it was admitted with, so a later price change or endpoint deletion does not touch it. There is no separate price table.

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
pub struct PriceRow { pub model_id: i64, pub endpoint_id: i64, pub prices: Prices }
pub fn list(c: &Connection) -> rusqlite::Result<Vec<PriceListing>>;
pub fn put(t: &Transaction<'_>, now: Timestamp, actor: Actor<'_>, rows: &[PriceRow]) -> Result<(), ApiError>;   // all or nothing

// gatekeeper/src/error.rs: 400 `invalid_price`
InvalidPrice { model_id: i64, endpoint_id: i64 }
```

`PUT /admin/prices` runs `store::prices::put` in one write transaction, then `state.reload()`, then responds. Recorded costs are never recalculated.

| # | Issue | Resolution |
|---|---|---|
| P1 | "Publishing a model asks for its prices in the same form" suggests a second way to write prices | `/admin/prices` is the only price writer. The form creates the model unpublished, puts its prices, then publishes. A failure midway leaves it unpublished |
| P2 | Saving a model by deleting and reinserting `model_endpoint` rows would erase prices | `PUT /admin/models/{id}` updates existing pairs, inserts new ones and deletes only removed ones |
| P3 | A non-integer price must name its row, but typed `i64` parsing fails before the row is known | Read each price as `Option<serde_json::Number>`, then validate per row |
| P4 | A missing price key would silently become `null` and clear the price | All four keys are required; a missing one is 400 `invalid_request` |
| P5 | Unknown or repeated pairs in one `PUT` are undefined | 400 `invalid_price` naming the row; nothing is applied |
| P6 | "The model is unpriced" is undefined when only some endpoints have prices | Unpriced if any of its endpoints is |
| P8 | Embeddings and rerank have no output tokens, but an empty output price still flags them | Follow the spec; the page hints to enter `0` |

## QoS queue

The queue is part of the balancer, because both decide which endpoint a request gets, under one lock.

```rust
// gatekeeper/src/catalog.rs: Endpoint gains
pub max_running: Option<NonZeroU32>

// gatekeeper/src/proxy/balance.rs: replaces `pick` of section 2
pub enum NoSlot { NoEndpoint, Busy }               // 503 no_endpoint_available, 429 endpoint_busy
impl Balancer {
    /// Waits for a slot by class, then arrival. Dropping the future leaves the queue.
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

`target` is the attempted username (`login.refused`), the username (`login.burst` by username), the invited user (`invite.*`), the changed object's name (`admin.changed`; a key as `<username>/<key name>`, an endpoint as `<provider>/<endpoint>`, a price as `<model> at <endpoint>`), a user token as `<username>/<provider>` (`token.changed`) or the requested model (`access.refused`), else `null`. Keys of `detail`:

| Kind | `detail` |
|---|---|
| `login.accepted` | `client_version`, `is_admin`, `new_ip` |
| `login.refused` | `reason`: `unknown_key`, `wrong_user`, `user_disabled`, `too_many_connections`; the offered key is in `key_fingerprint` |
| `login.burst` | `by`: `ip`, `username`; `attempts` |
| `login.preauth_dropped` | `reason`: `timeout`, `ip_limit`, `total_limit` |
| `connection.closed` | `reason`: `client`, `keepalive`, `disabled`, `key_removed`, `shutdown`; `duration_ms`, `bytes_in`, `bytes_out` as seen by the server |
| `tunnel.refused` | `channel`, `host?`, `port?` |
| `invite.created` | `is_admin`; the actor is the creator, none for the command line |
| `invite.used` | `is_admin`; the joining key is in `key_fingerprint` |
| `invite.refused` | `reason`: `unknown`, `used`, `expired`, `user_disabled`, `rate_limited`; `is_admin?` |
| `guard.blocked` | `reason`: `host`, `origin`, `csrf`; `value?` |
| `admin.denied` | `method`, `path` |
| `admin.changed` | `object`: `user`, `key`, `group`, `provider`, `endpoint`, `model`, `price`, `policy`, `setting`; `old`, `new` with changed fields only; `old: null` created, `new: null` deleted; an API key only as `new.api_key: "changed"`; an endpoint write on a new host adds `user_tokens`: `deleted` or `sent to a new host` (severity warning) |
| `token.changed` | `object`: `token`; set `old: null, new: {token: "set"}`, replaced `old: {}, new: {token: "changed"}`, removed `old: {token: "set"}, new: null`; written by `store::Change` with its `kind` |
| `access.refused` | `reason`: `unknown_model`, `not_allowed`, `outside_window`, `rate`, `streams`, `endpoint_busy`, `no_token` |
| `audit.purged` | `entries`, `from`, `to` (ms), `anchor` (id of the last removed entry) |
| any refusal merged by flood control | only `reason` and `since` (ms); no target or connection id. `reason` is `too_many_sources` when sources beyond the bound share one count |

- In the access review, `windows` is text: `always`, or like `mon-fri 22:00-06:00; sat, sun 00:00-00:00 UTC`.
- Every mutating store function takes the `Actor` and appends its entry itself, so no caller can forget it.
- `gatekeeper/src/export.rs` follows `audit_event` and `usage` by id; `gatekeeper/src/retention.rs` purges both daily, reading the periods from `gatekeeper/src/store/settings.rs` at each run. An entry not yet exported is not purged while the export is on.
- `gatekeeper/src/store/settings.rs` owns all settings; `public_address(conn, config)` gives the effective address, read in the transaction that creates an invite.
- `gatekeeper/src/store/audit.rs` holds the filtered page query, `gatekeeper/src/api/{audit,access_review}.rs` the routes.

## JSON types

```ts
type Qos = 'high' | 'normal' | 'low'
type PriceFields = { price_in: number|null; price_cache_read: number|null;
                     price_cache_write: number|null; price_out: number|null }
type PriceListing = PriceFields & { model_id: number; endpoint_id: number; public_name: string; published: boolean;
                     provider_id: number; provider: string; endpoint_name: string; upstream_name: string; unpriced: boolean }
type PriceUpdate = PriceFields & { model_id: number; endpoint_id: number }       // PUT takes PriceUpdate[]
type ModelEndpoint = { endpoint_id: number; upstream_name: string; unpriced: boolean }   // replaces Model.endpoints
// Endpoint gains:  max_running: number|null; running: number
// Provider gains:  waiting: number
// UsageBucket gains: queued_ms: number (sum)
// ApiErrorBody.error gains: model_id?: number; endpoint_id?: number
```

---

# 8. Amendment: per-user provider tokens

Decision text: `docs/design.md` steps 2 (Per-user tokens, New host), 3 (headers, discovery, `/v1/models`, errors), 7, 8, 12 and 13. Where this section differs from sections 1-7, this section applies.

```rust
// gatekeeper/src/migration_2.sql: provider.per_user_token, provider.tokens_on_new_host, table user_token (AUTOINCREMENT)
// gatekeeper/src/db.rs: MIGRATIONS = [schema.sql, migration_2.sql]; schema.sql stays the v0.1.0 schema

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

// gatekeeper/src/api.rs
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
// every fetch with a user's token takes a permit of AppState.user_lists_at_once (16, all users together) before its 5 s start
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
