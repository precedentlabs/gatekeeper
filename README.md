<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/logo-dark.svg">
    <img src="docs/assets/logo-light.svg" alt="" width="96" height="96">
  </picture>
</p>

<h1 align="center">GateKeeper</h1>

<p align="center"><strong>Your SSH key is your API key.</strong></p>

<p align="center">
  A self-hosted LLM gateway for teams: people reach it only through a post-quantum SSH tunnel, and
  an admin draws who may use which model.
</p>

<p align="center">
  <a href="https://github.com/precedentlabs/gatekeeper/actions/workflows/ci.yml"><img src="https://github.com/precedentlabs/gatekeeper/actions/workflows/ci.yml/badge.svg?branch=main" alt="CI status"></a>
  <a href="https://github.com/precedentlabs/gatekeeper/releases/latest"><img src="https://img.shields.io/github/v/release/precedentlabs/gatekeeper" alt="Latest release"></a>
  <a href="LICENSE.md"><img src="https://img.shields.io/badge/licence-PolyForm%20Noncommercial%201.0.0-blue" alt="Licence: PolyForm Noncommercial 1.0.0"></a>
  <img src="https://img.shields.io/badge/rust-1.95%2B-informational" alt="Rust 1.95 or newer">
  <img src="https://img.shields.io/badge/platforms-Linux%20%7C%20Windows%20%7C%20macOS-informational" alt="Platforms: Linux, Windows, macOS">
  <img src="https://img.shields.io/badge/tunnel-post--quantum-success" alt="Post-quantum tunnel">
</p>

<p align="center">
  <a href="#quick-start">Quick start</a> ·
  <a href="#several-organizations">Several organizations</a> ·
  <a href="#use-it-with">Use it with</a> ·
  <a href="#for-security-teams">Security teams</a> ·
  <a href="#reference">Reference</a> ·
  <a href="#honest-limits">Limits</a>
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/policy-editor-dark.webp">
    <img src="docs/assets/policy-editor-light.webp" width="100%"
      alt="The policy editor: the groups Engineering and Research linked to three providers and their models, with requests per minute, requests at once and priority class on the blocks">
  </picture>
</p>

> [!IMPORTANT]
> GateKeeper is **source-available**, not open source. It is **free for personal and other
> noncommercial use** ([PolyForm Noncommercial 1.0.0](LICENSE.md)). **Commercial use needs a paid
> licence** from Precedent Labs s.r.o.: <info@precedentlabs.eu>. See [COMMERCIAL.md](COMMERCIAL.md).

## Why

Handing out bearer tokens for model APIs means copying secrets into config files, rotating them and
guessing who holds which one. With GateKeeper a user's SSH key is their identity. After they connect,
their tools talk to `http://127.0.0.1:8080/v1` on their own computer, without a real token.

<table>
  <tr>
    <td width="50%" valign="top">
      <strong>No tokens to hand out</strong><br>
      An invite creates a key on the user's computer. Disable the user or delete the key and their
      connections close at once. The provider's API key stays on the server.
    </td>
    <td width="50%" valign="top">
      <strong>Policies you can see</strong><br>
      A visual editor links users and groups to providers and models, with requests per minute,
      requests at once, a budget per month, time windows and a priority class on any block.
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <strong>Post-quantum tunnel</strong><br>
      ML-KEM-1024 with P-384 key exchange, ML-DSA-87 with P-384 keys, AES-256-GCM. There is no
      setting that weakens it.
    </td>
    <td width="50%" valign="top">
      <strong>One server binary</strong><br>
      Tunnel, proxy, database and web UI are in one program with one config file. No external
      database, no identity provider.
    </td>
  </tr>
</table>

## How it works

```mermaid
flowchart TB
  subgraph computer["User's computer"]
    tool["Codex, Claude Code,<br>OpenAI SDK"] -->|"HTTP, no real token"| port["127.0.0.1:8080"]
  end
  port ==>|"post-quantum SSH tunnel"| identity
  subgraph server["GateKeeper server"]
    identity["identity from<br>the SSH key"] --> policy["policy"] --> pool["provider pool"]
  end
  pool --> local["vLLM, SGLang,<br>llama.cpp"]
  pool --> hosted["OpenAI,<br>Anthropic"]
```

- **The tunnel is the login.** The server takes identity from the SSH key and from nothing else; no
  header a client sends is trusted. It offers no shell and no port forwarding: the tunnel reaches
  GateKeeper and nothing else.
- **The proxy passes through.** Requests and answers keep their API's format, streaming included.
  GateKeeper does not translate between APIs: a model is reachable through the APIs its endpoints
  speak.
- **A policy is a graph:** user or group, then provider, then model. No path means no access; there
  are no deny rules. Of the limits on a path, the one nearest the model wins. A user's own path
  replaces the paths of their groups for that model.
- **A provider is a pool of endpoints** with priorities and weights. A conversation stays on one
  endpoint, so its prompt cache keeps working. When an endpoint fails before it answers, the request
  moves to the next one.
- **Priority classes decide who waits less.** An endpoint can have a maximum of running requests. When it
  is full, requests wait up to 30 seconds and are served `high` before `normal` before `low`.
- **Cost is reported and can be limited.** You enter the prices of a model and see tokens and cost
  per user, model and provider. A policy can limit money, input tokens and output tokens per calendar
  month. The web UI and the desktop app warn before a limit is used up; then requests are refused
  until the month ends.
- **One organization or many.** Most servers have one. A server can also serve
  [several organizations](#several-organizations) that know nothing of each other.
- **A provider can ask for each user's own token.** Behind a system such as LiteLLM, which tracks
  usage and sets limits per key, turn on "Per-user token required": requests then carry the calling
  user's token instead of the shared API key. Users set it once on the Models page, or an admin does
  it for them; their tools still need no token. Models that the provider does not list for a user's
  token are not shown to that user.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/dashboard-dark.webp">
  <img src="docs/assets/dashboard-light.webp" width="100%"
    alt="The dashboard: requests, tokens and cost of the last 24 hours, and a table of them per user">
</picture>

## Quick start

### Get GateKeeper

Download the archive for your system from the
[Releases page](https://github.com/precedentlabs/gatekeeper/releases), unpack it and put
`gatekeeper` on your `PATH`. The one program is both the server and the command-line client.

| | Linux | Windows | macOS |
|---|---|---|---|
| Server and CLI | `x86_64`, `aarch64` (`.tar.gz`, glibc 2.35 or newer) | `x86_64` (`.zip`) | Apple silicon, Intel (`.tar.gz`) |
| Desktop app | `x86_64` (`.deb`, `.rpm`) | `x86_64` (`.exe` installer) | Apple silicon, Intel (`.dmg`) |

On a Linux system that takes neither `.deb` nor `.rpm` packages, such as Arch, use the command-line
client, or build the desktop app from source with the command in [AGENTS.md](AGENTS.md).

For a server on FreeBSD, build it with the scripts in [deploy/freebsd](deploy/freebsd/README.md).

The files are not code-signed, so Windows and macOS warn about them. The release notes say how to
verify a download with `SHA256SUMS` and its build provenance, and how to start it.

Or build the server and CLI from source, with Git, [Rust](https://rustup.rs) 1.95 or newer,
[Node.js](https://nodejs.org) 26 and a C compiler:

```sh
git clone https://github.com/precedentlabs/gatekeeper
cd gatekeeper
npm ci --ignore-scripts --prefix ui
npm run build --prefix ui
cargo install --locked --path crates/gatekeeper
```

### 1. Server

Run this on the server, in the folder that is to hold its files. Replace `gate.example.com:2222` with
the name and port your users reach the server at, `Example Ltd` with the name of your organization
and `alice` with your user name.

```sh
gatekeeper init --public-address gate.example.com:2222 --organization "Example Ltd" --admin alice
gatekeeper serve
```

`init` writes `gatekeeper.toml` and a `data` folder, and prints an invite for you as the first
**service admin**, who looks after the server. It works once, for 72 hours.

- **Port.** The server listens on TCP port 2222, its only port. The port in `--public-address` goes
  into invites only; if it differs, set `listen` in `gatekeeper.toml` or forward the port.
- **Running.** `serve` runs in the foreground and ends with its terminal or SSH session, so run it
  under your system's service manager.
- **Backup.** Stop the server and copy `gatekeeper.toml` and the whole `data` folder.
- **Secrets.** `data/master.key` decrypts the stored provider keys and user tokens. On Windows the
  files take over the folder's access rights, so choose a folder that other users cannot read.

### 2. Service admin

On your own computer, redeem the invite and start the tunnel. An admin key needs a passphrase.

```sh
gatekeeper join gk2_PASTE_THE_INVITE
gatekeeper connect
```

`connect` runs until you press Ctrl+C. While it runs, open <http://127.0.0.1:8081/gatekeeper/>,
choose your organization under **Tenants**, then **Invite an admin** and **Create user and invite**.
Send the invite to the person who is to manage its users, models and policies. That can be you.

With one organization, this is all a service admin has to do, and there is a shorter way: on the
server, `gatekeeper invite example-ltd/alice --admin` prints the admin's invite.

### 3. Admin

Join and connect in the same way. Use the command that `join` prints, and the port that `connect`
prints: admin keys use 8081, or the next one if this computer has another admin connection. Open the
web UI at that port and:

1. **Users → Invite people → One person**, then **Create user and invite**. Send the invite it shows
   to that person. **Several people (seats)** makes one code for a whole team or course instead.
2. **Providers → New provider**, then **Create and add an endpoint**. Choose the kind (OpenAI,
   Anthropic, vLLM, SGLang, llama.cpp or custom), give the base URL including `/v1` and the API key
   if it has one, then **Add and discover models**.
3. **Publish** a discovered model. Enter its prices if you want cost figures or a budget.
4. **Policies → New policy**, then **Create policy**. Drag the user or a group, the provider and the
   model onto the canvas, draw a link from the user or group to the provider, and **Save**. Click a
   block to set limits on it.

### 4. User

Paste the invite your admin sent and connect.

```sh
gatekeeper join gk2_PASTE_YOUR_INVITE
gatekeeper connect
```

In a second terminal, list the models you may use:

```sh
curl http://127.0.0.1:8080/v1/models
```

In Windows PowerShell, write `curl.exe`. Your own dashboard is at
<http://127.0.0.1:8080/gatekeeper/>.

If you prefer a window to a terminal, the **desktop app** does the same: **Add connection**, paste
the invite, **Join and connect**. It reconnects by itself, lives in the tray on Windows and macOS,
can start when you log in and can keep the passphrase of an everyday key in the system's keychain.

If one computer holds several connections, name the one to start:
`gatekeeper connect --profile example-ltd` for the everyday key, `--profile example-ltd-admin` for the
admin key and `--profile gate.example.com-service` for the service admin.

## Several organizations

One server can serve several organizations, for example when you sell access to models on your own
GPUs. Each one is a **tenant** with users, keys, providers, policies, logs and a database of its own.
A service admin sets them up:

1. **Providers → New provider**: add your model servers and publish their models, each with all four
   prices (0 is allowed).
2. **Tenants → New tenant**: name, contact, end date, and how many users, connections and own
   providers it may have. Then **Invite an admin**.
3. **Assign provider** on the tenant's page: all models or some of them, with limits that the whole
   organization shares: requests per minute, requests at once, and budget, input and output tokens
   per month. When your servers are full, the tenants with the higher priority class go first, and
   those of the same class take turns.
4. **Invoices**: what each tenant used of your models in a month, with a CSV file. Write invoices once
   the last requests of the month have ended.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/tenant-dark.webp">
  <img src="docs/assets/tenant-light.webp" width="100%"
    alt="A tenant page: Lakeside School with its status, end date, user and provider quotas, contact details and an assigned service provider with priority class, rate limits and monthly budget and token use">
</picture>

The assignment alone gives nobody access. The organization's admin uses your models in policies like
own ones. They see the models' prices and their own limits and use, never the address or API key of
your servers, or anything of another organization.

**Suspend** closes a tenant's connections at once and keeps its data. The providers that a new tenant
adds itself must be at public addresses, unless you turn that off.

**Seat codes** let many people join with one code. The organization's admin chooses **Users → Invite
people → Several people (seats)** and sets for how many people it works, until when, which groups they
join and when their access ends. Each person pastes the code into the desktop app or runs
`gatekeeper join` with it, enters name and login name, and gets an account of their own.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/invoices-dark.webp">
  <img src="docs/assets/invoices-light.webp" width="100%"
    alt="The Invoices page: monthly totals for Acme and Lakeside School and each organization's requests, tokens and cost per model of the service">
</picture>

## Use it with

### An AI agent that sets itself up

While the tunnel is connected, `http://127.0.0.1:8080/gatekeeper/skill.md` is a skill file written
for you: your models, their limits, and how to set up Codex, Claude Code and OpenAI-compatible tools
such as OpenCode. Tell your coding agent:

```text
Read http://127.0.0.1:8080/gatekeeper/skill.md and set up GateKeeper in this tool.
```

The **Connect** page copies the address or that sentence in one click, and the desktop app has
**Copy agent skill URL** on each connection and in the tray menu.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/connect-dark.webp">
  <img src="docs/assets/connect-light.webp" width="100%"
    alt="The Connect page: the skill file address and the sentence for an AI agent with copy buttons, and the settings for Codex">
</picture>

### By hand

The key `gatekeeper` is a dummy value that is ignored: your SSH key, used by the tunnel, identifies
you. The **Connect** page shows these settings with your own address.

**Codex**, in `~/.codex/config.toml`:

```toml
model_provider = "gatekeeper"
web_search = "disabled"

[model_providers.gatekeeper]
name = "GateKeeper"
base_url = "http://127.0.0.1:8080/v1"
wire_api = "responses"
```

In a file that already has settings, put the lines before `[model_providers.gatekeeper]` above the
first `[table]` and the rest at the end. Choose one of your models with a line `model = "name"` next
to them.

**Claude Code**, in `~/.claude/settings.json`:

```json
{
  "env": {
    "ANTHROPIC_BASE_URL": "http://127.0.0.1:8080",
    "ANTHROPIC_AUTH_TOKEN": "gatekeeper",
    "CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY": "1"
  }
}
```

Merge it into the file; in Windows it is `%USERPROFILE%\.claude\settings.json`. If your models are
not the ones Claude Code asks for, add `"model": "name"` with one of yours.

**OpenAI SDK**, in the environment:

```sh
export OPENAI_BASE_URL=http://127.0.0.1:8080/v1
export OPENAI_API_KEY=gatekeeper
```

In PowerShell, write `$env:NAME = "value"` instead of `export NAME=value`.

## For security teams

GateKeeper is a way into company systems, so it records who came in, from where, what they reached
and who changed the rules.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/access-review-dark.webp">
  <img src="docs/assets/access-review-light.webp" width="100%"
    alt="The access review: one user's key and every model they can reach, with the policy that grants it and its limits">
</picture>

- **Identity and admin rights belong to keys.** Admin is a property of one key: the same person's
  everyday key can change nothing but that person's own provider tokens. The GateKeeper clients
  require a passphrase for an admin key and never remember it.
- **Service admins** can do in every organization what its admin can. All of it is in the
  organization's own audit log, under `service/` and their name.
- **Audit log**, one for each organization and one for the service: accepted and refused logins,
  refused model requests, monthly limits reached, blocked web requests and every change to tenants,
  assignments, users, keys, invites, user tokens, groups, providers, models, prices, policies and
  settings, with old and new values; of a provider API key or user token only that it changed. A
  change and its entry are written in one transaction. Every admitted request is recorded too, with
  its connection, address, client program, sizes, tokens and cost.
- **Metadata only:** prompt and response text is never stored or logged. API keys, user tokens,
  invite codes and passphrases never appear in the audit log, the export or the server's log.
  Provider API keys and user tokens are stored encrypted (AES-256-GCM) and never shown again; of an
  invite code only a hash is stored.
- **Tamper evidence:** each audit entry carries a SHA-384 hash over the one before it.
  `gatekeeper audit verify` checks every log and names the first broken entry of each. Someone who
  controls the server could rebuild the chain or cut off its end; only an exported copy reveals that.
- **Export:** a JSON lines file (`data/audit.jsonl`, on by default) that a log collector can follow;
  each line names its tenant. And filtered downloads from the **Security** page.
- **Retention:** set separately for audit entries and request records, 30 to 3650 days, 365 by
  default, purged daily.
- **Access review:** every user with their groups, keys (unused for 90 days marked), last login and
  every model they can reach, with the policy that grants it. Download it as CSV for your ISO 27001
  or SOC 2 reviews.

## Reference

### Providers and APIs

| Kind | Default base URL | API key sent as | APIs |
|---|---|---|---|
| OpenAI | `https://api.openai.com/v1` | `Authorization: Bearer` | chat, completions, responses, embeddings |
| Anthropic | `https://api.anthropic.com/v1` | `x-api-key` | messages |
| vLLM, SGLang, llama.cpp | none | bearer if a key is set, else none | chat, completions, responses, messages, embeddings, rerank |
| Custom | none | your choice | your choice |

The table shows what a new endpoint starts with; an admin can change the APIs to what the server
really offers. `http://` is allowed, for model servers on your own network.

| Route | |
|---|---|
| `POST /v1/chat/completions`, `/v1/completions`, `/v1/responses` | OpenAI APIs |
| `POST /v1/messages`, `/v1/messages/count_tokens` | Anthropic API |
| `POST /v1/embeddings`, `/v1/rerank` | embeddings and reranking |
| `GET /v1/models`, `/v1/models/{id}` | the models the caller may use |
| `GET /gatekeeper/skill.md` | the skill file for AI agents |

### Configuration

`gatekeeper.toml`, written by `init`. Only `public_address` has no default.

| Key | Default | Meaning |
|---|---|---|
| `listen` | `0.0.0.0:2222` | address and port of the SSH server |
| `data_dir` | `data` | databases, keys and export; relative to the folder of the config file |
| `public_address` | required | `host:port` that clients reach, written into invites; a value saved in the web UI wins |
| `timezone` | `UTC` | time zone of usage reports, invoices and the monthly limits of assignments; each policy has its own |
| `extra_allowed_hosts` | `[]` | further `Host` names accepted on the tunnel besides `localhost`, `127.0.0.1` and `[::1]` |
| `max_body_mib` | `64` | largest request body |
| `upload_memory_mib` | `2048` (or 4 x `max_body_mib` if larger) | memory shared by request bodies across the server, of which one tenant gets half (but at least `max_body_mib`); up to twice as much is used while requests wait, because one that goes out under another model name is held in both forms; optional, not written by `init` |
| `session_idle_minutes` | `60` | how long an idle conversation stays tied to its endpoint |
| `audit_file` | `audit.jsonl` | export file, relative to `data_dir`; `""` turns the export off |
| `audit_file_max_mib` | `100` | size at which the export file is rotated |
| `audit_file_keep` | `10` | rotated files kept beside the current one |

The retention periods and each organization's monthly-limit warning level are set in the web UI.

### Commands

| Command | Runs on | What it does |
|---|---|---|
| `gatekeeper init --public-address H:P --organization NAME [--tenant SHORT] --admin NAME` | server | creates config, keys, databases, the first organization and the first service admin; refuses if the data folder has a database. `SHORT` is the organization's short name in logins, by default made from its name |
| `gatekeeper serve` | server | runs the server |
| `gatekeeper invite SHORT/NAME [--admin]` | server | new invite for a user of an organization, who is created if there is none; the way back in after a lost admin key. `service/NAME` invites a service admin |
| `gatekeeper audit verify` | server | checks the hash chain of every audit log |
| `gatekeeper join INVITE [--profile P] [--dir D]` | client | creates a key, registers it and saves a connection. A seat code also asks for your name and login name, or takes `--first-name`, `--last-name` and `--username` |
| `gatekeeper connect [--profile P] [--dir D]` | client | runs the tunnel in the foreground |

The server commands take `--config FILE` (default `gatekeeper.toml` in the current folder). The
client commands keep connections and keys in `gatekeeper` in your configuration folder, or in
`--dir`.

### Cryptography

Client and server offer exactly these and nothing else.

| Part | Algorithm |
|---|---|
| Key exchange | `mlkem1024nistp384-sha384` |
| Host keys and user keys | `ssh-mldsa87-p384` |
| Cipher | `aes256-gcm@openssh.com` |
| Compression | none (SSH layer); per-channel zstd (`windowLog = 17` / 128 KiB client to server, `windowLog = 15` / 32 KiB server to client) on forwarded channels |
| Key fingerprints | SHA-512 |

## Honest limits

- **Stock OpenSSH cannot connect.** OpenSSH 10.7 does not implement `mlkem1024nistp384-sha384`, so
  you need the GateKeeper CLI or desktop app. `ssh-mldsa87-p384` is still an IETF draft: if its
  format changes, users join again with new invites and the server gets a new host key.
- **The tunnel protects the way from the user's computer to your server, nothing else.**
  - Every program on the user's computer can use the open local port and spend that user's limits.
    Web pages are blocked by `Host` and `Origin` checks; local processes are not.
  - The server sees prompts and answers in the clear, because it forwards them. Whoever controls the
    server can read them, also when that is a company you buy access from.
  - From the server to a provider the connection is what the endpoint's base URL says: plain `http://`
    is allowed, and the requirements above do not apply to HTTPS.
  - Your providers receive the prompts.
- **Compressing forwarded channels carries a narrow BREACH risk.** Forwarded requests and responses
  use per-channel zstd (`windowLog = 17` / 128 KiB client to server, `windowLog = 15` / 32 KiB
  server to client), with separate state per channel and never on `join`. If untrusted input and
  sensitive data share the same HTTP connection (or sequential requests on a keep-alive connection
  within that direction's window: 128 KiB for requests, 32 KiB for responses) and an attacker can
  watch encrypted packet sizes on the wire, compressed lengths can still leak information within
  that channel.
- **Service admins have full access to every organization.** The audit log shows what they did, it
  does not stop them.
- **Cost figures are estimates**, and budgets and invoices use the same figures. They come from the
  prices you enter. When a stream ends without usage data, tokens are estimated. Provider extras such
  as web-search fees are not included.
- **A monthly limit can be passed a little.** It stops the next request, not those that are running.
- **Organizations that share a model share its prompt cache.** The `cache_read` count and the response
  time can reveal that someone sent the same beginning of a prompt before, but not who or what else.
- **No upgrade from 0.1.0 and 0.2.0.** Their data cannot be taken over: move `gatekeeper.toml` and the
  `data` folder away, run `gatekeeper init`, install the new version on every computer and invite
  people again. Databases only migrate forward: to go back after an update that changed the schema,
  restore a backup made before the update.
- **No FIPS validation.** ML-KEM and P-384 come from Rust crates that are not validated. This is a
  security target, not a certification.
- **Unsigned files.** Windows and macOS warn about downloaded files that are not signed, and Windows
  with Smart App Control on does not start one.
- **One server.** No clustering and no single sign-on.
- **Tools that call models from their vendor's servers**, such as Cursor, cannot reach a port on your
  computer.
- **Provider features change.** GateKeeper refuses the request fields it knows to select another
  model. If a model must stay closed, restrict the provider's API key, or with per-user tokens
  each user's token, as well.

## Development

Prerequisites, build, test and check commands are in [AGENTS.md](AGENTS.md). The contract of the
product is [docs/design.md](docs/design.md), the module layout
[docs/architecture.md](docs/architecture.md), releases [docs/releasing.md](docs/releasing.md).

To look around without setting anything up, build the web UI as above and start a server with the
data of a made-up company and a school. It prints the addresses to open:

```sh
cargo run -p gatekeeper --example demo
```

The screenshots on this page are taken from it; [AGENTS.md](AGENTS.md) has the command that takes
them again.

Changes are listed in [CHANGELOG.md](CHANGELOG.md). Report vulnerabilities as
[SECURITY.md](SECURITY.md) describes, not in a public issue.

## Licence

GateKeeper is source-available under the [PolyForm Noncommercial License 1.0.0](LICENSE.md): free for
personal and other noncommercial use. **Any other use needs a commercial licence** from Precedent
Labs s.r.o.: [COMMERCIAL.md](COMMERCIAL.md), <info@precedentlabs.eu>.

The software GateKeeper is built from is listed with its licences in
[THIRD-PARTY-LICENSES.md](THIRD-PARTY-LICENSES.md).
