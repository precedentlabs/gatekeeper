# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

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
