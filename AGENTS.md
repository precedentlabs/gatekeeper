# AGENTS.md

Coding guideline for `gatekeeper`: a self-hosted LLM gateway reached only through a post-quantum
SSH tunnel. A user's SSH key is the identity; admins decide in a visual policy editor who may use
which model, when, how fast and with what priority. It reports cost and can limit money and tokens
per month. One installation serves one or many tenants, each with a database of its own. Cargo
workspace plus npm workspaces.
**Edition 2024.**

`docs/design.md` is the contract: crypto profile, trust boundary, schema, routes, error codes,
policy semantics, UI behaviour. When code and design disagree, one of them is a bug: fix it, don't
invent behaviour. A changed decision edits the decision's own text in the same change.
`docs/architecture.md` is binding for module layout, shared seams, guard ownership and the
resolved details of the design.

## Commands

To build you need Rust (stable, at least the `rust-version` of `Cargo.toml`), Node 26 and a C
compiler; on Linux the desktop app also needs `pkg-config` and the libraries that
`.github/ubuntu-container.sh` installs (WebKitGTK 4.1, Ayatana AppIndicator, librsvg, D-Bus).

| Task | Command |
|---|---|
| Format | `cargo +nightly fmt --all` |
| Format check (gate) | `cargo fmt --all --check` |
| Lint (gate) | `CARGO_TARGET_DIR=target/nightly cargo +nightly clippy --workspace --all-targets --all-features -- -D warnings` |
| UI install and build (before any build of the `gatekeeper` crate, which embeds it) | `npm ci --ignore-scripts --prefix ui && npm run build --prefix ui` |
| Web UI without a server (fixtures) | `VITE_FIXTURES=1 npm run dev --prefix ui` |
| Tests (gate) | `cargo test --workspace` |
| UI types and tests (gate) | `npm run typecheck --prefix ui && npm test --prefix ui` |
| Browser for the end-to-end tests (once, and after a Playwright update) | `npm exec --prefix ui -- playwright install chromium` |
| Browser end-to-end (gate) | `npm run e2e --prefix ui` |
| Server with the data of a made-up company and a school, on ports 8080 to 8082 | `cargo run -p gatekeeper --example demo` |
| Speed against another build, in about a minute (before a change to a hot path is merged; how to get the other build: the top of `examples/bench/main.rs`) | `cargo build --release -p gatekeeper --example bench --features bench && target/release/examples/bench compare OTHER_BUILD` |
| README screenshots, from that server (after a visible UI change) | `npm run screenshots --workspace @gatekeeper/e2e --prefix ui` |
| Desktop app, release build (after `npm ci --ignore-scripts --prefix ui`) | `npm run tauri --workspace @gatekeeper/desktop --prefix ui -- build --no-bundle` |
| Advisories (gate) | `cargo audit && npm audit --prefix ui` |
| Licences, bans, sources (gate) | `cargo deny check licenses bans sources` |
| Third-party licences (after a dependency change) | `node scripts/third-party-licenses.mjs` (needs `cargo install --locked cargo-about --features cli` and the UI install) |
| Duplicate check (gate) | `precedent index && precedent report` (must report nothing) |
| Release (maintainer) | `scripts/release.sh VERSION`, then the push it prints: see `docs/releasing.md` |

The CI workflow (`.github/workflows/ci.yml`) follows the gate rows of this table, with clippy on the
nightly it pins. Not in it: the duplicate check (`precedent` runs locally). Only in it: a build with
the oldest supported Rust (`rust-version`).

Lints are configured in `[workspace.lints]` (root `Cargo.toml`, inherited by every crate with
`[lints] workspace = true`) and `clippy.toml`; both are the statement of the rules they enforce, so
this file does not repeat them. Never pass `-W clippy::…` group flags: they override the `allow`
entries. The run must be clean. A duplicate crate version goes into `allowed-duplicate-crates` only
when no newer upstream release clears it. Fix lints in code; `#[expect(lint, reason = "…")]` only on
the narrowest item when a fix makes the code worse, never on a crate or module (a test module may carry
one). A new rule a lint can enforce goes into that configuration, not here.

Iterate with `cargo check -p <crate>` or a filtered `cargo test -p <crate> <name>`; run the full
gate once before you finish. Parallel agents build with their own `CARGO_TARGET_DIR=target/<name>`.
The gate is the **last** thing you run before committing: one edit after it invalidates it.

## Crate map

Layer boundaries, not an index: open the crate's `//!` header for detail.

| Crate | Owns |
|---|---|
| `crates/gk-proto` | crypto profile (`crypto::preferred()`), invite format, server-sent event framing, shared constants |
| `crates/gk-policy` | policy engine: compile, admit, counters. Pure: no I/O, no clock, time is passed in |
| `crates/gk-client` | tunnel client library: profiles, keys, local listener, reconnect. Never parses what local programs send; speaks HTTP only on channels it opened itself: joining and monthly limits |
| `crates/gatekeeper` | the binary: SSH server, HTTP routes, proxy, SQLite, management API, embedded web UI, CLI. The only crate that holds SQL |
| `ui/shared`, `ui/web`, `ui/desktop` | shared components and API types, web UI, Tauri front end |
| `ui/e2e` | browser tests: the web UI on the server of `crates/gatekeeper/examples/demo`, through real tunnels |
| `ui/desktop/src-tauri` | `gatekeeper-desktop`: calls `gk-client`; the web view never touches keys or the network |

Before writing a parser, encoder, name rule or formatter, grep `gk-proto` and the owning crate first.

## Security invariants

- **`gk_proto::crypto::preferred()` is the whole crypto requirement.** Client and server both use
  it; nothing weakens it, and there is no setting, feature or fallback that does.
- **Identity is created in `crates/gatekeeper/src/ssh/login.rs` and nowhere else.** No header, query or
  body value is ever trusted as identity.
- Code that works for a tenant holds only that tenant's database; nothing takes a tenant id beside it.
- The server never opens a TCP connection on a client's behalf.
- Secrets (invite codes, API keys, user tokens, passphrases, private keys, `master.key`) and prompt or response
  text never reach a log line, an error message, a table or an API response. Types holding a
  secret do not derive `Debug`.
- "Model unknown" and "model not allowed" are indistinguishable to the caller; the audit log tells them apart.
- **Every security-relevant event is audited** (`docs/design.md` step 12). A change to users, keys, invites, user tokens, groups, providers, models, prices or policies writes its audit entry in the same transaction.
- Security decisions are made on the value that is sent upstream, never on a separately parsed copy.

## Code style

**General:**
- Follow existing architectural patterns before introducing new ones. Optimize for clarity first, then allocation efficiency.
- **Generic and reusable first.** Solve a cross-cutting concern once, at the shared seam every consumer already passes through, never by threading it through each handler. Extend or generalise the existing mechanism (widen a type, rename it, migrate every caller) instead of adding a parallel path.
- **Clean cutover.** A changed interface migrates every caller in the same change; no shims, aliases, deprecated paths or compatibility layers (there are no deployments to migrate).
- **Measured, not assumed.** A claim about speed cites a measurement taken against a baseline build under the same conditions; a performance change that is not measured is a guess.
- **Bounded by the worst legal input.** Everything a client can make the server hold or do has an explicit limit (body size, SSE event size, channels, cache entries, pre-auth connections), and every loop over client input is linear in it.
- Only format files you actually modified; prefer surgical edits over whole-file rewrites.

**Rust — edition 2024 semantics** (write to these, don't port 2021 habits):
- **Temporary scopes shrank.** Tail expressions and `if let` scrutinees drop temporaries earlier; `if let Some(x) = lock.lock().get(k)` no longer holds the guard through `else`. Restructure with a `let` binding rather than widening the scope.
- **RPIT captures all in-scope lifetimes.** When a returned `impl Trait` must not borrow an argument, say so with `+ use<>`; don't reach for `Box<dyn …>` to shed a lifetime.
- `extern` blocks are `unsafe extern`; `gen` is reserved.

**Dependencies:**
- **Always the newest stable release, checked online, never from memory.** Rust: `cargo add <crate>`, declared once in `[workspace.dependencies]` and inherited with `{ workspace = true }`. npm: `npm install --save-exact --ignore-scripts <pkg>@latest`. No alpha, beta, rc or dev releases. If an upgrade breaks the build, fix our code instead of pinning back.
- **Licences:** GateKeeper is sold under a commercial licence too, so a dependency must be permissive (MIT, Apache-2.0, BSD, ISC, Zlib, Unicode, CC0, Boost) or MPL-2.0. GPL, AGPL and LGPL-only code never enters, not even copied snippets.
- Prefer a crate already in the workspace (or already in `Cargo.lock`) over a second one doing the same job.

**Rust — errors:**
- Libraries own one error type at their boundary (`thiserror`). In `gatekeeper` every variant of the HTTP error type maps to one status and code from the design's error table, rendered in the OpenAI or Anthropic shape in one place. Extend the enum with a variant instead of inventing a parallel type; never degrade to `Result<T, String>`.
- Binaries and tests use `anyhow` with context naming what was being done.
- Internal detail belongs in the variant and the log, not the response: the boundary decides what a caller sees.

**Rust — panics, ownership, allocation:**
- Panicking calls outside tests need an `#[expect]` whose reason says why they cannot fail. Request paths have none, not even with a reason.
- Prefer borrowing (`&str`, `&[T]`, `&Path`) in params; owned only when ownership is required.
- **Zero-copy first.** Prefer borrowing, ownership transfer, slices and shared buffers over deep-copying data. Deep-copy only when those approaches cannot satisfy the required ownership, lifetime or memory bounds.
- **Cloning is a last resort, and every surviving `.clone()` must be load-bearing.** Try borrow, then move, then restructure. Never clone to silence the borrow checker or to iterate a collection. Tests are not exempt.
- Request and response bodies are `bytes::Bytes`: share, don't copy. `Vec::with_capacity` when the size is known.
- Avoid `Box<dyn Trait>` where generics work. No unnecessary `Arc`/locks/async primitives.
- Minimise temporary allocations in hot paths: the proxy body rewrite, the SSE usage parser, `gk_policy` `admit`, and endpoint selection.

**Rust — concurrency, async and SQLite:**
- Prefer fine-grained or lock-free structures on hot paths (atomics, immutable snapshots in `ArcSwap`, moka caches) over one coarse lock; a lock's critical section never does I/O.
- Acquire and drop a lock guard inside a synchronous block.
- `tokio` multi-threaded runtime. SQLite, filesystem walks, key derivation and other blocking work run on the blocking pool or the writer thread, never directly in an async handler.
- Every `tokio::spawn` has a documented lifecycle: joined by its owner, or detached on purpose with the reason stated.
- Work that must happen when a request ends (freeing a concurrency slot, recording usage) hangs on a guard's `Drop`, so a client disconnect cannot skip it.
- SQL lives only in `crates/gatekeeper` and is parameterised; a value never reaches a statement by string formatting. WAL mode; writes go through the one writer thread in a `BEGIN IMMEDIATE` transaction. Writes that belong together share one transaction.

**Idioms:** idiomatic Rust over clever abstractions; preserve existing module/naming conventions. Split a module by concern when it has several `pub` surfaces or a long private helper section.

**Where a helper lives:**
- **Placement test:** if a function's signature and body name none of its module's own types — only primitives, `&str`, `&[u8]`, std containers — it is a primitive that happened to be needed there first.
- **One callsite:** keep it private at the bottom of the module.
- **Second callsite anywhere in the workspace:** move it to a module named after the primitive in the lowest crate both callers depend on, and delete the original. **Never copy-paste a primitive, and never reimplement one you could call.** Two correct implementations are still a defect.
- **Grep for the behaviour, not the name.** An existing helper that almost fits is widened, never worked around with a local variant.
- **A rule is a primitive too.** The same decision encoded in two places is a duplicate even when no function is copied (e.g. the username rule, the graph rules, an error message string).
- **Introducing a primitive migrates every equivalent** in the same change.
- **Name the module after the primitive**, never `util.rs`, `helpers.rs`, `common.rs` or `misc.rs`.

**Ownership and derived state:**
- **One format, one owner.** A file format, wire format or encoding has one module that owns its name and encoding and exposes both read and write, with a test that reads back what it writes (invite, encrypted API key, `client.toml`).
- **Expose the fact, never a proxy for it.**
- **Branches that differ by one value are one expression.**
- **One mechanism, one adjuster.** Two helpers that adjust the same shared state differently are a defect; generalise one and migrate the other's callers.

**Docs and comments move with the code:**
- **Rename or move → grep the old** name and wording across `crates/`, `ui/`, `docs/` and `README.md` and update every comment that still uses it.
- **Change a rule → grep what restates it.** Better: state a rule once, on the type or function that implements it, and point there.

**Disallowed unless justified:** clone-heavy ownership; unneeded boxing; blocking calls in async handlers; coarse locks on hot paths; spawned tasks without a lifecycle; new error types where an existing variant fits; a primitive reimplemented where one exists; grab-bag `util`/`helpers`/`misc` modules; formatting-only rewrites of unrelated files.

## Git

- Branches are always merged with `git merge --no-ff`, never fast-forwarded or squashed on merge, so the history shows each unit of work as its own branch. Rebase the branch onto `main` first; the merge commit's subject names the unit (`Merge S02: UI foundation`).
- One focused commit per unit of work, conventional subject (`feat:`, `fix:`, `docs:`, …).

## Changelog

`CHANGELOG.md` follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/). Every user-facing change goes into `[Unreleased]` at the top, in the same commit, under `### Added`, `### Changed`, `### Deprecated`, `### Removed`, `### Fixed` or `### Security`. Write what a user or admin notices, not how it was built; start a breaking change with `**Breaking:**`. One line per entry: GitHub shows a line break in release notes as one. `scripts/release.sh` turns the section into the notes of the release.

## Tests

All non-trivial code **must** have test coverage before committing. Tests assert **observable behaviour**, never wiring.

- Pure/logic functions get a `#[cfg(test)] mod tests` block in the same file.
- Behaviour across the tunnel gets a test in `crates/gatekeeper/tests/`: the real server and `gk-client` on random ports with a mock upstream that records requests. The harness lives there once.
- Fixtures live once: grep the test harness before writing one; a second copy is a finding.
- Helpers of an integration-test file live in a `#[cfg(test)] mod`, otherwise the test exemptions in `clippy.toml` do not apply to them.
- Every bug fix lands with a regression test that fails before the fix.
- **Never make a failing test pass by weakening, constraining or reshaping the test when it exercises a valid corner case.** Fix the production code instead, and expand the test so the corner case is hit deterministically rather than by chance.
- Tests that differ only in inputs and expected outputs are one table-driven test with the case in every assertion message.
- Before adding a test, extend the test that already exercises the same feature; a second test repeating a call with a different assertion is a duplicate.
- Never a fixed `sleep` to wait for a condition: poll with a deadline, and pass time in where the code allows it. Tests are deterministic and safe to run in parallel with the full suite.
- A test that pins a pass-through, a mock echo, an incidental default or source text is a wiring test: delete it, and test the contract callers rely on.

**What counts:**
- A test that exercises the function or route and asserts on its output counts.
- A test that only verifies something doesn't fail does not count.
