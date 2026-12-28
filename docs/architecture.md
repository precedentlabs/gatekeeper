# GateKeeper v1 architecture map

Everything below comes from reading sources. Nothing was compiled, built or run. All sizes are estimates. `R:` means `russh-0.67.1/src/`, and `K:` means `ssh-key-0.7.1/src/`.

`docs/design.md` has moved past the plan. It adds "Visual language" and step 11 (README). This map covers those too, and follows `AGENTS.md`.

## Fit

| Data / concern | Owner |
|---|---|
| Crypto profile, invite encoding, username rule, tunnel target names | `gk-proto` |
| Policy document types, graph rules, limits, counters, spend periods | `gk-policy` |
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
| `private_file.rs` | Create a file with mode 0600 on Unix. Used by the server and the client |
| `lib.rs` | Constants: `TUNNEL_HOST="gatekeeper"`, `JOIN_HOST="join"`, `TUNNEL_PORT=80`, `JOIN_USER="join"` |

**`crates/gk-policy/src/`**

| File | Responsibility |
|---|---|
| `document.rs` | Serde types, used as DB JSON, API JSON and engine input |
| `graph.rs` | `validate` |
| `compile.rs` | `Engine`, `Compiled`, path expansion |
| `window.rs` | Time-window open/next-open |
| `period.rs` | Day/week/month start and end |
| `counters.rs` | `Counters`, `Permit`, RPM log, running slots, spend |
| `admit.rs` | Check order and path choice |
| `describe.rs` | Effective limits and remaining amounts |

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
| `cli.rs`, `cli/{init,serve,invite,join,connect}.rs` | Commands; the only stdout |
| `config.rs` | `gatekeeper.toml` |
| `error.rs` | `ApiError`, `Dialect` |
| `db.rs`, `schema.sql` | Writer thread, readers, the whole v1 schema |
| `state.rs` | `AppState`, `Snapshot`, `reload` |
| `ssh.rs` | Handler, `Identity`, channel accept |
| `ssh/accept.rs` | Accept loop, pre-auth permits, deadline |
| `conns.rs` | Live-connection registry |
| `router.rs` | Merges routers, applies the guard |
| `guard.rs` | Host, Origin, CSRF |
| `join.rs` | Join router, attempt limit |
| `seal.rs` | `master.key`, API-key encryption |
| `store/{users,keys,invites,groups,providers,models,policies,usage}.rs` | SQL only, functions over `&Connection` |
| `catalog.rs` | In-memory models, endpoints, prices |
| `discovery.rs` | 5-minute model polling |
| `proxy.rs` | `/v1` routes and orchestration |
| `proxy/body.rs` | Top-level rewrite |
| `proxy/headers.rs` | Request/response header filters |
| `proxy/session_key.rs` | Session key |
| `proxy/balance.rs` | Pins, in-flight, health |
| `proxy/upstream.rs` | reqwest client, retry/failover |
| `proxy/sse.rs`, `proxy/usage.rs` | Framing; per-API usage parsing, cost |
| `proxy/meter.rs` | Completion guard and response body |
| `proxy/responses.rs` | Response ownership map |
| `proxy/models.rs` | `/v1/models` |
| `api.rs`, `api/{me,users,groups,providers,models,policies,usage}.rs` | Management routes and their JSON types |
| `web.rs`, `../build.rs` | Embedded UI; added only by the embed card |

**`ui/`**

| Folder | Responsibility |
|---|---|
| `shared/src/{theme.css,components/,api.ts}` | Visual language, shadcn primitives, wire types |
| `web/src/api/` | fetch wrapper (CSRF header), query hooks |
| `web/src/pages/user/`, `pages/admin/` | One file per page |
| `web/src/policy/` | `graph.ts` (rules), `store.ts` (local edits), `Canvas`, `Palette`, `blocks/`, `SidePanel`, `WeekGrid` |
| `desktop/src/` | Connections, add, edit |
| `desktop/src-tauri/src/{main,commands,tray,window,secrets}.rs` | Commands, tray, close behaviour, keychain |
| `e2e/` | Playwright, seeded data, screenshots |

---

# 2. Shared seams

```rust
// gk-proto
pub fn preferred() -> russh::Preferred;
pub struct Invite { pub host: String, pub port: u16, pub fingerprint: Fingerprint,
                    pub username: String, pub code: [u8; 32], pub is_admin: bool }   // no Debug
impl Invite { pub fn encode(&self) -> String; pub fn decode(s: &str) -> Result<Self, InviteError>; }
pub fn code_hash(code: &[u8; 32]) -> [u8; 48];
```

```rust
// gatekeeper: identity, connections
#[derive(Clone)]
pub struct Identity { pub user_id: i64, pub username: Arc<str>, pub key_id: i64,
                      pub is_admin_key: bool, pub conn_id: u64 }
/// Extension on join-only connections; never an Identity.
#[derive(Clone)]
pub struct JoinPeer { pub key: Arc<PublicKey>, pub ip: IpAddr }

pub struct Conns { /* AtomicU64, parking_lot::Mutex<HashMap<u64, Conn>> */ }
impl Conns {
    pub fn register(self: &Arc<Self>, user_id: i64, key_id: i64) -> ConnGuard; // Drop removes
    pub fn close_user(&self, user_id: i64);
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
    pub fn close(self);                       // drains and joins the writer thread
}

// gatekeeper: state
pub struct AppState { pub config: Config, pub db: Db, pub conns: Arc<Conns>, pub cipher: Cipher,
    pub counters: Counters, pub live: ArcSwap<Snapshot>, reload: tokio::sync::Mutex<()>,
    pub proxy: ProxyState }
pub struct Snapshot { pub policy: Compiled, pub catalog: Catalog }
impl AppState { pub async fn reload(&self) -> Result<(), ApiError>; } // call after commit

pub fn routes() -> axum::Router<Arc<AppState>>;   // exposed by proxy, api and web
```

The spec's `ArcSwap<Compiled>` becomes one swap holding policy and catalog. A model change then cannot be half visible. The `reload` lock keeps an older read from overwriting a newer one.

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
pub struct BlockSettings { pub rpm: Option<Limit>, pub concurrency: Option<Limit>,
    pub windows: Option<Windows>, pub usd: UsdLimits, pub all_models: bool, pub counting: Counting }
pub enum Limit { Unlimited, Max(u32) }            // "unlimited" | n
pub enum Windows { Any, Only(Vec<Window>) }       // "any" | [..]
pub struct Window { pub days: Vec<Weekday>, pub from: Time, pub to: Time }
pub struct UsdLimits { pub day: Option<i64>, pub week: Option<i64>, pub month: Option<i64> } // micro-USD
pub enum Counting { PerMember, Shared }

pub struct PolicySet { pub policies: Vec<Policy>, pub group_members: HashMap<i64, Vec<i64>>,
                       pub published: HashMap<i64, i64> }      // model_id -> provider_id
pub fn validate(p: &Policy, model_provider: &HashMap<i64, i64>) -> Result<(), GraphError>;
pub struct GraphError { pub block: Option<Uuid>, pub rule: GraphRule }

// gk-policy: engine
impl Engine { pub fn compile(set: &PolicySet) -> Compiled; }
impl Compiled {
    pub fn admit(&self, c: &Counters, user: i64, model: i64, now: Timestamp) -> Result<Permit, Denial>;
    pub fn check_open(&self, user: i64, model: i64, now: Timestamp) -> Result<(), Denial>; // count_tokens
    pub fn can_use(&self, user: i64, model: i64) -> bool;
    pub fn models(&self, user: i64) -> impl Iterator<Item = i64> + '_;
    pub fn describe(&self, c: &Counters, user: i64, now: Timestamp) -> Vec<ModelAccess>;
}
pub enum Denial { NoAccess, OutsideWindow { opens: Option<Zoned> }, Budget { retry_in: Duration },
                  Concurrency, Rate { retry_in: Duration } }

#[derive(Clone, Default)] pub struct Counters(Arc<Mutex<Inner>>);
impl Counters { pub fn load(&self, rows: impl IntoIterator<Item = SpendRow>); }
pub struct Permit { /* Counters, running slot, Arc<Path> */ }  // Drop frees the slot
impl Permit { pub fn charge(&self, nusd: i64, now: Timestamp) -> Vec<SpendRow>; } // deltas
pub struct SpendRow { pub block_id: Uuid, pub scope: Scope, pub period: Period,
                      pub period_start: i64, pub nusd: i64 }
pub enum Scope { User(i64), Group(i64) }          // Display/FromStr "user:1"
pub enum Period { Day, Week, Month }
```

`Uuid` is `Copy`, so counter keys allocate nothing in `admit`. The DB upsert is `nusd = nusd + excluded.nusd`.

```rust
// gatekeeper: catalog, balance
pub enum Api { Chat, Completions, Responses, Messages, Embeddings, Rerank }
pub struct Endpoint { pub id: i64, pub name: Box<str>, pub kind: Kind, pub base_url: Url,
    pub credential: Option<(HeaderName, HeaderValue)>, pub apis: ApiSet,
    pub priority: i64, pub weight: u32, pub enabled: bool }      // no Debug
pub struct Route { pub endpoint: Arc<Endpoint>, pub upstream_name: Box<str>, pub prices: Prices }
pub struct Model { pub id: i64, pub public_name: Box<str>, pub display_name: Box<str>,
    pub description: Box<str>, pub provider: Box<str>, pub routes: Vec<Route> }
impl Catalog { pub fn by_name(&self, n: &str) -> Option<&Arc<Model>>; }

pub struct Want<'a> { pub user: i64, pub model: &'a Model, pub api: Api,
    pub session: Option<SessionKey>, pub forced: Option<i64>, pub tried: &'a [i64] }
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
pub struct Completion { /* one field per `usage` column except id */ }
```

```rust
// gatekeeper: the one HTTP error type
#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    HostNotAllowed, OriginNotAllowed, CsrfRequired,
    ModelNotFound, Denied(Denial), UnsupportedApi, UnsupportedEndpoint, NoEndpoint,
    InvalidRequest(&'static str), TooLarge, UnsupportedParameter(&'static str), PreviousResponseNotFound,
    InvalidInvite, JoinRateLimited, AdminKeyRequired, NotFound, NameTaken,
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
    Reconnecting { attempt: u32, next_in_ms: u64 }, Failed { reason: String } }
pub struct Algorithms { pub kex: String, pub host_key: String, pub cipher: String }
pub fn load_key(p: &Profile, passphrase: Option<&str>) -> Result<Arc<PrivateKey>, ClientError>; // blocking
impl Tunnel {
    pub fn start(profile: Profile, key: Arc<PrivateKey>) -> Self;
    pub fn state(&self) -> watch::Receiver<TunnelState>;
    pub fn local_addr(&self) -> Option<SocketAddr>;      // tests bind port 0
    pub fn algorithms(&self) -> Option<Algorithms>;
    pub async fn stop(self);
}
pub async fn join(invite: &Invite, new: NewProfile<'_>, passphrase: Option<&str>) -> Result<Profile, ClientError>;
```

**`ui/shared/src/api.ts`** mirrors `api/*.rs`. The seam card commits golden JSON in `ui/shared/fixtures/`. Rust tests serialise to it, and TS checks it with `satisfies`.

```ts
type ApiErrorBody = { error: { message: string; type: string; param: null; code: string; block_id?: string } }
type Me = { user_id: number; username: string; display_name: string; is_admin_key: boolean; key_id: number }
type PathLimits = { policy: string; rpm: LimitUse|null; concurrency: LimitUse|null; open_now: boolean; opens_at: number|null;
                    usd: { block_id: string; period: 'day'|'week'|'month'; limit_nusd: number; used_nusd: number; resets_at: number }[] }
type LimitUse = { limit: number; used: number }
type MyModel = { id: number; public_name: string; display_name: string; description: string; provider: string; paths: PathLimits[] }
type UsageBucket = { ts: number; key: string|null; requests: number; tok_in: number; tok_cache_read: number;
                     tok_cache_write: number; tok_out: number; cost_nusd: number }
type User = { id: number; username: string; display_name: string; enabled: boolean; created_at: number; group_ids: number[] }
type UserKey = { id: number; name: string; fingerprint: string; is_admin: boolean; created_at: number; last_used_at: number|null }
type InviteCreated = { invite: string; expires_at: number }            // shown once
type Group = { id: number; name: string; user_ids: number[] }
type Endpoint = { id: number; provider_id: number; name: string; kind: Kind; base_url: string; has_api_key: boolean;
                  auth_style: 'bearer'|'x-api-key'|'none'; apis: Api[]; priority: number; weight: number; enabled: boolean;
                  health: 'healthy'|'unhealthy'; discovered: { upstream_name: string; last_seen: number }[] }
type Provider = { id: number; name: string; endpoints: Endpoint[] }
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
| 5 | `proxy.rs` | Load `Snapshot` once. Unknown model or `!can_use` → 404. No route speaks the API → 400 |
| 6 | `gk-policy` | `admit` → `Permit` |
| 7 | `proxy/meter.rs` | Build `Meter`, which takes the `Permit`. From here every exit records |
| 8 | `proxy/session_key.rs`, `balance.rs` | `pick` → `Pick`; its `Lease` moves into `Meter` |
| 9 | `proxy/body.rs`, `headers.rs` | Render the body for this route's upstream name; filter headers; add the credential |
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
| `Meter` | Handler until step 12, then `MeteredBody` | Final or estimated usage → cost → `permit.charge` → `db.write_detached` (usage row and spend upserts, one transaction) |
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
| `error.rs`, `schema.sql`, `ui/shared/src/api.ts` | Written complete in the foundation card |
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
| G8 | A policy timezone change would orphan current spend | Store `period_start` as 00:00 UTC of the local start date, in ms |
| G9 | Switching a group between per-member and shared changes the scope | Counting restarts; show this in the editor |
| G10 | Estimating usage for upstream error replies would charge for failures | Estimate only for 2xx, or when the client aborts after the request was sent. Other failures cost 0 |
| G11 | No status defined for a client abort | Row with status 499 and `client_closed` |
| G12 | `previous_response_id` forces an endpoint that may be down or not serve the model | 503 `no_endpoint_available`; 400 `previous_response_not_found` |
| G13 | Whether a session's first request counts as pinned on 429 is undefined | Pinned only if the pin existed before the request |
| G14 | Session key 4 breaks if a client moves `cache_control` between turns `[INFERENCE]` | Hash role and text parts only |
| G15 | Several USD limits exceeded at once | Use the latest reset on that path, then the shortest wait across paths |
| G16 | Deleting a user could remove the last admin key | Same 409 `last_admin_key` |
| G17 | OpenAI `type` values are not listed | 400/403/404/413 `invalid_request_error`, 429 `rate_limit_error`, 5xx `server_error` |
| G18 | Codes missing for CSRF, not found, duplicate name, join limit, internal | `csrf_header_required`, `not_found`, `name_taken`, `join_rate_limited`, `internal_error` |
| G19 | The step 2 test disables a user, but that API is step 7 | Test through the lib: `store::users::set_enabled` plus `conns.close_user` |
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

# 7. Map amendment: admin-configurable prices

This amends the map I already delivered; anything not listed here still stands. I compared the plan with `docs/design.md`, and prices are the only change the first map did not cover. Visual language, README and reference code were already in it. Sizes are estimates, and nothing was built.

## Owner of the price snapshot

`Snapshot` owns the prices as a third field, next to `policy` and `catalog`. There is no second `ArcSwap` or lock.

**`Route.prices` from the first map is withdrawn.** A request keeps its `Route` from admission, so a price stored there would be stale by completion.

```rust
// gatekeeper/src/prices.rs: the only place that knows NULL vs 0 and the cost formula
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Prices { pub input: Option<i64>, pub cache_read: Option<i64>,
                    pub cache_write: Option<i64>, pub output: Option<i64> }   // micro-USD per 1M
impl Prices {
    pub const fn unpriced(&self) -> bool;          // input or output is None
    pub fn cost_nusd(&self, u: &Usage) -> i64;     // None counts as 0; i128 inside, saturates to i64
}
#[derive(Default)]
pub struct PriceTable(HashMap<(i64, i64), Prices>);              // (model_id, endpoint_id)
impl PriceTable { pub fn get(&self, model_id: i64, endpoint_id: i64) -> Option<Prices>; }

// gatekeeper/src/state.rs
pub struct Snapshot { pub policy: Compiled, pub catalog: Catalog, pub prices: PriceTable }

// gatekeeper/src/catalog.rs
pub struct Route { pub endpoint: Arc<Endpoint>, pub upstream_name: Box<str> }

// gatekeeper/src/store/prices.rs
pub struct PriceRow { pub model_id: i64, pub endpoint_id: i64, pub prices: Prices }
pub fn load(c: &Connection) -> rusqlite::Result<PriceTable>;
pub fn list(c: &Connection) -> rusqlite::Result<Vec<PriceListing>>;
pub fn put(t: &Transaction<'_>, rows: &[PriceRow]) -> Result<(), ApiError>;   // all or nothing

// gatekeeper/src/error.rs, new variant: 400 `invalid_price`
InvalidPrice { model_id: i64, endpoint_id: i64 }
```

`Usage` moves into the foundation card, because `prices.rs` and `proxy/usage.rs` both need it.

## Lifecycle changes

| Step | Change |
|---|---|
| 5 | `Meter` keeps the `Arc<Snapshot>` the request was admitted with |
| 13 | `Meter::drop` loads the **live** snapshot, looks up `(model_id, endpoint_id)`, then runs cost → `charge` → `write_detached` |
| 13, pair deleted mid-request | Fall back to the admitted snapshot's price. Otherwise deleting an endpoint would make its running requests free |

`PUT /admin/prices` runs `store::prices::put` in one write transaction, then `state.reload()`, then responds. Requests completing after the response use the new prices. Stored `usage.cost_nusd` and `spend` are never recalculated.

## JSON types

```ts
type PriceFields = { price_in: number|null; price_cache_read: number|null;
                     price_cache_write: number|null; price_out: number|null }
type PriceListing = PriceFields & { model_id: number; endpoint_id: number; public_name: string; published: boolean;
                     provider_id: number; provider: string; endpoint_name: string; upstream_name: string; unpriced: boolean }
type PriceUpdate = PriceFields & { model_id: number; endpoint_id: number }       // PUT takes PriceUpdate[]
// replaces Model.endpoints
type ModelEndpoint = { endpoint_id: number; upstream_name: string; unpriced: boolean }
// ApiErrorBody.error gains: model_id?: number; endpoint_id?: number
```

## Files and cards

| Card | Added | New estimate, code / tests |
|---|---|---|
| **F** | `Usage`, `InvalidPrice`, price types and fixtures | 1,130 / 360 |
| **G** | `prices.rs`, `store/prices.rs`, `PriceTable` in `reload` | 730 / 370 |
| **H** | Completion-time lookup and fallback | 810 / 840 |
| **A** | `api/prices.rs` | 1,060 / 650 |
| **U** | `ui/shared/src/money.ts`: exact decimal USD ↔ integer micro-USD | 930 / 130 |
| **W** | `pages/admin/Prices.tsx`, price fields in the publish form, "unpriced" tag | 2,830 / 340 |
| **E** | "unpriced" tag on blocks | 1,930 / 420 |

- **Total change:** about +370 code and +260 test lines. Added concepts: `Prices`, `PriceTable`, one route file, one page.
- **DAG:** no new edges. The longest chain stays at 6 cards.
- **`money.ts`** also serves the policy editor's USD limits, so decimal parsing exists once.

## Spec check additions

| # | Issue | Conservative resolution |
|---|---|---|
| P1 | "Publishing a model asks for its prices in the same form" suggests a second way to write prices | `/admin/prices` is the only price writer. The form creates the model unpublished, puts its prices, then publishes. A failure midway leaves it unpublished |
| P2 | Saving a model by deleting and reinserting `model_endpoint` rows would erase prices | `PUT /admin/models/{id}` updates existing pairs, inserts new ones and deletes only removed ones |
| P3 | A non-integer price must name its row, but typed `i64` parsing fails before the row is known | Read each price as `Option<serde_json::Number>`, then validate per row |
| P4 | A missing price key would silently become `null` and clear the price | All four keys are required; a missing one is 400 `invalid_request` |
| P5 | Unknown or repeated pairs in one `PUT` are undefined | 400 `invalid_price` naming the row; nothing is applied |
| P6 | "The model is unpriced" is undefined when only some endpoints have prices | Unpriced if any of its endpoints is, because failover can reach it |
| P7 | A provider block with `all_models` has no model block to tag | Tag the provider block when a USD limit applies and any published model of that provider is unpriced |
| P8 | Embeddings and rerank have no output tokens, but an empty output price still flags them | Follow the spec; the page hints to enter `0` |

**Tests to require**
- **H:** change a price while a stream is running. The row uses the new price, and earlier rows are unchanged.
- **H:** delete the endpoint while a stream is running. The cost stays above 0.
- **A:** one bad row in a `PUT` leaves every price unchanged.
- **A:** editing a model's upstream name keeps its prices.
- **U:** `0.000001` and `0` round-trip exactly, and an empty field becomes `null`.

PATH: bolt-on
