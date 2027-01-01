# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

## [0.4.0] - 2027-01-01

### Added

- Desktop app: automatic and manual update checks against signed GitHub Releases, with one-click install and restart on Windows and macOS and release-page links on Linux.

## [0.3.6] - 2027-01-01

### Changed

- Databases of 0.3.0 and 0.3.5 are upgraded when this version first opens them, also by `gatekeeper invite` and `gatekeeper audit verify`. Older versions refuse them afterwards: to go back, restore a backup made before the update.
- **Breaking:** Saving a group changes only its name and the members you ticked or unticked, so people who joined in the meantime stay in it. Programs that call `PUT /admin/groups/{id}` must send `add_user_ids` and `remove_user_ids` instead of `user_ids`. The audit entry of a membership change now names only who was added or removed; the entries of a created or deleted group still list all members.
- Test and Discover wait for their turn when 16 lists of models or tests are already running for the organization, or 32 on the server. A discovery that has started stores its models even if the page is closed.
- Connections through the tunnel that carry no request for 2 minutes are now closed, and programs open a new one when they need it. Running answers and event streams are not affected, however long they take.
- One key can have at most 512 compressed connections open at once, over all its tunnels. Further ones are refused and recorded in the audit log as refused tunnels.
- A compressed connection through the tunnel takes about 40% less memory on the server (0.9 MB instead of 1.6 MB). This works with older clients too.
- A block of a policy can have at most 100 time windows. A policy that has more stays in force, but asks to be trimmed the next time it is saved.
- Memory for request bodies is limited for the whole server (new optional setting `upload_memory_mib`, by default 2048 MiB or four times `max_body_mib` if that is more), and one tenant can use half of it. A request that finds no room within 10 seconds gets a 503 (`server_busy`) and can be sent again.
- An upload that stalls ends with a 400: the first bytes must arrive within 5 seconds, and after that every 30 seconds must bring at least 256 KiB or its end.
- Each user can send 64 MiB of request bodies per second, and 512 MiB at once (or twice `max_body_mib` if that is more). Beyond that, requests get a 429 that says when to try again.

### Fixed

- Policy editor: Save is refused while a limit field holds invalid text, and leads to that field. Before, the earlier limit was saved without a word. The text and its error stay until they are corrected.
- After `service.db` alone was restored from an older backup, creating a tenant no longer deletes the folder of an existing one: it is refused with 409 `tenant_folder_in_use`, and the log names the folder and what to do.
- Servers that were set up with 0.3.0 get the faster loading of policies that 0.3.5 gave to new ones only.
- FreeBSD backup: one damaged tenant database no longer stops the backup of all others and the next update. Its files are copied as they are, the script names it and ends with status 3, and older archives are kept.
- Many people who join with a seat code at the same moment, and admin changes made meanwhile, no longer wait for one full reload each: in a large organization joins could take longer than 20 seconds and fail.
- Requests to an endpoint that come a few seconds apart use its open connection again instead of connecting anew.
- A streamed answer that the client leaves after its last word, but before the endpoint has reported the usage, is charged what the endpoint reports instead of an estimate. For this GateKeeper reads on for up to 5 seconds, in which the request still counts as running.
- Estimated usage no longer counts images, files and recordings in base64 as text: each counts 2,000 input tokens plus 1 per 400 bytes. This applies to cancelled requests and to servers that report no usage.
- A cancelled request that continues a stored response counts at least that response's tokens as input, and one cancelled before an endpoint was connected costs nothing.

### Security

- A request can no longer hide a model or a tool from the policy inside `serde_json`'s private raw value key, which some servers written in Rust unpack: it is refused with 400.
- FreeBSD `deploy.sh`: code that runs in the build jail can no longer reach root's terminal or environment, or choose where a file of the host is written.
- An error that the provider of a global model reports inside an answer with status 200, streamed or not, no longer shows the provider's text. Answers over 1 MiB pass unchanged.
- Endpoints whose names take long to look up can no longer hold up logins and databases: at most 64 names of endpoints limited to public addresses are looked up at once.
- Large policy sets with many groups and models no longer exhaust the server's memory or hold up its start.

## [0.3.5] - 2026-12-31

### Added

- **Per-channel zstd compression:** forwarded traffic through the tunnel is compressed per channel (`gatekeeper-zstd:80`, level 1, 128 KiB window per direction) with isolated compression state per channel; invites (`join:80`) and limit-event streams (`gatekeeper:80`) remain uncompressed.

### Changed

- Sharded upstream HTTP client pools across 8 clients each (bounded to 8 idle connections per host) and replaced per-chunk `reqwest` read timeouts with a lazily armed response-body idle timer, cutting ~1.9% CPU cycles/request on SSE streams and ~1.3% cycles/request (-10% p99 latency) under queued contention while releasing finished JSON response buffers immediately.
- Sharded policy rate, concurrency, and monthly counters across 64 locks with atomic spend-and-release `Permit::finish` and idle RPM buffer reclamation (8.6× faster multi-user concurrent admit/finish throughput and +22% on a single shared counter while preserving single-thread parity).
- Bound per-channel HTTP/1.1 request line, headers, and chunked trailers to 16 KiB and read/write buffers to 32 KiB, and retain bounded per-user upload budgets across idle gaps, cutting worst-case channel buffer exposure 12.7× and reducing 256 KiB prompt server RSS by ~34%–38% (+4.5% RPS, -16% p99).
- Extract conversation session keys with a zero-allocation single-pass JSON scanner before falling back to `serde_json` on escaped keys, duplicate fields, tuple arrays, or deep nesting (~0.7% fewer CPU cycles/request on small JSON).
- **Breaking:** The CLI and desktop tunnel client now open `gatekeeper-zstd:80` for forwarded connections, so upgrade the server before (or together with) clients: older servers reject `gatekeeper-zstd:80`, while newer servers still accept `gatekeeper:80` from older clients.
- Faster request handling and lower server CPU under load: reduced endpoint-balancer lock contention (nearly halving context switches under queued load), eliminated redundant decompression zeroing and response-buffering copies, accelerated large-body JSON scanning and SSE stream framing with SIMD, skipped duplicate JSON parsing when estimating streaming text length, and pre-computed upstream route URLs (24% fewer CPU cycles/request on 256 KiB prompts, 17% fewer under balancer contention, 9% fewer on small JSON, and 4% fewer on SSE streams).
- Single-pass request-body JSON validation and zero-copy/minimal-copy upstream forwarding: duplicate-free bodies are validated in one pass and forwarded directly without copying when unchanged (or spliced in place for `model` and `stream_options.include_usage`), while bodies with duplicate keys or escaped decided keys still re-serialize from a deduplicated map (cutting an additional 15%–17% CPU cycles/request on 256 KiB prompts and 3%–4% on small JSON and queued contention).
- Replaced boxed async middlewares on the proxy hot path (`guard::check` and WebSocket refusal) with a zero-allocation Tower filter layer, cutting ~3%–3.5% CPU cycles/request and lowering memory usage on high-RPS and queued workloads.
- Sharded the endpoint balancer per provider with linearizable outside-lock session-pin lookups and wakes, and stopped queue scans after refilling a single freed slot, cutting ~6.5% CPU cycles/request, ~42% context switches, and ~37% p99 latency under queued contention (+13.6% RPS) while keeping providers independent under load.
- Added a zero-allocation single-pass fast path in `UsageReader::read` (with full `serde_json` fallback and shared RFC 8259 lexical scanning), cutting ~4.0% CPU cycles/request on SSE streams (+1.5% RPS) and ~1.8% on small non-streaming JSON responses.
- Indexed `policy_block(policy_id)`, `policy_edge(policy_id)`, and `policy_edge(to_block)` in SQLite, cutting policy reload time by ~22× (229 ms → 10 ms at 500 policies / 5,500 blocks) and eliminating full-table scans on policy saves and deletions.
- Batched usage-record database writes with a 5 ms coalescing window and WAL `synchronous = NORMAL` for usage batches (keeping `synchronous = FULL` for all admin, key, policy, and audit changes), cutting database-writer CPU by 40%–70%.

### Security

- Prevented lone UTF-16 surrogate escapes in nested JSON `type` values (such as `"openrouter:advisor\uD800"`) from collapsing to an empty string and bypassing the `openrouter:` server-tool check, while bounding escaped nested-name decoding to a short fixed prefix.

## [0.3.0] - 2026-12-30

### Changed

- **Breaking:** The data of 0.1.0 and 0.2.0 cannot be taken over. Move `gatekeeper.toml` and the `data` folder away, run `gatekeeper init`, which now needs `--organization`, install the new version of the program or desktop app on every computer, and invite everyone again.
- **Breaking:** `gatekeeper init` creates a service admin, who invites the organization's admin, and prints one invite.
- **Breaking:** Logins are `<organization>/<name>`, also for `gatekeeper invite`, and service admins are `service/<name>`. Invites that start with `gk1_` are refused; new ones start with `gk2_`.
- **Breaking:** A model has one set of prices instead of one per endpoint. `GET /admin/prices` is gone, the models carry their prices, and `PUT /admin/prices` takes no `endpoint_id`.
- The public address in invites is a setting of the service, which only a service admin can change.
- "New user" on the Users page is now "Invite people", for one person or several.
- "QoS class" is now called "Priority class".
- `gatekeeper invite` creates a user who does not exist, and says so.
- Every line of the audit export `audit.jsonl` names its organization in `tenant`, `null` for the service. The `id` counts from 1 in each of them, so a log collector needs `tenant`, `stream` and `id` to tell lines apart.
- `gatekeeper audit verify` checks the log of every organization. A damaged database does not stop the check of the others.

### Added

- **Several organizations on one server:** a service admin creates tenants, each with users, providers, policies, logs and a database of its own, sets how many users, connections and own providers they may have and when their access ends, and suspends or deletes them. A server for one company works as before, with one tenant.
- **Providers of the service:** a service admin assigns providers to tenants, with requests per minute and at once, a budget, input and output tokens per month and a priority class for each. The tenant's admin uses their models in policies like own ones, without seeing address or API key.
- **Monthly limits:** any block of a policy can limit the money, input tokens and output tokens of a calendar month. Used-up limits refuse requests with 403 `monthly_limit_reached` until the month ends.
- **Warnings before a monthly limit is used up:** limits and their use are on the Overview page, a banner above every page names those that reached the warning level, and the desktop app shows a notification as soon as one gets there, also through the requests of others who share it.
- **Seat codes:** one code with which several people join, each with an account of their own. The admin sets the number of people, how long the code is valid, the groups they join and when their access ends, sees who joined and can close it.
- **End of access:** a user's access can end on a date.
- **Invoices:** what each tenant used of the service's models per month, with a CSV file.
- `gatekeeper join` and the desktop app show whose organization an invite is for before anything is registered.

### Fixed

- The desktop app connects with a key that has no passphrase without asking the system's keychain, so a locked keychain no longer holds it up.

### Security

- The desktop app uses a D-Bus library in which a message from another program on the same computer can no longer use up its memory (RUSTSEC-2026-0740, RUSTSEC-2026-0741).

## [0.2.0] - 2026-12-29

### Added

- Scripts and instructions to run the server on FreeBSD in a Bastille jail (`deploy/freebsd`).
- **Per-user provider tokens:** an admin can mark a provider "Per-user token required". Requests to it then carry each user's own token instead of the shared API key, so that a system such as LiteLLM can track usage and set limits per person. Users set and check their token on the Models page, admins on the Users page; users without a token do not see the provider's models.

### Fixed

- After something is deleted in the web UI or the desktop app, the keyboard focus stays in the page's content instead of going back to the top of the window.

### Security

- A client can no longer bring a key of its own to a provider in headers such as LiteLLM's `x-litellm-api-key`, which that system would use instead of the token or API key GateKeeper sends.

## [0.1.0] - 2026-12-29

The first release.

### Added

- **Tunnel:** people reach the gateway only through a post-quantum SSH tunnel (ML-KEM-1024 with P-384, ML-DSA-87 with P-384, AES-256-GCM). The SSH key is the identity, so there are no API tokens to hand out. An invite sets up a new user.
- **APIs:** chat, completions, responses, messages, embeddings and rerank are passed through in their own format, streaming included, to OpenAI, Anthropic, vLLM, SGLang, llama.cpp and compatible servers.
- **Policies:** a visual editor decides which users and groups may use which models, with requests per minute, requests at once, time windows and QoS classes.
- **Provider pools:** several endpoints per provider with priorities and weights. A conversation stays on one endpoint, and requests move on when an endpoint fails.
- **Usage and cost:** tokens and cost per user, model and provider. Cost is reported, not limited.
- **For security teams:** a tamper-evident audit log with export and retention periods, and an access review that can be downloaded as CSV. Prompts and responses are never stored.
- **Web UI** for users and admins, built into the server.
- **Desktop app** for Windows, macOS and Linux with tray icon and automatic reconnect, and a command-line client in the server program.
- **Skill file for AI agents:** Codex, Claude Code and other tools can set themselves up from one address.
