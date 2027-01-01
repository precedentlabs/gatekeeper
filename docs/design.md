# GateKeeper v1: LLM gateway reached only through a post-quantum SSH tunnel

## Context

Handing out bearer tokens for OpenAI-style endpoints is painful. GateKeeper replaces them: a user's SSH key is their identity, and after connecting they get `http://127.0.0.1:8080/v1` locally with no token. Admins register providers (OpenAI, Anthropic, vLLM, SGLang, llama.cpp) and decide, in a visual flow editor, which user may use which **model**, when, how fast and with what priority. It reports cost and can limit money and tokens per month. One installation serves one organization or many (**tenants**, step 15). Target: one self-hosted server with one tenant of about 50 users, or a hosted service with up to 200 tenants; source-available, no SSO.

**Prior art (researched 2026-12-28):** no project combines SSH-key identity with per-model access control in one binary. Closest: Tailscale Aperture (needs a tailnet), Octelium (needs Kubernetes, own WireGuard/QUIC client). LiteLLM and many Rust gateways still issue bearer keys. The new part is the tunnel identity and the policy editor, so the proxy itself stays a thin pass-through with no format translation.

**Fixed requirements:** post-quantum, elliptic curves P-384 or larger, AES-256 on the client-to-server tunnel. Upstream encryption is not enforced: `http://` to local model servers is allowed.

**Consequence:** stock OpenSSH cannot connect. OpenSSH 10.7 and its master branch do not implement `mlkem1024nistp384-sha384` (checked in `kex-names.c`). GateKeeper's own client is therefore required. russh 0.67.1 supports everything needed.

## Approach

Steps are ordered. Each ends with a building tree and its own passing tests. Steps 1-7 are the server, 8-9 the web UI, 10 the desktop app, 11 the README. Step 10 depends only on steps 1-2 and can run in parallel with 3-9. Step 15 came after the first releases; the earlier steps already say what it changed.

### 1. Workspace and crypto profile

`git init`. Cargo workspace, edition 2024, `rust-version = "1.95"` (highest minimum among the dependencies, set by parking_lot), `rust-toolchain.toml` with `channel = "stable"`, `license = "PolyForm-Noncommercial-1.0.0"`, `publish = false` (the crates.io name `gatekeeper` is taken by a SOCKS proxy).

```
crates/gk-proto/     crypto profile, invite format, constants
crates/gk-policy/    policy engine; pure, no I/O, time passed in
crates/gk-client/    tunnel client library
crates/gatekeeper/   binary: server + CLI client
ui/                  npm workspaces: shared/, web/, desktop/ (desktop/src-tauri is a workspace member, not in default-members)
```

**Version rule: always the latest stable release, checked online, never from memory.** Add Rust crates with `cargo add <crate>` and npm packages with `npm install --save-exact --ignore-scripts <pkg>@latest`; do not type version numbers by hand. At the start of every step run `cargo update --verbose` (it lists crates held back from a newer release) and `npm outdated --prefix ui`, and move to any newer stable version. Never use alpha, beta, rc or dev releases. If a newer crate needs a newer Rust, raise `rust-version`. If an upgrade breaks the build, fix our code instead of pinning back. Run `cargo audit` and `npm audit --prefix ui` before finishing each step.

Latest stable versions, read from crates.io, npm, rust-lang.org and nodejs.org on 2026-12-28. None of russh, rusqlite, axum, hyper, reqwest, keyring, tauri, moka, rust-embed, toml, @xyflow/react, react, vite, recharts, shadcn or react-router has an open OSV advisory at these versions. Treat this table as a floor:

| Area | Versions |
|---|---|
| Toolchain | Rust 1.101.0 (the workstation has 1.100.1: run `rustup update stable`), Node LTS 26.15.1 |
| SSH, crypto | russh 0.67.1, aws-lc-rs 1.20.0, rustls 0.23.49, rand 0.10.5, base64 0.23.1 |
| HTTP | tokio 1.55.1, tokio-util 0.7.20, axum 0.8.9, hyper 1.13.1, hyper-util 0.1.22, http 1.6.0, http-body-util 0.1.5, tower 0.5.3, tower-http 0.7.1, reqwest 0.13.5, bytes 1.12.2, futures-util 0.3.34 |
| Data | rusqlite 0.44.0, serde 1.0.230, serde_json 1.0.157, indexmap 2.15.0, moka 0.12.16, arc-swap 1.9.5, jiff 1.1.1, toml 1.2.3 |
| App | clap 4.6.10, directories 6.0.0, keyring 4.2.0, rust-embed 8.14.0, tracing 0.1.45, tracing-subscriber 0.3.24, thiserror 2.0.27, anyhow 1.0.105, tempfile 3.27.0 (tests) |
| Desktop | tauri 2.13.1, tauri-build 2.8.1, tauri-plugin-autostart 2.7.0, tauri-plugin-notification 2.8.1, tauri-plugin-single-instance 2.5.5, tauri-plugin-updater 2.14.1, @tauri-apps/api 2.13.0, @tauri-apps/cli 2.13.1, @tauri-apps/plugin-autostart 2.7.0 |
| UI | react and react-dom 19.3.1, typescript 7.1.2, vite 8.4.6, @vitejs/plugin-react 6.4.0, tailwindcss and @tailwindcss/vite 4.3.5, shadcn 4.24.1, @xyflow/react 13.1.0, @dagrejs/dagre 3.1.5, @tanstack/react-query 5.109.0, react-router 8.5.5, recharts 3.11.3, lucide-react 1.96.0, vitest 5.1.2, @playwright/test 1.66.1 |

Features: russh `default-features = false`, `["aws-lc-rs","cipher-aes-gcm","kex-mlkem-nistp","key-mldsa","key-encryption"]`; reqwest `default-features = false`, `["rustls","http2","stream"]`; rusqlite `bundled`; serde_json `raw_value`; indexmap `serde`; moka `sync`; tauri `tray-icon`. russh must never go below 0.67.1: 0.67.0 fixed pre-auth denial-of-service advisories.

`gk-proto::crypto::preferred() -> russh::Preferred`, used by both client and server:

| Field | Value |
|---|---|
| `kex` | `kex::MLKEM1024NISTP384_SHA384` plus the four `kex::EXTENSION_*` names (ext-info and strict-kex, client and server) |
| `key` | `Algorithm::MlDsa87P384` only |
| `cipher` | `cipher::AES_256_GCM` only |
| `compression` | `compression::NONE` only (SSH transport layer; forwarded local connections use per-channel zstd framing on `gatekeeper-zstd:80`) |
| `host_key_certificates` | empty |
| `mac` | `Preferred::DEFAULT.mac` (unused with GCM) |

There is no setting that weakens this list.

Fingerprints everywhere use `HashAlg::Sha512`. Keys are created with `PrivateKey::random(rng, Algorithm::MlDsa87P384)` and stored in OpenSSH format.

**If** the trimmed feature list does not compile, use russh default features with the same `Preferred`.

### 2. Tunnel, storage, bootstrap, join

**SSH server** (`crates/gatekeeper/src/ssh.rs`). Own accept loop calling `russh::server::start_stream`, whose future ends the session when dropped; not `run_stream`, which detaches, and not `Server::run_on_socket`, which has no pre-auth limits.

- Pre-auth limits: 256 unauthenticated connections in total, 32 per IP (IPv6: per /64; a class behind one address joins at the same moment), 20 s from accept to authenticated (including `start_stream`), then drop. A join-only connection counts as unauthenticated until it closes, with the same 20 s limit, and is closed once it has sent more than 64 KiB on its channels in all, or any extended data. `accept()` errors: log, sleep 100 ms, continue.
- `server::Config`: `methods` = PublicKey only, `max_auth_attempts` 3, `max_channels` 256 (the server counts running channel tasks itself, because russh forgets a closed channel whose task still holds data; a join-only connection gets one), at most 16 connections per key, at most 512 open zstd channels per key across all its connections (more are refused with `ChannelOpenFailure::ResourceShortage` and audited as `tunnel.refused`), `inactivity_timeout` None, `keepalive_interval` 30 s, `keepalive_max` 3, `nodelay` true, `server_id` `SSH-2.0-GateKeeper`.
- `auth_publickey_offered` and `auth_publickey`: the SSH username is `<tenant>/<username>` or `service/<name>` (step 15) and names the database in which the key is looked up by fingerprint; accept only if its owner is enabled and has that username. SSH username `join` accepts any `ssh-mldsa87-p384` key but marks the connection as join-only.
- `channel_open_direct_tcpip`: accept only `gatekeeper:80` (plain HTTP/1.1) or `gatekeeper-zstd:80` (per-channel zstd) on a normal connection, or `join:80` (plain HTTP/1.1) on a join-only connection. Everything else gets `ChannelOpenFailure::AdministrativelyProhibited`. The server never opens a TCP connection on a client's behalf. Session, X11, streamlocal and reverse-forward requests are rejected.
- An accepted channel becomes `channel.into_stream()` wrapped in `InspectReader`/`InspectWriter` for wire byte counting, then (for `gatekeeper-zstd:80`) `gk_proto::compress::ZstdStream` (`STREAM_LEVEL = 1`, `SERVER_WINDOW_LOG = 15` / 32 KiB server encoder window, `CLIENT_WINDOW_LOG = 17` / 128 KiB client encoder window, `MAX_WINDOW_LOG = 17` / 128 KiB decoder maximum on both sides, isolated `CCtx`/`DCtx` per channel), and is served by hyper HTTP/1.1 (120 s idle/header read timeout that closes the stream cleanly as EOF without affecting running answers or event streams; 16 KiB max request line, headers and chunked trailers; 32 KiB read/write buffer limit) with the axum router. The request extension carries `Identity { realm, user_id, username, key_id, key_fingerprint, is_admin_key, conn_id, ip }`. This is the only source of identity; no header is trusted.
- A registry maps `conn_id` to `(user_id, key_id, CancellationToken)`. Disabling a user, deleting a key or changing its admin flag commits first, then cancels the token; the connection task tries `handle.disconnect(...)` for at most 500 ms and then drops the session future. After login the key row is read again once the connection is registered, so a disable cannot race with a login.

**Local-request guard** (middleware on every route). The tunnel port is reachable by web pages and local programs, so:

- `Host` must be `localhost`, `127.0.0.1` or `[::1]` (any port), or be listed in `extra_allowed_hosts`. Otherwise 403 `host_not_allowed`. This blocks DNS rebinding.
- If `Origin` is present it must equal `http://` + `Host`. Otherwise 403 `origin_not_allowed`. No CORS headers are ever sent.
- Non-GET requests under `/gatekeeper/api` must carry `x-gatekeeper-csrf: 1`.

**Storage** (`db.rs`). SQLite in WAL mode, migrations by `PRAGMA user_version`, foreign keys on. One writer thread fed by a channel; reads through `spawn_blocking`. Times are unix milliseconds. There is one database per tenant and one for the service (step 15). `schema/base.sql` is what each of them starts with, `schema/service.sql` what the service's has besides. Once a release contains them, every later change is a numbered migration file run after them. Data folders of versions before tenants are refused.

```sql
user(id, username UNIQUE, display_name, enabled, created_at, ends_at NULL)   -- username matches [a-z0-9._-]{1,32}, never 'join'; ends_at: access ends
user_key(id, user_id CASCADE, name, public_key, fingerprint UNIQUE, is_admin, created_at, last_used_at)
invite(id, user_id CASCADE, code_hash UNIQUE, is_admin, expires_at, used_at)
grp(id, name UNIQUE);  grp_member(group_id CASCADE, user_id CASCADE, PK both)
provider(id, name UNIQUE among own, service_id NULL UNIQUE, per_user_token DEFAULT 0, tokens_on_new_host NULL)   -- service_id: mirror of a global provider (step 15); 'delete' | 'keep'; NULL until the switch is first turned on
endpoint(id, provider_id CASCADE, name UNIQUE per provider, kind, base_url, api_key_enc NULL, auth_style, apis JSON, priority, weight, max_running NULL, enabled)
user_token(id AUTOINCREMENT, user_id CASCADE, provider_id CASCADE, token_enc, set_at, UNIQUE(user_id, provider_id))   -- id never reused: it names the token's value in caches
discovered_model(endpoint_id CASCADE, upstream_name, last_seen, PK both)
model(id, provider_id CASCADE, public_name UNIQUE among own, service_id NULL UNIQUE, display_name, description, published, price_in, price_cache_read, price_cache_write, price_out)
model_endpoint(model_id CASCADE, endpoint_id CASCADE, upstream_name, PK(model_id, endpoint_id))
policy(id TEXT, name UNIQUE, timezone, enabled, sort, version)
policy_block(id TEXT, policy_id CASCADE, kind, user_id/group_id/provider_id/model_id NULL CASCADE, settings JSON, x, y)
policy_edge(policy_id CASCADE, from_block CASCADE, to_block CASCADE, PK(from_block, to_block))
usage(id, ts, user_id, username, key_id, model_id, model_name, provider_name, endpoint_id, endpoint_name, api, status, error_code,
      queued_ms, duration_ms, ttfb_ms, tok_in, tok_cache_read, tok_cache_write, tok_out, cost_nusd, estimated,
      conn_id, ip, user_agent, bytes_in, bytes_out, global)   -- global: served by a global provider; no foreign keys; indexes on (ts) and (user_id, ts)
audit_event(id, ts, severity, kind, user_id, username, key_fingerprint, conn_id, ip, target, detail JSON, count, hash)   -- step 12; no foreign keys; never updated
audit_anchor(id, hash)      -- one row: last entry removed by retention
export_cursor(stream, last_id)
setting(key PRIMARY KEY, value JSON)   -- set in the web UI: public_address (service only), audit_retention_days, usage_retention_days, warn_percent; and last_purge, when retention last ran
```

A model has one set of prices, whichever endpoint serves it: integer micro-USD per 1M tokens, set by an admin in the web UI; `NULL` means not priced, `0` means free. Budgets are integer micro-USD, recorded costs integer nano-USD. No table or log line ever contains prompt or response text.

**Upstream API keys** are encrypted at rest with AES-256-GCM (aws-lc-rs, random 96-bit nonce prefixed; associated data: `service`, or `tenant` and the tenant id as big-endian i64, then the endpoint id). The 32-byte key lives in `data_dir/master.key`. The API never returns a stored key, only `has_api_key: true`. An API key or user token is trimmed, not empty, at most 8,192 bytes and valid as a header value, else 400 `invalid_request` "A key or token is empty, too long or has characters that cannot be sent."

**Per-user tokens.** An admin can mark a provider **Per-user token required** (`provider.per_user_token`, off by default), so that a system such as LiteLLM behind it can track usage and set limits per person:

- While the switch is on, every request of a user to this provider carries that user's own token instead of the endpoint's API key. The endpoint's key serves only discovery and Test; it is never a fallback for a user. One token per user and provider, for all endpoints of the provider; a user still needs a policy path, and an endpoint with authentication `none` gets no token.
- An admin sets or removes the token of any user; a user sets or removes their own, with any of their keys, for providers a policy lets them reach. The last change wins. No token can be written while the switch is off (404 `not_found`). Turning the switch off keeps the stored tokens, unused and not listed; removing one still works.
- Tokens are sealed like API keys, with the associated data of its database (as above) and `user-token` followed by user id and provider id as big-endian i64. The API never returns a token. A token that cannot be opened counts as not set and is logged by user and provider id only. Replacing a token deletes its row and inserts a new one: the row id, never reused, identifies the token's value.
- **New host.** An endpoint write (create or update, also of a disabled endpoint, also while the switch is off) that brings a scheme, host and port that no endpoint of the provider had just before is a new host. `provider.tokens_on_new_host` says what then happens to the provider's stored user tokens: `delete` (all of them) or `keep` (they are sent there). It is required when the switch is first turned on and never changes again; before that it is `null`, and without a stored choice tokens are deleted. The effect happens in the same transaction and is written into the endpoint's audit entry with severity warning.

**Config** `gatekeeper.toml`: `listen` (`0.0.0.0:2222`), `data_dir`, `public_address` (required; host and port that clients reach, written into invites; a value saved in the web UI wins over it), `timezone` (`UTC`), `extra_allowed_hosts` (`[]`), `max_body_mib` (64), `upload_memory_mib` (optional; default is the larger of 2048 and 4 x `max_body_mib`, at least `max_body_mib` when set; not written by `init`), `session_idle_minutes` (60), `audit_file` (`<data_dir>/audit.jsonl`, empty = off), `audit_file_max_mib` (100), `audit_file_keep` (10).

**CLI**

| Command | Effect |
|---|---|
| `gatekeeper init --config F --public-address H:P --organization NAME [--tenant SLUG] --admin NAME` | Creates config, host key, master key, the service's database with the service admin NAME, and the first tenant (SLUG by default made from the organization's name); prints one invite, for the service admin. Refuses if the data folder has a database. Secret files 0600 on Unix |
| `gatekeeper serve --config F` | Runs the server |
| `gatekeeper invite TENANT/NAME [--admin] --config F` | New invite on the server host for a user of a tenant, or with `service/NAME` for a service admin; recovery path for a lost admin key. Creates a user who does not exist, without groups and within the tenant's quota, and says so |
| `gatekeeper audit verify --config F` | Checks the hash chain of the service's audit log and of every tenant's; names the first broken entry of each, goes on after a broken log or a database that cannot be opened, and exits non-zero at the end |
| `gatekeeper join INVITE [--profile P] [--dir D]` | Creates a key, registers it, saves a connection called P (default: the tenant's slug, `<host>-service` for the service, with `-admin` for a tenant's admin key) in D (default: `gatekeeper` in the user's configuration folder). A seat code asks for first name, last name and login name, or takes `--first-name`, `--last-name` and `--username`; without a terminal a missing one ends the command before anything is registered |
| `gatekeeper connect [--profile P] [--dir D]` | Runs the tunnel in the foreground, for headless machines and tests; P is needed when there are several connections. Without a terminal, both read the passphrase as one line of standard input |

**Invite:** `gk2_` + base64url of JSON `{h: host, p: port, f: host-key SHA-512 fingerprint, t: tenant slug or "service", c: 32 random bytes}` and, for one person, `{u: username, a: is_admin}`; without `u` it is a seat code (step 15). The server stores only SHA-384 of the code. An invite for one person is valid once, for 72 h. `gk1_` is refused with "this invite is from an older version of GateKeeper, ask for a new one".

**Join flow:** the client connects with the host key pinned to `f` and a throwaway key, authenticates as `join`, opens `join:80` and sends `POST /join/preview {tenant, code}`; the answer `{organization}` (`null`: the service) is shown as "You are joining <organization>" before anything is registered. Then it generates the real key and, on a new connection that this key authenticates (a join-only connection lives 20 s, too short for typing), sends `POST /join {tenant, code, key_name, person}`. The server binds that key, uses up the invite or a seat in the same transaction, and returns `{login, is_admin}`. `person` is `{first_name, last_name, username}` for a seat code, else `null`. Bad, used, closed or expired codes, codes of an unknown, suspended or ended tenant, and codes for a disabled user, all return 400 `invalid_invite`; a disabled user's code stays unused. A seat code also knows 409 `name_taken` and 409 `quota_reached`; both use no seat. Limits: 5 **failed** attempts per minute per IP (IPv6: per /64) and 60 refused joins with a working code per code and minute, then 429. While the server's pre-auth limit is full the client tries again for up to 15 s, but never after it has sent the code of a `POST /join`.

**Admin is a property of a key.** For an admin invite the client requires a passphrase, stores the profile separately (default local port 8081) and never offers to remember that passphrase.

**`gk-client`:** `Profile { id, name, server_host, server_port, host_fingerprint, username, key_path, bind_addr, bind_port, is_admin, connect_on_start }` in `<config dir>/gatekeeper/client.toml`, keys in `keys/` beside it; `client.lock` guards changes to the file. States: `Disconnected, Connecting, Connected, Reconnecting{attempt, next_in}, Failed{reason}`.

- The local listener binds first and stays bound while reconnecting. A connection arriving while the tunnel is down waits up to 30 s, then receives a plain `HTTP/1.1 503`.
- Each local TCP connection opens one `direct-tcpip` channel to `gatekeeper-zstd:80` and copies both ways through `ZstdStream` (one zstd frame per direction); when the server has answered and closed, the rest of an upload is drained so that the answer is readable. At most 255 local connections at once, so that one channel of the server's 256 stays for the client's own requests; more wait in the listen backlog. The client never parses what local programs send. It speaks HTTP only on channels it opened itself: joining on `join:80` (never compressed), and following the monthly limits (step 15), which keeps one plain `Events` channel open on `gatekeeper:80`.
- Backoff 1, 2, 4 ... 30 s with jitter; it starts over only after a session of at least 30 s. Keepalive every 15 s, 2 misses means reconnect. A connection that takes no data for 60 s, or a server that sends more than 64 MiB while it takes none, also means reconnect.
- Wrong host key, rejected login or a server without the required algorithms (such as a plain OpenSSH server): `Failed` with the reason, no retry. A connection lost during login (russh reports a failure with empty `remaining_methods`) is a reconnect, not a rejection. Port in use: `Failed` with "Port N is already in use".

### 3. Pass-through proxy

Routes: `POST /v1/chat/completions`, `/v1/completions`, `/v1/responses`, `/v1/messages`, `/v1/messages/count_tokens`, `/v1/embeddings`, `/v1/rerank`; `GET /v1/models`, `/v1/models/{id}`; `HEAD /api/hello` returns 200 (Claude Code probe). Other `/v1/*` paths return 404 `unsupported_endpoint`. An attempt to open a WebSocket gets 426, on which Codex falls back to HTTP at once. Query strings are forwarded.

**Body.** Validate the full JSON body in one pass and forward validated duplicate-free bodies as `application/json` (never the client's content type; a `charset` could make a server read other names than were checked) with only `model` and (when needed) `stream_options.include_usage` spliced in — returning the validated bytes unchanged when neither needs modification — and re-serialise from a deduplicated map whenever duplicate keys or escaped decided keys appear. Bodies are held for retries until the endpoint answers. Memory for held bodies is bounded per user (256 MiB, or `max_body_mib` if larger), per tenant (half of `upload_memory_mib`, or `max_body_mib` if larger) and across the server (`upload_memory_mib`), taken in that order — upfront for bodies with a known length, or starting at 1 MiB (capped at `max_body_mib`) and doubling as bytes arrive for unknown-length bodies, with growth waiting at most 10 s for the user, tenant or server budget before returning 503 `server_busy` (`retry-after: 5`) — and given back when the body is sent and no retry can need it, or else when the request is over. An endpoint that answers early can read on until its answer ends; a body that it has not read by then, or when the try fails, the client leaves or another endpoint is asked, is taken back. A body that is sent changed, such as under another model name, is held in both forms while it waits for the answer, so up to twice that memory is used. Up to 256 KiB a body goes out whole, zero-copy (and once handed off in full, ending the try drops the request immediately instead of waiting up to 1 s). Larger bodies are sent in copies of at most 192 KiB with up to 2 in flight (at most 384 KiB uncounted, staying below hyper's 408 KiB HTTP/1 write buffer), and the last byte alone after prior pieces drain; the connection is closed when it is taken back. Two things can outlast the request until the endpoint reads or hangs up: an HTTP/1 connection to which all but the end of the body (the last byte, or up to 256 KiB over TLS and of a body that is not larger) was already written, and over HTTP/2, once the answer has begun, the stream with at most two copies. Waiting for the tenant or server budget ends after 10 s with 503 `server_busy` (`retry-after: 5`). While a body is read, the first non-empty frame must arrive within 5 s, and after that every 30 s must bring at least 256 KiB or its end, else 400 `invalid_request`. Decoded request bytes are also limited per user to 64 MiB/s with a burst of 512 MiB (or twice `max_body_mib` if larger), charged before JSON parsing regardless of the answer, each received piece (at least one per HTTP chunk) as 128 bytes more than it has, with 429 `rate_limit_exceeded` and `retry-after` beyond the burst. Nested values stay byte-identical, which Claude thinking signatures and prompt caches need, and duplicate `model` keys cannot bypass the access check. Some servers (Go, for example Ollama) match keys without regard to case, so a top-level key that differs from a field GateKeeper decides on only by case is 400 `invalid_request`, and so is a key with characters outside ASCII and a body with more than 1,000 top-level keys. The keys inside `stream_options` follow the same rules. Fields that choose another model or adapter at the provider (`models`, `fallbacks`, `preset`, `plugins`, `lora`, `lora_path`) are 400 `unsupported_parameter`, because they would go around the policy, and so is Anthropic's `thread`, which continues a conversation stored under a key that users may share. The same goes for any nested object, at any depth, with a `model` key (in any case): that is how server-side tools name a second model, in `tools`, in Responses `input` items and in Anthropic message blocks. An object whose `type` starts with `openrouter:` is refused too, because OpenRouter's server tools run other models without naming them. Not searched is free-form JSON that no provider interprets: the values of `parameters`, `input_schema`, `output_schema`, `schema`, `json_schema`, `guided_json`, `structured_outputs`, `chat_template_kwargs`, `input_examples`, `arguments`, `metadata`, `client_metadata` and `svg_usage`, and a nested `input` that is an object (the arguments of a tool call). An object with the private key by which `serde_json` marks raw JSON is 400 `invalid_request` everywhere, also in these values (`docs/architecture.md` G1). An `image_generation_call` item may keep its own `model`: it records a past call, and clients send it back. Only these keys change: `model` becomes the endpoint's upstream name; for streamed chat and completions `stream_options.include_usage` is set to true. If the client had not asked for usage, drop the extra final event (empty `choices`, non-null `usage`).

**Request headers.** Forward all except: `authorization`, every header whose name ends in `api-key` or `api_key` (such as `x-api-key`, `x-litellm-api-key`, `x-goog-api-key`, `litellm_user_api_key`), `ocp-apim-subscription-key` and `x-litellm-claude-connection-token` (a system behind the endpoint could take one of these instead of the credential GateKeeper adds), `cookie`, `host`, `content-length`, `content-type` and `content-encoding` (the body is GateKeeper's own JSON; a compressed one is 400), `accept-encoding`, `origin`, `referer`, `openai-organization`, `openai-project`, `forwarded`, `x-forwarded-*`, `proxy-*` and hop-by-hop headers. Then add the credential by the endpoint's `auth_style` (`bearer`, `x-api-key` or `none`): the endpoint's own API key, or for a provider with per-user tokens (step 2) the calling user's token. No path sends the endpoint's key on behalf of a user of such a provider.

**Response.** Status, headers (minus hop-by-hop, `set-cookie`, `access-control-*`, and what names the upstream or its account: `location`, `openai-organization`, `openai-project`, `anthropic-organization-id`) and body pass through unmodified (step 15 has the exceptions for global models), including upstream error bodies, `retry-after`, `x-should-retry` and SSE pings. Bytes are forwarded as they arrive while a copy feeds the usage parser. If the client disconnects, the upstream request is dropped immediately, unless only its usage is still to come. That is so when the last event says that the text is complete: `response.output_text.done`, `response.content_part.done` or `response.output_item.done`, and for chat and completions a chunk in which every choice has a `finish_reason`. Then the upstream is read on for at most 5 s and 1 MiB, with its slot and permit still taken; more text, the end of the server or the deletion of the tenant ends that at once. At most 16 answers of a user and 1,024 of the server are read on at once; any other is dropped like the rest. (Messages sends its usage with the stop reason.)

**Upstream client:** connect timeout 10 s, read (idle) timeout 900 s, no redirects, no system proxy; 8 clients per pool, picking the one with the fewest running requests and the first of several, so requests one after the other reuse one connection and parallel ones are spread (each client keeps up to 32 idle connections per host; HTTP/2 2 MiB stream window and 16 MiB connection window). TLS uses rustls defaults, which already prefer post-quantum exchange.

**Responses API ownership.** Unless a provider requires per-user tokens, all users share one upstream key, so stored responses must not leak between them. Keep `response_id -> (user_id, endpoint_id, whether it is the service's, its input and output tokens, reported or else estimated)` in memory (moka, 24 h, 100k entries). `previous_response_id` is accepted only if the entry belongs to the same user, and then forces that endpoint; otherwise 400 `previous_response_not_found`. Requests with `background: true`, `conversation` or `request_id` get 400 `unsupported_parameter`; the last one lets a client choose the id of the stored response (vLLM, SGLang) and so take over another user's.

**Endpoint kinds**

| `kind` | Default base URL | Auth | `apis` |
|---|---|---|---|
| `openai` | `https://api.openai.com/v1` | bearer | chat, completions, responses, embeddings |
| `anthropic` | `https://api.anthropic.com/v1` | x-api-key | messages |
| `vllm`, `sglang`, `llamacpp` | none | bearer if a key is set, else none | all six: chat, completions, responses, messages, embeddings, rerank |
| `custom` | none | chosen | chosen |

`base_url` always includes `/v1`. A stored API key belongs to the scheme, host and port it was entered for: an update that changes one of them must send the key again (or `null`), else 400 `invalid_request`. Otherwise an admin session could send a write-only key to any address. For `anthropic`, add `anthropic-version: 2023-06-01` to discovery calls and to requests that lack it.

**Discovery.** Every 5 minutes and on demand, `GET {base_url}/models` (with `?limit=1000` for `anthropic`, whose default page has 20 entries) per enabled endpoint, upserting `discovered_model`; discovery and Test always use the endpoint's own API key. On-demand discovery and Test share the concurrency limit of per-token model lists (16 per realm, 32 for all; more wait, and a discovery that has started finishes storing its models even if the caller leaves). Discovery and the test of an endpoint whose stored key cannot be opened (another `master.key`) answer 400 and ask for the key; unless its provider requires per-user tokens, the endpoint is out of use for requests until then. A discovered model is never usable until an admin publishes it as a `model`. The publish form proposes the upstream name as `public_name`, or `<provider>/<name>` if that is taken.

`GET /v1/models` lists published models the user has any policy path to, regardless of the current time window: `{object:"list", data:[{id, object:"model", created, owned_by: provider, display_name, description}]}`. This satisfies both OpenAI clients and Claude Code discovery. For a provider with per-user tokens:

- **Missing token.** Without a usable token of the user, the provider's models are absent from `/v1/models`, `/me/models` and the skill file. A request or `GET /v1/models/{id}` gets 403 `user_token_required` with the text "The provider <name> needs your own token. Set it on the Models page of GateKeeper." Without a policy path it stays 404 `model_not_found`. Audit: `access.refused`, reason `no_token`.
- **Lists per token.** `/v1/models`, `/me/models` and the skill also hide a model when at least one enabled endpoint that serves it answered `GET /models` for the user's token without its upstream name, and no enabled endpoint of the model may still have it. A list is unknown after an error, an incomplete answer (`has_more`), more than 5 s or without authentication; an unknown list hides nothing. Lists are fetched when asked for, at most 8 at once, only from endpoints of models the user can reach, and kept 5 minutes (unknown ones too), 64 MiB in total. An answer waits at most 5 s for all its lists together: one that is not there by then counts as unknown for this answer only, and a request already sent goes on for the next answers. This is visibility only: a request for a hidden model is sent and the provider decides. Requests, `GET /v1/models/{id}`, the access review and the missing users of a provider never look at lists.

**Errors.** OpenAI shape `{"error":{"message","type","param":null,"code"}}`, or on `/v1/messages*` Anthropic shape `{"type":"error","error":{"type","message"}}`.

| Case | Status | Code | Anthropic type |
|---|---|---|---|
| Model unknown **or** not allowed (same text) | 404 | `model_not_found` | `not_found_error` |
| Provider requires a per-user token and the user has none; message names the provider | 403 | `user_token_required` | `permission_error` |
| Outside time window; message names the next opening | 403 | `outside_time_window` | `permission_error` |
| A monthly limit is used up; message names the limit and when the month ends | 403 | `monthly_limit_reached` | `permission_error` |
| Requests per minute, or too many request body bytes sent in a short time | 429 + `retry-after` | `rate_limit_exceeded` | `rate_limit_error` |
| Too many running | 429 + `retry-after: 2` | `concurrency_limit_exceeded` | `rate_limit_error` |
| Endpoints full and no slot within the queue time, or the queue is full | 429 + `retry-after: 5` | `endpoint_busy` | `rate_limit_error` |
| No endpoint of the model speaks this API | 400 | `unsupported_api` | `invalid_request_error` |
| All endpoints down | 503 + `retry-after: 10` | `no_endpoint_available` | `api_error` |
| Tenant or server request-body memory budget full for 10 s | 503 + `retry-after: 5` | `server_busy` | `api_error` |
| Bad JSON, stalled body or missing `model` / body too large | 400 / 413 | `invalid_request` / `request_too_large` | `invalid_request_error` / `request_too_large` |

### 4. Load balancing with session pinning

A **provider** is a pool of one or more endpoints. A model belongs to one provider and may be served by several of its endpoints, each with its own upstream name. Failover to another vendor is done by adding that vendor's endpoint to the same pool at a lower priority. Priority 0 is tried first.

**Session key**, first match wins:

1. header `x-claude-code-session-id`
2. headers `session-id`, `session_id`, `thread-id`, `conversation_id`, `x-session-id`, `x-session-affinity`, in that order (Codex, OpenCode)
3. body `prompt_cache_key`
4. SHA-256 over `system` or `instructions` plus every message up to and including the first user message. Chat APIs resend this prefix each turn, so it is stable.

Embeddings, rerank and `/v1/completions` have no session. The pin map is `(tenant, user_id, model_id, session key) -> endpoint_id`, moka with idle expiry `session_idle_minutes`. The pin fixes endpoint and upstream model together.

**Choosing:** use the pinned endpoint if it is enabled and healthy. Otherwise take the lowest priority number that has a healthy endpoint speaking this API, pick the smallest `(in_flight + 1) / weight`, break ties by rendezvous hash of the session key, and store the pin.

**Failure handling, only before response headers were received:**

- Connect error, a connection that breaks before any answer (an idle one the server had just closed), or 502/503/504: retry the same endpoint once after 250 ms. If it fails again, move to the next endpoint and move the pin. The session stays there and does not bounce back. At most 3 endpoints per request.
- 429 or 529: a pinned session gets it passed through unchanged, because moving would discard its cache. An unpinned request tries another endpoint first.
- Any other status passes through.
- After 3 consecutive connect or 502/503/504 failures an endpoint is unhealthy for 30 s, then one trial request is allowed. When every endpoint failed the client gets GateKeeper's own 503, or a 429 or 529 that an endpoint sent before. An endpoint that gives no answer within the read timeout is not asked again.

**Capacity and queue.** An endpoint may have `max_running`, the number of requests it serves at once (`null` = unlimited); it suits vLLM, SGLang and llama.cpp servers. A full endpoint is not unhealthy:

- A pinned session waits for its own endpoint, because moving would lose its cache. Any other request takes a free endpoint of the priority number chosen above, and waits when all of them are full. It never spills over to a higher priority number just because the lower one is busy.
- Waiting requests of a tenant are served by priority class, `high` before `normal` before `low`, and in order of arrival within a class; step 15 has the order between tenants. A freed slot goes straight to the first waiting request that can use that endpoint.
- A request waits at most 30 s in total, also across failover, and at most 256 requests of a tenant wait per provider (step 15 has the limit for all tenants together); beyond either limit it gets `endpoint_busy`. A client that disconnects leaves the queue.
- A waiting request already holds its policy permit, so it counts as running for its user and one user cannot fill the queue.
- When an unpinned request tries another endpoint after a 429 or 529, it does not wait: with no free endpoint it gets the upstream answer.
- `count_tokens` neither takes a slot nor waits.

### 5. Policy engine (`gk-policy`)

A policy is a graph: **subject** (user or group) -> **provider** -> **model**. Block settings:

```jsonc
{ "rpm": null | "unlimited" | 60,              // null = inherit
  "concurrency": null | "unlimited" | 4,
  "windows": null | "any" | [{ "days": ["mon","fri"], "from": "08:00", "to": "18:00" }],
  "qos": null | "high" | "normal" | "low",      // null = inherit; "normal" if nothing sets it
  "budget": null | "unlimited" | 50000000,      // micro-USD per calendar month
  "tokens_in": null | "unlimited" | 1000000,    // per calendar month: uncached, cache read and cache write together
  "tokens_out": null | "unlimited" | 1000000,   // per calendar month
  "all_models": false,                          // provider blocks only
  "counting": "per_member" }                    // group blocks only; or "shared"
```

**Graph rules** (400 `invalid_policy` with the block id): only subject->provider and provider->model edges; a model block has at most one parent, of the model's own provider; a model appears once per provider block; a user or group appears once per policy; a subject may not link to two blocks of the same provider in one policy. Provider blocks may have several subjects. Unlinked blocks are saved but grant nothing. A block with more than 100 time windows is refused in the same way; a stored policy that has one stays in force until it is saved again.

**Access:** a path exists if the model block is linked under the provider block, or the provider block has `all_models: true` (covers all published models, including later ones). No path means no access. There are no deny rules.

**Limits on a path**

- `rpm`, `concurrency`, `windows`, `qos`, `budget`, `tokens_in`, `tokens_out`: each on its own, the value nearest the model wins. If nothing sets it, unlimited, or `normal` for `qos`.
- A counter belongs to the block that set the value and is shared by everything below it that does not override it. Its scope is `user:<id>`, or `group:<id>` when the path enters through a group with `counting: "shared"`.
- **Monthly limits** (`budget`, `tokens_in`, `tokens_out`) are one mechanism. A request is refused when what was used has reached the limit; running requests finish, so the overshoot is what was running. A request counts in the month it was admitted, in the policy's timezone. A raised limit works at once. A limit set in mid-month, or moved to another block, counts from then on. Money weighs the token kinds by price; the token limits are for models priced 0, which spend nothing. Step 15 says how the count survives a restart.

**Several paths for one user and model:** a path from the user's own block replaces all group paths, so an individual setting can tighten or loosen a group's. Otherwise group paths are tried in order of policy `sort`, then block id, and the first one that admits is used and charged. If all refuse, return the refusal with the shortest wait.

**Time windows** use the policy's IANA timezone (required; the editor preselects the browser's zone). The server's `timezone` is for usage reports. `to <= from` crosses midnight and belongs to the start day. Where a clock change skips a window's start or end, the jump takes its place; a repeated hour counts the first time. An unknown timezone is refused when a policy is saved. Requests already running are not cut off.

API: `Engine::compile(&PolicySet) -> Compiled` and `Compiled::admit(&Counters, user, model, assigned, now) -> Result<Permit, Denial>`. `Compiled` keeps the blocks, links and group memberships of the enabled policies, so it grows with what is stored and never with groups times models. The paths of a user to a model are worked out when asked for; up to 16 of them `admit` finds without the heap. The server holds `ArcSwap<Compiled>`, replaced after any policy, group, user or model change. `Counters` are sharded across 64 mutexes locked in ascending shard order so check-and-take and finish-and-release are atomic without deadlocks. Check order: window, concurrency, monthly limits, RPM, each for the policy and for the assignment of a global provider (step 15); everything is checked before anything is counted. A refusal by the assignment ends the search, because every path has the same one. RPM is an exact sliding 60 s log; showing a limit never changes a counter. Dropping `Permit` frees the concurrency slot. `Counters` survive a policy reload because they are keyed by block id.

`/v1/messages/count_tokens` needs access and an open window, but consumes no RPM, concurrency or monthly limit.

### 6. Usage and cost

Normalise usage to `{input_uncached, cache_read, cache_write, output}`:

| API | Source |
|---|---|
| chat, completions | `usage` object or final chunk; cached = `prompt_tokens_details.cached_tokens`, written = `prompt_tokens_details.cache_write_tokens`, both subtracted from `prompt_tokens` |
| responses | `response.usage` in `response.completed` / `response.incomplete` / `response.failed`, or the JSON body; cached = `input_tokens_details.cached_tokens`, written = `input_tokens_details.cache_write_tokens`, both subtracted |
| messages | `message_start.message.usage`, overwritten by the latest `message_delta.usage`; `input_tokens` already excludes cache |
| embeddings, rerank | `usage.prompt_tokens`, else `usage.total_tokens` |

`cost_nusd = ceil(sum(tokens * price) / 1000)`, using the model's prices from when the request was admitted; a missing price counts as 0 and the model is reported as unpriced (step 7), because its cost is incomplete. The SSE parser buffers at most 1 MiB per event and skips larger ones.

If an answer ends without usage (client disconnect, server without usage support), estimate tokens as request bytes / 4 and emitted text bytes / 4, and set `estimated = 1`, so reports do not miss aborted requests. Media in the request count 2,000 tokens each, plus 1 per 400 bytes, instead of bytes / 4. A string is media if it is the value of a nested `data`, `file_data`, `url` or `image_url` field (not at the top level) outside schemas, tool arguments and metadata, and base64 to its last byte (with `=` padding only as at most two trailing characters, never padding alone): as a `data:` URL, or under `data` and `file_data` also alone when at least 64 decoded characters long. The input of a request with `previous_response_id` is at least the tokens kept for that response (step 3). A request for which no connection to an endpoint was made costs nothing.

On completion one `usage` row is stored per admitted request, whatever ended it. Its place in a bounded queue (65,536, which is also the most requests that can run at once) is reserved before the request is admitted, and a writer stores many rows in one transaction, so that a flood of requests waits instead of delaying the changes of an admin. `error_code` is GateKeeper's own code, `client_closed` (status 499; not if the answer ended within the time it was read on), `upstream_error` (the endpoint answered 400 or above) or `upstream_disconnected` (it broke off after the head). A `count_tokens` call has a row too, with zero tokens and cost, so that it can be audited; reports leave it out. Of a JSON answer at most 1 MiB is kept for reading the usage, with large values such as embeddings left out.

### 7. Management API

JSON under `/gatekeeper/api`; `ui/shared/src/api.ts` with its golden fixtures is the wire contract. `/admin/*` returns 403 `admin_key_required` unless `identity.is_admin_key`. `/service/*` returns 403 `service_admin_required` to a tenant's connection.

Conventions: `POST` creates, `PUT` updates, both return the stored resource; `DELETE` returns 204. Keys live at `/admin/users/{id}/keys/{key_id}`. A username and the provider of an endpoint or model never change after creation. The server creates a policy's id, the client its block ids. An endpoint test answers `{reachable, status, duration_ms, not_public}`, a discovery the endpoint.

- User: `GET /me` (with `role` `user`, `admin` or `service` and the organization), `/me/budgets` and its stream `/me/budgets/events` (step 15), `/me/models` (with effective limits and current use, written out one model at a time), `/me/usage?from&to&bucket=hour|day`, `/me/keys`, `/me/tokens` (below).
- Admin CRUD: `/admin/users`, `/users/{id}/keys` (including pasted public keys; only `ssh-mldsa87-p384` accepted, else 400 `unsupported_key_type`), `/users/{id}/invites`, `/users/{id}/tokens` (below), `/groups` (`POST` takes `{name, user_ids}`; `PUT /admin/groups/{id}` takes `{name, add_user_ids, remove_user_ids}`, where adding a member or removing a non-member again is no error and the same user in both lists is 400 `invalid_request`), `/providers`, `/endpoints` (+ `POST /{id}/test`, `POST /{id}/discover`), `/models`, `/policies`.
- **Providers** carry `per_user_token` and `tokens_on_new_host` (step 2). `POST` and `PUT /admin/providers` take `{name, per_user_token, tokens_on_new_host}`, all three required (a missing one is 400 `invalid_request`), and apply them in one transaction. With a stored choice another value (also `null`) is 400 "What happens to user tokens on a new host cannot be changed."; without one, turning the switch on needs a choice (400 "Choose what happens to user tokens on a new host.") and a choice without the switch is 400 "This choice belongs to a provider that requires user tokens." Each provider in `GET /admin/providers` lists in `tokens_missing` (by username) the enabled users that have a path to one of its published models and no usable token; the list is empty while the switch is off.
- **User tokens.** `GET /me/tokens` and `GET /admin/users/{id}/tokens` answer `[{provider_id, provider, has_access, set_at}]` by provider name for the providers with the switch on; `has_access` says whether the user has a policy path to one of the provider's published models, `set_at` is `null` without a usable token. Under `/me` only providers with access or a stored token are listed. `PUT …/tokens/{provider_id}` with `{token}` stores the token (step 2) and answers that object; 404 `not_found` for an unknown user or provider, a switch that is off, and under `/me` a provider without access. `DELETE …/tokens/{provider_id}` answers 204, 404 without a stored token. `POST …/tokens/{provider_id}/check` asks, now, each enabled endpoint that serves a published model of the provider and takes a credential for `GET /models` with the token: any 401 is `refused`, else any complete or incomplete list is `accepted`, else `unknown` (also without such an endpoint). The server fetches at most 16 lists with users' tokens at once, for all users together; more wait, and the 5 s of a list (step 3) start with its turn. It answers only `{outcome}`, never the provider's text, refreshes the kept lists (step 3), and is 404 without a usable token.
- **Own changes.** Changes and checks under `/me` run like admin changes (below), but need only that the acting key still exists and its user is enabled, else 404 `not_found`. At most 20 per user and minute, then 429 `too_many_changes` with `retry-after: 60` and the text "Too many changes. Try again in a minute." Admin routes have no such limit.
- `PUT /admin/policies/{id}` takes the whole graph plus `version`; a stale version returns 409 `policy_changed`. Deleting a user, group, provider or model removes its blocks and raises the version of the policies that had one. Block ids are client-generated UUIDs and stay stable, so running counters survive edits.
- **Prices:** each model of `GET /admin/models` carries its four prices and `unpriced: true` when input or output has none. `PUT /admin/prices` takes `[{model_id, price_in, price_cache_read, price_cache_write, price_out}]`, applies all rows in one transaction and answers all models; it is the only writer of prices. Negative or non-integer values, an unknown or a repeated model return 400 `invalid_price` naming the row. New prices apply to requests starting from then on, without a restart; recorded costs never change.
- `GET /admin/usage?from&to&bucket&group_by=user|model|provider`. A usage report covers at most 4,000 hours or days and leaves empty ones out.
- A display name is trimmed, at most 100 characters, without characters unsafe to display; it may be empty. Management bodies are at most 2 MB.
- A change reads the acting key again in its transaction, commits, closes the connections it affects, comes into force and answers, in a task the request does not own. The connection it came through (an admin disables or demotes themselves) is closed 500 ms after the commit, so that the answer is sent first.
- At most 4 usage reports and access-review database reads are worked out at once per tenant (8 across the server), and separately at most 4 lists of a user's monthly limits (step 15) per tenant (8 across the server), so limit-event fanout cannot stall usage reports; others wait. What is written out one model or path at a time is sent in pieces of about 16 KiB, and other work runs after each. All answers under `/gatekeeper/api` carry `nosniff` and `no-store`. A model's description is one line of at most 1,000 characters.
- The last admin key cannot be deleted or demoted, nor its owner be disabled or given an access end date: 409 `last_admin_key`.
- `GET /admin/audit?from&to&kind&severity&user_id&ip&before&limit` (newest first, at most 200 per page) and `GET /admin/audit.jsonl` with the same filters; `GET /admin/access-review` and `.csv` (step 12, written out one path at a time after the database read, whose moment is `generated_at`). Each model path of the review says `token_missing`: the provider requires per-user tokens and the user has no usable one.
- `GET /admin/settings` and `PUT /admin/settings`: `{audit_retention_days, usage_retention_days, warn_percent}` (1-99, default 80); the service's (`/service/settings`, step 15): `{public_address, audit_retention_days}`; `PUT` changes only the fields it is sent, in one transaction. `public_address` is `host:port` or `null` for the config file's value; the periods are whole numbers from 30 to 3650; anything else is 400 `invalid_request`. The answer adds the config file's address and how many entries each period would remove at the next purge. `GET` with every period of the realm as query parameters is a read-only preview for those values, with the same limits; the confirmation dialog uses it before saving.

### 8. Web UI

React + TypeScript + Vite + Tailwind + shadcn/ui, TanStack Query, react-router, recharts, at the versions from step 1. Exact versions in `package.json`, committed lockfile, install with `npm ci --ignore-scripts`. Built with base `/gatekeeper/`, embedded by rust-embed; `gatekeeper/build.rs` fails with a clear message if `ui/web/dist` is missing (added together with the embedding, so server steps build without the UI). CSP `default-src 'self'; style-src-elem 'self' 'unsafe-inline'; img-src 'self' data:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'`: inline `<style>` only, which Sonner and Radix need; plus `nosniff` and `referrer-policy: no-referrer`. HTML is `no-store`, assets are `immutable`. `/` and `/gatekeeper` redirect to `/gatekeeper/`. `/gatekeeper/admin*` returns a 403 page explaining the admin profile when the key is not an admin key, and the attempt is audited as `admin.denied`. Light and dark follow the system.

- **Visual language**, as CSS variables in `ui/shared` with a dark and a light set: flat tonal layers and 1px hairlines, no shadows or gradients; system font stack, 13px body, nothing below 11px; 32px controls, 6px control and 10px card corners; one blue accent for selection, primary action and the main series; amber, red and green only for state; fixed colours for input, output, cache read and cache write; tabular figures, numeric columns right-aligned, units muted. Motion is state feedback only and stops under `prefers-reduced-motion`. No web fonts or external assets.
- **User pages:** Overview (the monthly limits that count the user, on an admin key also the organization's, with their use and when the month ends; own requests, tokens, cost over time), Models (allowed models, limits, current use, priority class, and the user's provider tokens, below), Connect (copy-ready snippets using the browser's own host and port), Keys (read-only).
- **Provider tokens.** One list, the same on the user's Models page (card "Provider tokens" above the models) and in the admin's user sheet (section "Provider tokens" below Keys); hidden when empty. A row without a token shows the provider, a warning badge "token missing" and a password field "Token for <provider>" with "Save"; on the own page with the text "<provider> needs your own token. Until you set it, its models are not listed and requests to it are refused." A row with a token shows "Set <date>" and "Check", "Replace" (the same field, with "Cancel") and "Remove" (confirmation "Requests to <provider> are refused until a new token is set."). A row without access says "No policy gives access to this provider now." The field is empty after saving and when it goes away; a server error stands at the field and keeps the text. After saving, Check runs by itself and its outcome is a toast: "<provider> accepts the token", "<provider> refuses the token" (error), "<provider> did not say whether it accepts the token" (warning). With no models but a missing token the Models page says "No model can be used yet. Set the token above." instead of asking an admin. The desktop app has no account pages and does not change.
- **Connect snippets.** Codex: `model_provider = "gatekeeper"`, `web_search = "disabled"` (other model servers have no such tool) and `[model_providers.gatekeeper]` with `name`, `base_url = "http://127.0.0.1:8080/v1"`, `wire_api = "responses"`. Claude Code: the `env` block of `settings.json` with `ANTHROPIC_BASE_URL` (`http://127.0.0.1:8080`), `ANTHROPIC_AUTH_TOKEN` (`gatekeeper`) and `CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY` (`1`). OpenAI SDK: `OPENAI_BASE_URL`, `OPENAI_API_KEY=gatekeeper`. The page says the key is a dummy value that is ignored. The snippet texts are files in `ui/shared/snippets/` with a placeholder for the address; the web UI and the server (step 13) read the same ones.
- **For AI agents:** at the top of Connect, the skill URL (`http://127.0.0.1:8080/gatekeeper/skill.md`, with the browser's own address) with a button that copies it in one click, below it the sentence "Read <URL> and set up GateKeeper in this tool." with its own copy button, and a link to view the text.
- **Admin pages:** Security and Access review (step 12), Dashboard (totals by user, model, provider), Users (keys, invites, enable/disable, provider tokens), Groups, Providers (endpoints with maximum running requests, health, running and waiting requests, discovered models, publish), Prices, Policies, Usage, Settings. The pages of a service admin are in step 15.
- **Providers page, per-user tokens.** The provider dialog ("Edit provider", opened by the card's "Edit") has a switch "Per-user token required" with the help "Requests carry each user's own token instead of the endpoint's API key. Users without a token do not see the models." While it is on or a choice is stored, a select "When an endpoint moves to a new host" offers "Delete all user tokens" (preselected) and "Keep the user tokens and send them there", help "Cannot be changed later."; once stored it is disabled with the help "Fixed since the switch was first turned on." The card shows a badge "per-user tokens" while the switch is on and, with users missing a token, a warning badge "<n> without a token" that opens their usernames. In the endpoint dialog of such a provider the API key's help is "Only for discovering models and for Test. Requests carry each user's own token."; with authentication "None" it notes "Without authentication no user token is sent."; when a choice is stored and the typed address has an origin none of the provider's endpoints has, it warns "This is a new host. All stored user tokens of <provider>, if any, are deleted when you save." (`delete`) or "This is a new host. Stored user tokens of <provider> will be sent to it." (`keep`). The Access review shows a badge "token missing" at such a model and has the filter "With a missing token".
- **Providers page, global providers.** Below the own providers a tenant admin sees one read-only card per global provider, "Provided by your service": health, the organization's limits with their use, and its models with APIs and prices; "hidden by your own model" and "No longer assigned" where that applies.
- **Settings page:** retention (step 12) and the warning level of monthly limits; for the service, public address and retention. Public address: the effective value, whether it comes from the config file or from here, and "Use the config file's value". It is written into invites created from then on; the page says that existing invites and connections already set up keep the old address, which users change in their client. A change is audited with severity warning.
- **Prices page:** one table with a row per published model, filter by provider and text (rows with unsaved edits stay listed whatever the filter), four editable columns (input, cache read, cache write, output) in USD per 1M tokens with up to 6 decimals. Edits are collected and saved together; an empty field means not priced, `0` means free. Publishing a model asks for its prices in the same form. An unpriced model carries an "unpriced" tag here and on Providers, saying that its cost, and what a budget counts of it, is incomplete.

### 9. Visual policy editor

`@xyflow/react` 13 (React Flow), chosen over Svelte Flow, Vue Flow, Rete, JointJS and X6: MIT, about 103M downloads a month (next: Vue Flow, 4.7M), v13 released November 2026, blocks are plain React components, and an official shadcn/Tailwind node kit exists. Add `base-node`, `labeled-handle` and `node-status-indicator` from `ui.reactflow.dev`. Keep the default attribution.

- One canvas per policy, flowing left to right: subjects, providers, models. Toolbar: policy name, timezone, enabled, Tidy (dagre layout), Save, Discard.
- Left palette with search: Users, Groups, Providers, each provider expanding to its published models. Drag an item onto the canvas to create a block. Items already used where only one is allowed are greyed out. Dropping a model links it automatically when exactly one block of its provider is on the canvas.
- Connections are checked while dragging with `isValidConnection`, using the graph rules from step 5.
- Three block components share one frame: coloured header with icon and name, then compact rows for requests/min, running at once, per month (budget and token limits in one row, `$500, 10M in`), time windows and priority class. An unset row reads "inherits" in muted text. Clicking a block opens a side panel to edit it: each limit is Inherit / Unlimited / Value; the priority class is Inherit / High / Normal / Low; windows use a weekday-by-hour grid; providers have an "All models" switch; groups have "Count per member / shared".
- Blocks without a complete path show a warning state and "grants nothing". So does a block of a global provider or model that is not assigned any more ("No longer assigned to your organization.") or that an own model of the same name hides; the palette leaves these out. A global provider or model is marked "from your service" in the palette, on its block and in the link menus.
- Where a budget applies to a model that has no price above 0 and no token limit applies on that path, the block with the budget names the model and offers the token limits.
- Edits stay local until Save. Leaving with unsaved changes asks first. Save is refused while a limit field holds text that is no valid limit; the text and its error stay, and Save leads to the field. A 409 offers Reload or Overwrite. Server validation errors highlight the named block.

### 10. Desktop app

Tauri 2, the latest stable line (`tauri` 3 is still alpha), React + TypeScript from `ui/desktop`, reusing `ui/shared`. Plugins: `autostart`, `single-instance`, `notification` and `updater` (called from Rust only; no `@tauri-apps/plugin-updater` npm package). Rust side calls `gk-client`; the web view never touches keys or the network.

- **Main window:** list of connections with status dot and local URL; Connect, Disconnect, Copy URL, Open dashboard (system browser).
- **Add connection:** paste an invite; the app asks the server and shows "You are joining <organization>" and the login name. For a seat code the user also enters first name, last name and login name; a login name that is taken is asked again and uses no seat. An admin invite asks for a passphrase. "More settings", closed at first, holds server and fingerprint, connection name, optional passphrase, local address and port; it opens by itself when a message is about one of them. A server that cannot be reached: "The server <host> cannot be reached. Check your internet connection or ask whoever sent you the invite."
- **Edit connection:** name, server address, user name, key file, local address, port, connect on start, remember passphrase (OS keychain through `keyring`; hidden for admin connections). Binding to a non-loopback address needs confirmation: "Anyone who can reach this address can use your models."
- The skill URL (step 13) is one click away too: "Copy agent skill URL" on each connection card and in the tray menu.
- **Tray menu:** status per connection, Connect/Disconnect, Copy URL, Copy agent skill URL, Open dashboard, Check for updates (or Update available: `vX.Y.Z`), Settings, Quit. The icon shows connected, connecting or error.
- Closing the window hides it to the tray on Windows and macOS. On Linux it minimises, because GNOME shows no tray without an extension.
- Tauri commands: `list_profiles`, `save_profile`, `delete_profile`, `preview_invite` (asks the server), `join`, `connect`, `disconnect`, `passphrase_storage`, `copy_url` (the base URL or the skill URL), `open_dashboard`, `updater_state`, `check_for_update`, `install_update`, `open_release_page`, `set_auto_check`, `skip_update`, `clear_skipped_version`; events `tunnel-status`, `update-state`, `update-progress`, `open-update-dialog`.
- **Updates:** checks the signed GitHub Releases feed `latest.json` (`requireSignedVersion: true`, minisign public key in `tauri.conf.json`) 15 s after launch and every 6 h (30 s check timeout), persisting `auto_check` and `skipped_version` in `updater.json` beside `notified.json`. Footer shows the version button and an unskipped update pill; the update dialog renders plain-text release notes, an active-connection warning, progress bar, skip/clear-skipped controls and the auto-check switch. Downloads require HTTPS with a 256 MiB cap and 60 s idle timeout. macOS `.app` bundle installs stop tunnels cleanly before restarting; Windows NSIS (`installMode: "passive"`) exits directly after launching the installer (letting the OS close sockets); Linux `.deb`/`.rpm` and unbundled/dev builds are notify-only and open the GitHub release page.
- **Notifications:** a system notification when a monthly limit of a connected connection reaches its warning level and when it is used up, once per limit, state and month, also across restarts (step 15). More than three that are due at once are told in one. What a server can have recorded is bounded: at most 1,000 notices per server and tenant, the oldest forgotten first; a limit with an `id` over 200 characters is ignored.
- A service admin's connection has no "Copy URL" and no skill URL.
- If the keychain is unavailable, ask for the passphrase on each connect.

### 11. README

`README.md`, modern and visual, written after steps 1-10 so every command, screenshot and claim is taken from the running product.

- **Licence:** a short section near the top, before Quick start, and one at the end: free for personal and noncommercial use, commercial use needs a licence, contact, links to `LICENSE.md` and `COMMERCIAL.md`. Never call it open source.
- **Hero:** centred logo (own SVG in `docs/assets/`, readable on light and dark through `<picture>`), one-line pitch "Your SSH key is your API key", badges (licence, Rust version, platforms, post-quantum tunnel), then a policy editor screenshot in light and dark.
- **Why:** three or four short feature cards: no tokens to hand out, visual per-model policies, post-quantum tunnel, one binary.
- **How it works:** one mermaid diagram: tool -> local port -> tunnel -> policy -> provider pool.
- **Quick start:** server (`init`, `serve`), admin (join, add provider, publish model, draw policy), user (paste invite, connect). Each block copy-ready and executed as written before commit.
- **Use it with:** Codex, Claude Code and OpenAI SDK snippets, the same text as the Connect page.
- **Reference:** supported providers and APIs, configuration table, CLI table, crypto profile table.
- **Honest limits:** stock OpenSSH cannot connect and why, local programs share the user's access, per-channel zstd compression carries an intra-channel BREACH risk if untrusted input and secrets share the same HTTP connection, costs are estimates and a monthly limit can be passed by the requests that were running, no FIPS validation.
- **Development:** build prerequisites and gate commands link to `AGENTS.md`; design links to `docs/design.md`.

Screenshots come from the Playwright run (`ui/e2e`) with seeded demo data, so they can be regenerated. No emoji headings, no invented numbers, no badge for a service that does not exist yet.

### 12. Security audit log

GateKeeper is a door into company systems, so it records who came in, from where, what they reached and who changed the rules. **Metadata only:** never prompt or response text, API keys, user tokens, invite codes or passphrases.

| Kind | Severity | Recorded besides time, user, key fingerprint, connection id and IP |
|---|---|---|
| `login.accepted` | info; warning if the log has no login of this key from this IP in the last 90 days, or in the retention period if that is shorter | client version, admin key or not, `new_ip` |
| `login.refused` | warning | attempted username, offered fingerprint, reason: unknown key, wrong user, user disabled, too many connections, and of step 15: unknown tenant, tenant suspended or ended, access ended, the tenant's connection quota, not an admin key (of a service admin) |
| `login.burst` | warning | 10 or more refused logins within 10 minutes from one IP (IPv6: per /64) or for one username; an IP over the limit no longer counts toward usernames |
| `login.preauth_dropped` | info | limit or timeout that dropped the connection |
| `connection.closed` | info | reason (client, keepalive, disabled, key removed, tenant suspended or ended, access ended, shutdown), duration, bytes in and out |
| `tunnel.refused` | warning | requested host, port or channel type |
| `invite.created`, `invite.used`, `invite.refused` | info; warning for admin invites and refusals | for whom, admin or not, created by, joining key |
| `guard.blocked` | warning | which check failed, the Host or Origin value |
| `admin.opened` | info | a service admin opened a tenant's admin pages; in the tenant's log, once per connection |
| `limit.warning`, `limit.used_up` | warning | which monthly limit, amount and use, whether a group shares it; the user whose request crossed it; once when a charge crosses the level or the limit |
| `admin.denied` | warning | everyday key on an admin route, a tenant's key on a service route, or a change by a key that has just lost its admin rights: method and path |
| `admin.changed` | info; warning when it creates an admin key, an admin invite, changes an API key, or deletes or redirects user tokens on a new host | object, old and new values; an API key and the contact fields of a tenant only as "changed"; a group membership change names only `members_added` and `members_removed` (creation and deletion keep the full list); an endpoint write on a new host adds `user_tokens`: `deleted` or `sent to a new host` |
| `token.changed` | info for one's own token, warning for another user's | written by admins and users: object `token`, target `<username>/<provider>`; set `old: null, new: {token: "set"}`, replaced `old: {}, new: {token: "changed"}`, removed `old: {token: "set"}, new: null` |
| `access.refused` | info | requested model, reason: unknown model, not allowed, outside window, rate, streams, monthly limit, endpoint busy, no token |

- **Same transaction:** an admin change, a user's token change, an invite and its audit entry are written in one transaction; if the entry cannot be written, the change does not happen. All other events go through the writer without delaying the caller.
- **Requests** are audited by their `usage` row, which carries connection id, IP, client program (`User-Agent`, cut to 200 characters) and sizes. `access.refused` tells unknown models from forbidden ones; the answer to the client does not.
- **Flood control** for refusals only (`login.refused`, `login.preauth_dropped`, `tunnel.refused`, `invite.refused`, `guard.blocked`, `admin.denied`, `access.refused`); accepted logins, closed connections and changes are always written one by one. The first refusal of a kind from one source (IP, IPv6 per /64; user; reason) is written at once; repeats within 60 s are counted and written as one entry with `count`. The table of open counts is bounded (10,000; beyond it one shared overflow entry per kind).
- Client-controlled text (usernames, hosts, models, versions) is cut to 200 characters and control characters are escaped.
- **Tamper evidence:** `hash` = SHA-384 over the previous entry's hash and this entry's canonical JSON. `gatekeeper audit verify` walks the chain from the anchor. Retention removes the oldest entries, moves the anchor and writes an `audit.purged` entry with the number, time range and new anchor; `verify` also fails when the anchor has no matching purge entry. Retention checks the chain of what it removes: it never removes a broken entry or anything after it, and logs an error instead, so it cannot tidy away the traces of an edit. The chain proves edits and gaps; someone who controls the server could rebuild it or cut off its end, which only an exported copy reveals.
- **Export:** a JSON lines file for log collectors, one line per audit entry (with its hash) and per request, stream name in `stream`. A background task follows the tables with a stored cursor, so a restart loses nothing and at most repeats the last lines; it rotates at `audit_file_max_mib` and keeps `audit_file_keep` older files beside the current one. A full disk stops the export, logs an error and never blocks requests; it catches up later.
- **Security page:** warnings of the last 7 days first, then the filterable log with download. **Access review page:** for every user: enabled, groups, keys (admin, created, last used, unused for 90 days), last login, and every reachable model with the policy and block that grants it, limits, windows, class and whether a required per-user token is missing (one row per path). The last login is the later of the newest login entry and the last use of a key; a disabled user is listed with what the policies would grant; CSV for ISO 27001 or SOC 2 reviews, with `token_missing` as last column (`yes` or `no` on model rows, empty on others). CSV cells that start with `=`, `+`, `-`, `@`, tab or carriage return are prefixed with `'`, and so is such a character after a `;` (also behind white space or quotes), because some spreadsheets split there.
- **Retention** is set on the Settings page (the Security page shows the current periods and links there), in days, separately for audit entries and request records (default 365 each) and purged daily, 24 hours after the last purge, also across restarts. Saving a shorter period asks for confirmation and names how many entries the next purge will remove; nothing is deleted before that purge, so a mistake can be undone. The change is audited like every admin change, with severity warning when a period gets shorter.
- IP addresses and usage per person are personal data: only admin keys see them.

## Architecture and resolved details

`docs/architecture.md` is binding for module layout (section 1), shared seams (2), request lifecycle and guard ownership (3), hot files (4), and the resolutions B1-B8, G1-G27 (6) and P1-P8 (7) for points this document leaves open. Section 7 supersedes earlier sections where they differ on prices and QoS; section 8 holds the shapes of per-user tokens, section 9 those of tenants, global providers and monthly limits; section 9 supersedes the earlier ones where they differ.

## Critical files & anchors

- `crates/gk-proto/src/crypto.rs`, `preferred()`: the whole crypto requirement in one place.
- `crates/gatekeeper/src/ssh.rs`: the trust boundary. Identity is created in its `ssh/login.rs` and nowhere else.
- `crates/gatekeeper/src/proxy/body.rs`: single-pass JSON validation with spliced or deduplicated forwarding prevents access-check bypass and keeps nested bytes intact.
- `crates/gk-policy/src/compile.rs`, `Compiled::path`: nearest-wins limits; `admit.rs`: path choice.
- russh reference: `examples/client_open_direct_tcpip.rs` for the client channel; `server::run_stream` and `ChannelOpenHandle::{accept, reject}` for the server.

## Verification

Run from the repo root. Prerequisites: current stable Rust, Node 26 LTS, `cargo install cargo-audit`, and on Linux the Tauri packages (`libwebkit2gtk-4.1-dev`, `libayatana-appindicator3-dev`). Integration tests start the real server and `gk-client` on random ports with a mock upstream (axum) that records requests.

```
npm ci --ignore-scripts --prefix ui && npm run build --prefix ui
cargo test --workspace
npm test --prefix ui
npm run e2e --prefix ui
cargo build -p gatekeeper-desktop
```

| Step | Input | Expected |
|---|---|---|
| 1-2 | `ssh -p 2222 alice@127.0.0.1` with stock OpenSSH | "no matching key exchange method found", offer lists `mlkem1024nistp384-sha384` |
| 1-2 | `gk-client` connects, `kex_done` names inspected | `mlkem1024nistp384-sha384`, `ssh-mldsa87-p384`, `aes256-gcm@openssh.com` |
| 2 | Same invite used twice; invite with altered fingerprint | Second join 400 `invalid_invite`; client refuses before sending the code |
| 2 | Channel to `127.0.0.1:22` or `gatekeeper:443` | Refused as administratively prohibited |
| 2 | `Host: evil.example`; `Origin: http://evil.example` | 403 `host_not_allowed`; 403 `origin_not_allowed` |
| 2 | Admin disables a connected user | Tunnel drops within 1 s; reconnect ends in `Failed` |
| 3 | Body with two `model` keys, allowed then forbidden | Upstream sees one `model`; access is decided on that same value |
| 3 | Client sends `Authorization: Bearer x` | Upstream sees only the endpoint's credential |
| 3 | Provider with per-user tokens; Alice has token `sk-alice`, Bob none; both send a chat request | Upstream sees only `Bearer sk-alice`, also after failover and for `count_tokens`; Bob gets 403 `user_token_required`, audit `access.refused` reason `no_token`, nothing reaches the upstream |
| 3 | Same provider: `/v1/models` for Alice and Bob; then the switch is turned off | Alice sees the models, Bob not; after the switch is off both send the endpoint's key again |
| 3 | Two users whose tokens list different models upstream | Each sees only the own models in `/v1/models`, `/me/models` and the skill; a request for the hidden model still reaches the upstream |
| 2 | Data folder of a version before tenants | `serve` refuses it and says to set up a new one |
| 2 | Endpoint of a provider with stored choice `delete` moved to a new host; with `keep` | All its user tokens deleted, endpoint audit entry warning `user_tokens: deleted`; tokens kept, `sent to a new host` |
| 7 | Everyday key sets, replaces, checks and removes its token; 21st change within a minute | Each works and is audited as `token.changed`; the 21st is 429 `too_many_changes` with `retry-after: 60`; another user and an admin are not limited |
| 7 | Check against upstream answers 200 list, 401, 403, hang-up, 200 and 401 mixed | `accepted`, `refused`, `unknown`, `unknown`, `refused` |
| 7 | Everyday key calls `/gatekeeper/api/admin/users/{id}/tokens` of another user | 403 `admin_key_required`; no `/me` path reaches another user's token |
| 12 | Token set, replaced and removed; data folder and server output searched for the token | `token.changed` entries without the token; the token appears in no file or log line |
| 3 | Streamed chat without `include_usage` | Client gets no usage chunk; `usage` row has the tokens |
| 3 | Bob sends Alice's `previous_response_id` | 400 `previous_response_not_found` |
| 4 | 20 turns with one session header, two endpoints | All reach one endpoint; after it is stopped all move to the other and stay when it returns |
| 5 | User 60 rpm, model block 10 rpm: 11 calls to that model, then 1 to another | 11th gets 429; the other model returns 200 |
| 4 | Endpoint with `max_running` 1 is busy; a `low`, then a `high` request arrive | When the slot frees, `high` is served first, then `low` |
| 4 | Endpoint stays busy for 30 s | Waiting request gets 429 `endpoint_busy` |
| 5 | Window Mon 22:00-06:00, clock Tue 05:59, then 06:00 | Admitted, then 403 `outside_time_window` |
| 5 | Shared group limit of 2 running, two members with one each, third request | 429 `concurrency_limit_exceeded` |
| 6 | Client aborts a stream halfway | Upstream connection closes; row has `estimated = 1` and cost above 0 |
| 7 | Everyday key calls `/gatekeeper/api/admin/users` | 403 `admin_key_required`; audit entry `admin.denied` |
| 12 | Admin changes a model block's rpm from 10 to 20 | One `admin.changed` entry with admin, IP, old and new value |
| 12 | One audit row is edited, another deleted, in the database file | `gatekeeper audit verify` names the first broken entry, exits non-zero |
| 12 | 5,000 refused logins from one IP in a minute | A handful of entries whose counts add up to 5,000, plus `login.burst` |
| 12 | Server killed during export, restarted | The file holds every entry at least once |
| 12 | Audit retention set from 365 to 30 days in the web UI, then the daily purge | Entries older than 30 days are gone, `audit verify` still passes, `admin.changed` (warning) and `audit.purged` exist |
| 13 | `curl http://127.0.0.1:8080/gatekeeper/skill.md` as two users with different policies | Each gets exactly the own models and only the tools these can serve; a new policy shows on the next call |
| 13 | Skill for a user lacking a required per-user token | Names the provider and sends the user to the Models page; contains no token |
| 9 | Playwright: drag user, provider and model, link them, set 10 rpm, save, reload | Graph is unchanged and `/v1/models` for that user now lists the model |
| 15 | Tenants `a` and `b`, each with a user `alice` and equal ids; Alice of `a` asks for everything of `b` | Nothing of `b` in any answer; `b`'s log unchanged |
| 15 | Assignment 100 rpm, policy 60 rpm per user, three users | 101st request within a minute is 429; none of the refused ones counts for its user |
| 15 | Budget of an assignment used up; server restarted; budget raised | 403 `monthly_limit_reached`, still after the restart; 200 at once after the raise |
| 15 | Model priced 0 with `tokens_out` 1000 | Refused once 1,000 output tokens are used, whatever the budget |
| 15 | `service.db` cannot be written, then can again | Global models 503, own models 200; afterwards the ledger holds every request once |
| 15 | Bob's app is connected; a request of Alice brings the budget of their group to its warning level, then to its end | Bob's stream has one event for each, without a request of his own; further use between the two sends none |
| 15 | Tenant suspended with open connections | All closed within 1 s, logins refused; resumed: logins work |
| 15 | Own endpoint `http://internal.example`, name resolves to 10.0.0.5; literal `http://[::ffff:127.0.0.1]` | With "public addresses only" no connection is opened; Test says `not_public` |
| 15 | Own endpoint with the id of a global one returns another tenant's response id | 400 `previous_response_not_found` |
| 15 | Seat code with one seat left, two people join at once | One joins, the other gets `invalid_invite`; one user was created |
| 15 | 20 people join within a minute from one address | All join |
| 15 | Service admin's key deleted while their change in a tenant waits | The change is refused; nothing in the tenant changed |

Manual checks:

- **Real clients:** Codex and Claude Code through the tunnel, one multi-turn session each, against a real endpoint.
- **Desktop, on Windows, macOS and Linux:** join by invite, connect, `curl http://127.0.0.1:8080/v1/models`, turn the network off for 20 s, confirm automatic reconnect, check the tray icon and start on login.

### 13. Skill for AI agents

`GET /gatekeeper/skill.md` on the tunnel returns a skill file (`text/markdown`, front matter with `name: gatekeeper` and a `description` that says when to use it), written out one model at a time for the calling user at the time of the call. A user tells the coding agent to read it, and the agent sets itself up; saved as `SKILL.md` in a skills folder it stays available.

- **Address:** built from the `Host` of the request, which the guard has checked, so another local port or an SSH port forward gives the right text.
- **Models:** a table of the models this user has a path to and may see (step 3: missing token, lists per token): name to send, provider, description, the APIs it speaks (those of its enabled endpoints), limits per minute, at once and per calendar month, and the opening times if there are any. Users without a model get a text saying so and whom to ask, unless a missing token is the reason.
- **Missing tokens:** when a provider the user can reach requires a per-user token the user lacks, a section names those providers and tells the agent to send the user to `{origin}/gatekeeper/models` to set it, and never to ask for the token in the chat.
- **Setup:** one section per tool whose API at least one of these models speaks: Codex (`responses`), Claude Code (`messages`), OpenAI-compatible tools and SDKs (`chat`), with a model name from the table filled in. The setup snippets are those of the Connect page.
- **Rules for the agent:** show the change and ask before editing a configuration file, keep a copy and all other settings, never put a real API key there (the value is a dummy), do not change the address to anything outside this computer.
- **Check:** `GET /v1/models`, then one short request; a table of the error codes a client can meet with what to do (wait `retry-after`, ask the admin, start the tunnel, set the own token on the Models page for `user_token_required`).
- **What changes:** models and limits hold for the time of the call; the text says so and names its own address to read it again.
- It contains no key, token, fingerprint, other user, policy name, upstream address or price. Names and descriptions come from admins and upstreams: they are written as table cells, with line breaks and Markdown control characters escaped, so none can add an instruction of its own block.
- Rendered with plain string writing from one template file; no template engine.

### 14. CI, versions and releases

Repository: `github.com/precedentlabs/gatekeeper`, public. Merge commits only.

- **CI** (`.github/workflows/ci.yml`) on every push to `main` and every pull request: the checks of `AGENTS.md`, with the tests on Linux, Windows and macOS. A weekly run repeats the vulnerability and licence checks, because new advisories appear without a commit.
- **Safety of the pipeline:** third-party actions are pinned to a commit, workflows get read access only and a job asks for more where it needs it, no workflow runs code of a pull request with secrets, release files carry a build provenance attestation.
- **Version:** semantic versioning, one version for server, CLI and desktop app, written once in `[workspace.package]` of the root `Cargo.toml`; everything else reads it from there. Before 1.0 a minor version may change configuration, database or tunnel protocol; the notes say so. A database is only ever migrated forward (except into the version that introduced tenants, which starts over), and a newer client works with an older server of the same minor version and the other way round.
- **Release cycle:** commits follow Conventional Commits (`feat:`, `fix:`, `!` for a breaking change). **Pushing a tag `vX.Y.Z` triggers the release.** `scripts/release.sh VERSION` prepares it on a clean, current `main`: it writes the version to `Cargo.toml` and `Cargo.lock`, turns the `[Unreleased]` section of `CHANGELOG.md` (Keep a Changelog) into the notes of this version, commits, creates the tag and prints the push command; it pushes nothing itself. The release workflow then checks that the tag is on `main` and equals the version in `Cargo.toml`, runs the CI workflow, builds every file, collects them in a draft release and publishes the draft only when every platform succeeded. After a failure the same run is started again. A version with a suffix (`0.2.0-rc.1`) becomes a pre-release: `[Unreleased]` stays in place and serves as its notes. Started by hand, the workflow builds everything and publishes nothing. Tags `v*` cannot be moved or deleted. A fix for a released version goes to `main` and is released from there.
- **Files:**

| Part | Linux | Windows | macOS |
|---|---|---|---|
| Server and CLI (`gatekeeper`) | `x86_64`, `aarch64` as `.tar.gz`, glibc 2.35 or newer | `x86_64` as `.zip` | `aarch64`, `x86_64` as `.tar.gz` |
| Desktop app | `x86_64` as `.deb`, `.rpm` (plus `.sig` on tag releases); no AppImage, because it would contain LGPL libraries of the system | `x86_64` installer `.exe` (plus `.sig` on tag releases) | `aarch64`, `x86_64` as `.dmg`, and on tag releases `.app.tar.gz` + `.sig` |

  Plus `SHA256SUMS` and, on tag releases, the signed updater feed `latest.json`. Every archive holds `LICENSE.md`, `COMMERCIAL.md` and `THIRD-PARTY-LICENSES.md`.
- **Signing:** the desktop files are code-signed (and notarised on macOS) when the repository has the certificates as secrets; without them the build still succeeds, and the release notes say that Windows and macOS will warn. In-app updater signing (`TAURI_SIGNING_PRIVATE_KEY`) is required on tag pushes and omitted on manual trial runs (which skip `.sig` files, `.app.tar.gz` updater archives and `latest.json`).

### 15. Tenants, global providers and monthly limits

**Terms.** The **service** is one installation. A **tenant** is one organization in it; there is always at least one, also on premises. A **service admin** manages tenants and global providers, a **tenant admin** one tenant, a **user** uses models. A **global provider** belongs to the service and is assigned to tenants; an **own provider** belongs to a tenant.

**Storage.** `data_dir/service.db` and `data_dir/tenants/<tenant id>/tenant.db`; an id is never used again. Code that works for a tenant holds only that tenant's database, so no query can name another tenant. One `master.key`; what it seals is bound to its database (step 2).

**Tenant**

- `slug` (rule of a username, but starting with a letter or digit, because it is part of addresses; unique, never changes; `service` and `join` are reserved), `name` (shown to people), and optional contact data: company, contact person, email, note.
- **Create** refuses to replace an existing folder of the assigned id whose database holds users or audit entries or cannot be read (409 `tenant_folder_in_use`, naming the folder in the log only); a folder left by an unfinished creation (no database, empty or schema-only) is replaced.
- **Suspend** and the optional **end date** refuse logins and close every connection of the tenant at once. Data stays, retention goes on, discovery stops; both can be undone. Suspending is an action of its own, so that saving a form that someone opened earlier never resumes a tenant. A client that was refused must be connected again by hand.
- **Delete** needs a suspended tenant and is refused for the last one that works (409 `tenant_active`, `last_tenant`). It first writes what the tenant used to the ledger and exports what its log still has: while either fails, the folder stays, for a failing export also over a restart. It removes the folder, empties the contact data and keeps slug, name and ledger rows for invoices. The slug is free again.
- A tenant whose database cannot be opened when the server starts is not served: the log names it, its status is `unavailable`, logins get the answer of an unknown tenant, and the others are served. If no tenant can be opened, or the service's database cannot, the server does not start.
- **Quotas**, each a number or unlimited: users, connections at once, own providers. A change beyond one is 409 `quota_reached`; a login beyond the connection quota ends before it is answered, so that the client tries again later. A lowered quota removes nothing.
- **Public addresses only:** endpoints of own providers are reached at public addresses only. It is decided on the address each connection is opened to, not when an endpoint is saved, because a name can change its address; literal addresses are checked too. IPv4 forms inside IPv6 count as that IPv4 address. Off for the tenant that `init` creates, on for later ones; global providers are exempt. An operator's own NAT64 prefix and internal hosts with public IPv6 addresses look public: keeping those apart is a firewall's work. At most 64 names are looked up at once for the whole server; more wait, and an endpoint whose name is not looked up within the 10 s to connect counts as not reachable.

**Login.** `<tenant>/<username>` or `service/<name>`. Two tenants may both have an `alice`. A service admin has only admin keys, no models and no `/v1`; of `/me` only `GET /me` and `/me/keys`.

**Full access of service admins.** A service admin may do in every tenant what its admin may, through the same routes and pages under `/service/tenants/<slug>/admin/`. Everything is in the tenant's audit log with the actor `service/<name>`, and so is opening its admin pages. The tenant's Settings page says that service admins have full access. A service admin's right is checked in the service's database at the moment of the change: once the removal of a key or a service admin is answered, no change of theirs commits in any tenant.

**Global providers.** The service admin manages endpoints, models and prices by the same rules, routes and pages as a tenant admin manages own ones, under `/service/`. Per-user tokens are for own providers only. A global model is published only with all four prices (0 is allowed), else 409 `prices_missing`.

- **Assignment** to a tenant: all published models or a chosen set; `rpm`, `concurrency`, `budget`, `tokens_in`, `tokens_out`, each a number or unlimited; a class `high`, `normal` or `low`; a warning level in percent (1-99, default 80).
- An assignment gives nobody access: the tenant's policies do. A request must pass the policy **and** the assignment, whose counters the whole tenant shares, so a policy can tighten and never loosen. Both are checked and taken in one step: a refused request counts nowhere.
- An assignment counts also without a limit, so a budget set later covers the whole month. Withdrawing and assigning again resets nothing.
- **Tenant admins see** the provider's name, its models with APIs and prices, whether it is healthy, and their own limits and use. Never address, key, endpoints, class, load, or anything of other tenants. Of a global provider's answer only a short list of headers passes (content, caching, `retry-after`, `x-should-retry`, request ids). An error 401, 402, 403, 404, 429 or 5xx of it gets GateKeeper's own text, with status, code and the headers of that list kept (without those about the content), and so do errors inside a stream and in a 200 answer (at the top, under `response`, or in `choices[]`; such a non-streamed answer up to 1 MiB is held until it is complete, larger ones pass as they are): the upstream's text can name the service's account and limits. An error value is anything other than `null`, `false`, `""`, `{}` or `[]` (including `\u`-escaped `"error"` keys and event types/objects), and duplicate JSON keys never shadow an error. Of such an error only `type`, `code` and that text are left (and `object`, `param` and `sequence_number` where the event itself is the error); beside an `"error"` field at the top level, under `response` or in `choices[]`, only the protocol envelope fields (`error`, `response`, `choices`, `type`, `object`, `id`, `status`, `model`, `created`, `sequence_number`, `index`, `finish_reason`, `stop_reason`, `usage`, `output`, plus object-valued `delta` and `message` inside `choices[]`) remain. The log has status, endpoint and the error's type and code, never its text.
- **Withdrawing** a provider or model keeps the policy blocks; they grant nothing until it is assigned again.
- A tenant's **own model wins** over a global one of the same public name; the admin sees that the global one is hidden.
- **Isolation at the shared key:** session pins, stored responses and their owners are kept per tenant, and a stored response is bound to its endpoint *and* the endpoint's owner. A prompt cache of a model server is shared: `cache_read` and the response time can tell that someone sent the same beginning of a prompt before, never what or who.

**Priority on shared endpoints.** Slots, health and the queue of a global endpoint belong to all tenants. Answers 502, 503 and 504 count toward the health of a global endpoint only for the tenant whose request got them: after three in a row it is unhealthy for that tenant, with the pause and the trial of step 4, and stays as it was for the others. A failed connection counts for all; after the pause each tenant has a trial of its own, and the first good answer ends the pause for all. So one tenant's requests cannot take it from the others. A service admin sees an endpoint as unhealthy when it is so for any tenant, a tenant's admin when it is so for them. A free slot goes to the best assignment class; within it tenants take turns, where every slot a tenant gets counts as its turn; within a tenant to the order of step 4. At most 256 requests wait per provider and tenant, and beyond 4,096 per provider only tenants with fewer than 16 waiting may add one; else `endpoint_busy`. A lower class can wait behind a higher one until its 30 s are over.

**Monthly limits** (step 5 for the rule)

- An assignment's month is in the server's `timezone`, a policy's in the policy's. If `timezone` is changed at the turn of a month, what was used in the hours between the two zones is on the invoice of one month but may be missing in the assignment's count until the next restart.
- What policies counted is stored in the tenant's database together with the usage rows; two months are kept.
- **Ledger:** what tenants used of global models, in `service.db`: per tenant, day, provider and model the requests, how many of them were estimated, the four token counts and the cost. It is what invoices come from and what an assignment's month is counted from after a restart. It names no user, no retention removes it, and no tenant admin can change it. A request counts on the day, in the server's `timezone`, on which it was let through. Calls that only count tokens are left out, as in usage reports, so an invoice says the same as the tenant's own report. An invoice names the provider and model as they were called on the day of the use, and the tenant as it is called now, or was last called before it was deleted. As CSV it has the month in the first column and whole numbers only: the cost as `cost_nusd`, in billionths of a US dollar, which the page says.
- Spending waits in memory until it is written. While it cannot be written, requests to global models get 503 `no_endpoint_available`; amounts are not lost while the server runs and never counted twice; a crash loses at most what was not written yet.
- 403 `monthly_limit_reached`, not 429, because clients repeat a 429. The text names the limit (budget, input tokens, output tokens), says "your organization's" for an assignment, and gives the end of the month.
- **Warnings:** state `warning` from the level on, `used_up` at the limit. The level is a field of the assignment, and one setting of the tenant for its policies. `GET /me/budgets` lists the caller's limits, of policies at most the first 1,000, on an admin key also the assignments'. The web UI shows them with a banner; the desktop app is told by the server, and notifies.
- **Limit events:** `GET /me/budgets/events` is a stream of server-sent events. The data of each is the whole answer of `GET /me/budgets`: the first comes at once, also when the list is empty, the next ones when a limit was added or removed, changed its state or went into another month. A limit that is only used further sends nothing. What makes the server look again is a request of anyone that brings a limit of the tenant to its warning level or its end, and every change of policies, groups, assignments or warning levels. The end of a month alone does not; the next look, at the latest with the next discovery, reports it. The client keeps one stream per connection open, and opens a new one when it ends, is refused or sends something that is no such list. An event over 1 MiB is passed over. After each list and each such failure it pauses, for up to 1 s at first and up to 30 s later. It reads on in the pause, and when that is over, only the newest list reaches the app: this can be up to 30 s after the last change, and a server cannot flood the user with lists.
- A charge is compared with the limit its request was admitted with. If the limit changed while the request ran, a raised one can still be reported as reached at its old amount, and reaching a lowered one can go unreported until the server looks again; `GET /me/budgets` always has the present state. A limit lowered below its use writes no `limit.*` entry; the change itself is audited.

**Invites.** Creating one asks: **One person** or **Several people (seats)**.

- A seat code has 1-1,000 seats, an expiry date at most a year ahead, groups the new users join, and an optional date on which their access ends. It never makes an admin. Each join creates a user (display name "<first name> <last name>") and takes one seat in one transaction. The admin sees seats used and who joined, and can close the code. A deleted user gives no seat back; a second computer needs an invite for one person.
- A user may have an **access end date**, set by the seat code and editable by the admin; after it the user counts as disabled and connections close. Users with an end date do not count as the last admin.

**Pages of a service admin:** Tenants (list, create, detail with status, contact, quotas, assignments and "Invite an admin"; "Open" shows the tenant's admin pages under a bar "You are in <name> as service admin. Changes are in its audit log."), Providers, Prices, Invoices (month and tenant, CSV) and usage, Service admins, Security, Settings. A tenant admin sees global providers read-only on Providers and uses them in the policy editor like own ones.

**Audit and export.** The service's log holds what service admins change in the service, logins of service admins and dropped logins; each tenant's log everything of that tenant. One export file; every line has `tenant` (slug, `null` for the service). A login for an unknown tenant is in the service's log.

## Assumptions & contingencies

- **Individual beats group:** a user's own path replaces group paths for that model, instead of the two adding up. Chosen so one person can be restricted below their group.
- **Group limits count per member** unless the block is set to shared.
- **Costs are estimates** from prices the admin enters, and so is what a budget compares. A model has one set of prices, so an own model with a fallback at another vendor reports one price for both. Provider extras such as web-search fees are not included.
- **Provider certificates:** OpenAI, Anthropic and OpenRouter use P-256 certificates and reject P-384 post-quantum exchange (tested 2026-12-28). Accepted, because upstream encryption is not enforced.
- **No FIPS validation:** russh takes ML-KEM and P-384 from unvalidated Rust crates. This is an internal security target, not a certification.
- **`ssh-mldsa87-p384` is still an IETF draft.** If a russh upgrade changes the format, users re-join with new invites and the server gets a new host key.
- **Local programs share the user's access.** Anything running on a user's computer can use the open port and spend that user's limits. The guard blocks web pages, not local processes.
- **`item_reference` in Responses input** names an item stored under the upstream key (shared, unless the provider requires per-user tokens) and is passed on without an ownership check, because common SDKs send it for every stored conversation. The ids are long random values that appear only in the owner's own traffic. For global providers this holds across tenants too.
- **Provider features change.** A provider can add a field or tool that chooses a model GateKeeper does not know about. An admin who depends on a model staying closed also restricts the provider key itself.
- **Per-user tokens: the choice is fixed when the switch is first turned on,** not when the provider is added: providers that exist before have no choice yet, and no token can exist before that moment.
- **"Keep" trusts admin sessions with tokens:** a stolen admin session can collect the tokens of such a provider by moving an endpoint. The admin accepts this per provider; the move is a warning in the audit log. With `delete` an admin session never learns a stored token.
- **Lists per token compare names:** a provider whose `/models` lists names differently from what requests use (wildcards such as `openai/*`) may hide a usable model from the lists; requests for it still work.
- **Licence:** source-available under PolyForm Noncommercial 1.0.0 (`LICENSE.md`): free for personal and other noncommercial use, which by its text includes schools, charities, public research and government bodies. Commercial use needs a paid licence from Precedent Labs s.r.o. (`COMMERCIAL.md`). It is enforced by the terms only: no licence key, no check in the product. Every dependency must allow this: permissive or MPL-2.0, never GPL, AGPL or LGPL-only. Distributed binaries carry the notices of their dependencies.
- **Name:** it collides with Apple Gatekeeper and OPA Gatekeeper; consider renaming before publishing.
- **Per-channel zstd and BREACH:** compression is scoped to each `gatekeeper-zstd:80` channel (`STREAM_LEVEL = 1`, `CLIENT_WINDOW_LOG = 17` / 128 KiB client to server, `SERVER_WINDOW_LOG = 15` / 32 KiB server to client, `MAX_WINDOW_LOG = 17` / 128 KiB decoder maximum on both sides; no shared state across channels or connections, and `join:80` is never compressed). An attacker who can inject chosen text on an HTTP connection (or across sequential requests on a keep-alive connection within that direction's window: 128 KiB for requests, 32 KiB for responses) and observe encrypted SSH packet sizes on the wire can still mount a BREACH-style length-oracle attack within that channel.
- **If** the russh `PublicKeyOrCertificate` variants or the RNG type for `PrivateKey::random` differ from what this plan implies (`unverified — confirm first`), follow the crate; the required behaviour is unchanged.
