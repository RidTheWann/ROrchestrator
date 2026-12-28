# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## What this is

ROrchestrator — a Rust fork and rewrite of [9Router](https://github.com/decolua/9router) (MIT, decolua and contributors). It is a local AI routing gateway with its own server-rendered dashboard, desktop app, and brand. It exposes one OpenAI-compatible endpoint (`/v1/*`) and routes traffic across 40+ upstream providers with format translation, model-combo fallback, multi-account fallback, OAuth/API-key credential management, token refresh, quota/usage tracking, Agent Chat, and optional MITM interception.

Two main artifacts live in this repo:
- The **dashboard + gateway server** (`crates/rorchestrator-server`, binary `rorchestrator`) — the Axum/Rust server that performs all routing and serves `/dashboard` and `/v1`.
- The **desktop application** (`desktop/`) — a separate Tauri app with its own `Cargo.toml` and `Cargo.lock`.

Sources of 9Router are in two folders only, `crates/rorchestrator-exec/open-sse-bridge/{open-sse,src}` and `crates/rorchestrator-server/connect-ui/vendor`. They stay as 9Router wrote them, so that the daily sync (`tools/9router/sync.mjs`) can replace them: put what has to be different into the `build.mjs` beside them, and run it. Never edit the bundles that it makes.
`LICENSE` keeps the copyright line of 9Router, and `README.md`, the Settings page, and `/ui/license.txt` name it as the origin: keep that.

## Layout

| Path | What |
|---|---|
| `crates/rorchestrator-server` | Axum server, API routes, dashboard, CLI; the executable is `rorchestrator` |
| `crates/rorchestrator-server/src/ui`, `crates/rorchestrator-server/ui` | Server-rendered dashboard: one Rust module, script, and style sheet per page. `ui/css/00-tokens.css` holds colors and themes, `shell.css` the menu, `look.rs` and `look.js` user preferences. `build.rs` selects only used rules from `ui/source.css`, joins, and compresses everything |
| `crates/rorchestrator-server/assets/benchmarks.json` | Model rankings on public leaderboards for ready-made combos (`ui/pages/ready.rs`). Every number needs a source and a date |
| `crates/rorchestrator-server/src/agent` | Agent Chat: `run.rs` the loop, `tools.rs` tools and permissions, `extensions.rs` installed agent extensions, `mcp.rs` MCP client, `rgecosystem.rs` host shell guidance, `remote.rs` remote control (paired devices), `proof.rs` checks an answer against what has happened, `room.rs` what leaves a full conversation, `team.rs` the members of an orchestrator combo, `voice.rs` speech to text and back for dictation and calls, `web.rs` search and public pages, `system.md` and `enhance.md` prompt rules |
| `crates/rorchestrator-server/assets/rgecosystem` | Rules, cards, and guides of RGEcosystem (a feature of Agent Chat, not a plugin). Every rule needs a case in `tests/` |
| `crates/rorchestrator-server/src/mitm` | Optional MITM service; `system.rs` is the only file that changes the computer |
| `crates/rorchestrator-exec` | Native Rust upstream calls, executors (including `trae`, `windsurf`, `devin_cli`), BoringSSL TLS clients (`wreq`), CDP + `Xvfb` browser automation, token refresh, quota, and usage; `js_bridge.rs` + `assets/9router/own.json` provide the opt-in 9Router JS sidecar (`RO_JS_BRIDGE=1`) |
| `crates/rorchestrator-translator` | Request/response translation across client and provider formats, session & signature helpers |
| `crates/rorchestrator-stream` | Streaming SSE/chunk translation, restoration, and robustness against malformed upstream streams |
| `crates/rorchestrator-rtk` | Pre-translate RTK token savers that compress `tool_result` content in place |
| `crates/rorchestrator-providers` | Provider, model, capability, and pricing tables (`assets/*.json`) plus Rust helpers |
| `crates/rorchestrator-db` | SQLite persistence layer (`driver.rs`, `schema.rs`, `migrate.rs`, per-entity repos) |
| `crates/jsval` | Lightweight JSON/JS-semantics helper crate used across the workspace |
| `crates/parity` | Replays recorded reference cases (`cases/`) against the Rust code |
| `desktop/` | Tauri desktop program with its own `Cargo.toml` and `Cargo.lock`; `src/browser.rs` and `bar/` are its small browser |
| `skills/` | Agent skill definitions for ROrchestrator endpoints and workflows |
| `tools/` | Maintainer helper scripts: `tools/check-pxpipe-atlas.mjs`, and `tools/9router`, which takes over a version of 9Router (`crates/README.md`) |

## Commands

Setup and gateway server (run from repo root):
```bash
cp .env.example .env
cargo check --locked -p rorchestrator-server            # fastest feedback
cargo build --locked -p rorchestrator-server
cargo run --locked -p rorchestrator-server
```
- Building from source requires `cmake`, `perl`, `nasm`, and `libclang`/LLVM for BoringSSL (`wreq`). On Windows with Strawberry Perl, exclude `C:\Strawberry\c\bin` from `PATH` and set `LIBCLANG_PATH=C:\Program Files\LLVM\bin`.
- Default runtime address is `HOSTNAME=127.0.0.1`, `PORT=20128` (dashboard at `/dashboard`, API at `/v1`).
- Keep `Cargo.lock` unchanged unless explicitly adding/updating dependencies; always pass `--locked`.
- On Windows, a running `rorchestrator.exe` blocks the build: stop it or copy it elsewhere first.

Tests:
```bash
cargo test --locked -p rorchestrator-server --test server name_of_test
cargo test --locked -p rorchestrator-providers -p rorchestrator-stream -p rorchestrator-exec
cargo test --locked --workspace
```
- Tests use temporary directories and local mock servers. Set `RORCHESTRATOR_OFFLINE=1` (debug builds) and `HTTPS_PROXY=http://127.0.0.1:9` so nothing reaches a real provider; a dead proxy alone falls back to a direct connection.
- On Windows, compiling all `rorchestrator-server` test binaries in parallel can trigger `os error 1455` (paging file too small). Prefer `-j 2` for `rorchestrator-providers`/`rorchestrator-stream`/`rorchestrator-exec` and `-j 1` for `rorchestrator-server`.
- `cargo test --locked -p rorchestrator-exec --test web_pages` drives installed Chrome or Edge against local test pages. Set `RORCHESTRATOR_WEB_WINDOW=1` to also test the sign-in window.
- Parity/wire suites (`crates/parity`, `cargo test --locked -p rorchestrator-exec --test parity --test wire`) replay recorded 9Router cases against the Rust implementation.
- `node tools/check-pxpipe-atlas.mjs <unpacked pxpipe-proxy 0.18.4>` checks the PXPIPE font and the requests that `api/pxpipe/tests.rs` replays; `--write` regenerates them.
- Native Rust is the default (`RO_JS_BRIDGE` unset or `0`). Set `RO_JS_BRIDGE=1` to opt into the 9Router JavaScript bridge (also in tests and for loopback addresses); it does not know `RORCHESTRATOR_OFFLINE`, so give it a relay or test proxy. `RO_NO_NODE=1` (debug builds) simulates a host without Node.js. Tests that replay recordings begin with `parity::as_recorded()`.
- `RORCHESTRATOR_MITM_FAKE=1` (debug builds) shows the full MITM page without changing the computer. Never start the real MITM service in a test.
- `RORCHESTRATOR_REMOTE_FAKE=https://<host>` (debug builds) stands for the address of a tunnel, so that remote control can be tried without one.

## Architecture

### Request flow (the thing to understand first)
`/v1/*` request
→ `crates/rorchestrator-server/src/lib.rs` (`entry` + `guard.rs`, rewriting `/v1/*` → `/api/v1/*`)
→ `crates/rorchestrator-server/src/chat/handler.rs` (parse, `chat/combo.rs` combo expansion, `chat/accounts.rs` account selection, `chat/fallback.rs` fallback loop)
→ `crates/rorchestrator-server/src/chat/core.rs` (format detection, `rorchestrator-rtk` token savers, `rorchestrator-translator` request translation, dispatch to `rorchestrator-exec`, retry/refresh)
→ `crates/rorchestrator-exec/src/executors/*` (per-provider upstream call; `default.rs` handles OpenAI/Anthropic-compatible providers)
→ `crates/rorchestrator-stream` (stream translation, tool-name restoration, resilience)
→ SSE/JSON back to client.

`crates/rorchestrator-server/src/chat/` is the server-side orchestration layer; `rorchestrator-exec`, `rorchestrator-translator`, and `rorchestrator-stream` hold the provider-agnostic engine. Cross that boundary consciously.

### Translator & stream engine (`rorchestrator-translator`, `rorchestrator-stream`)
- Pivots through **OpenAI as the intermediate format**. Fragile pairs (thinking blocks, thought signatures, tool IDs, non-base64 images, `is_error`) use direct routes to avoid lossy double-hops.
- Binary or custom-protocol upstreams (Kiro EventStream, Cursor protobuf, Qoder, CommandCode, CDP-backed web executors) are handled inside their own executors under `crates/rorchestrator-exec/src/executors/`, not in the generic translator.
- Reuse shared constants and helpers from `rorchestrator-providers` and `rorchestrator-translator/src/default_signatures.rs` rather than hardcoding provider/model strings.

### Provider registry & executors (`rorchestrator-providers`, `rorchestrator-exec`)
- Provider, model, capability, pricing, and CodeBuddy metadata live in `crates/rorchestrator-providers/assets/{providers,registry,capabilities,pricing,codebuddy}.json`, paired with Rust helpers in `crates/rorchestrator-providers/src/`.
- Wire-ordered TLS clients (`claude_tls_client.rs`, `grok_tls_client.rs`, `opencode_tls_client.rs`) use native **BoringSSL** via `wreq` + `wreq-util` (`Chrome146` macOS emulation for Grok, captured Claude Code 2.1.337 TLS options + `OrigHeaderMap` wire header ordering/casing for Claude, verbatim cipher list for OpenCode), with proxy support, certificate-error fallback, and the `RORCHESTRATOR_OFFLINE=1` gate. Building from source requires `cmake`, `perl`, `nasm`, and `libclang`/LLVM (on Windows with Strawberry Perl, exclude `C:\Strawberry\c\bin` from `PATH` so MSVC `cl.exe` is used).
- Native Rust is the default for all requests, sign-ins, and refreshes, including `trae`, `windsurf`, and `devin-cli` (with a pure-Rust `--internal-devin-mcp` stdio bridge). The optional JS sidecar (`js_bridge.rs`) is opt-in only via `RO_JS_BRIDGE=1`.
- Web executors use `crates/rorchestrator-exec/src/browser.rs`, which drives local Chrome/Edge directly over CDP and automatically spawns `Xvfb` on headless Linux for headed login windows.

### Persistence (`rorchestrator-db`)
State is stored in SQLite under `crates/rorchestrator-db/src/` (`driver.rs`, `schema.rs`, `migrate.rs`, and per-entity modules such as `connections.rs`, `combos.rs`, `api_keys.rs`, `settings.rs`, `usage.rs`, `request_details.rs`, `proxy_pools.rs`, `nodes.rs`).
- Data directory resolves via `crates/rorchestrator-db/src/data_dir.rs` (`DATA_DIR`, else `~/.rorchestrator`, or `%APPDATA%\rorchestrator` on Windows).

### RTK token saver (`rorchestrator-rtk`)
Pre-translate hooks that compress `tool_result` content in place to reduce token usage. **Fail-open**: any error leaves the request body untouched — never abort a request from a token saver. Skip error results to preserve traces.

## Conventions, security & rules

- **Security comes first**: on reviews, changes, and PRs, audit authentication, sessions and origin checks, credential/token storage and leaks (no secrets in HTML, URLs, or logs), header manipulation (`X-Forwarded-For`), SSRF checks, and `guard.rs` before functional logic. Always include explicit security warnings/notes when reporting reviews or risky changes.
- Only trust forwarding headers from a loopback reverse proxy (`crates/rorchestrator-server/src/client_ip.rs`).
- The JavaScript of 9Router runs with the rights of the user: it can read files and sees the environment. Read what a sync brings before it is merged. The workflow that makes the bundles runs foreign code and must not get a token that can write.
- Security-sensitive env vars: `JWT_SECRET` (session signing; generated in `DATA_DIR` if empty), `INITIAL_PASSWORD` (default `123456` — must override), `API_KEY_SECRET`, `MACHINE_ID_SALT`, `HOSTNAME` (`127.0.0.1` for local-only), `AUTH_COOKIE_SECURE`. Full contract in `.env.example`.
- `devin-cli` (`executors/devin_cli.rs`) spawns the local `devin` CLI with `DEVIN_PERMISSION_MODE=bypass` for non-interactive headless execution; keep the server bound to loopback (`127.0.0.1`) or protected by strong API-key authentication when enabled.
- Web sessions (`executors/{gemini,muse,perplexity}_web.rs`) use the user's account as it is. Do not solve/bypass CAPTCHAs or bot challenges.
- Agent Chat: files, commands, skills, and MCP servers are only for a local user (`agent::is_here`), or a device that this user has paired (`agent/remote.rs`). Such a device gets the routes in `remote::may` and nothing else, so a new route is shut for it until it stands there; what changes the computer or lets others in needs `Who::here()`, which is never true for a device. It may choose every mode, as the user decided. Its way in is Tailscale or the direct address of the tunnel, not the relay. Every new tool needs a rule in `tools::permit`. Only the mode `ultra` skips these rules, because the user asked for a mode that asks for nothing; `auto` keeps asking before dangerous commands, secrets and files that control other programs; `rgecosystem.rs` may only reject a command, never permit one. Untrusted working directories must never execute programs without explicit user approval.
- Voice (`agent/voice.rs`, `ui/js/agent-voice.js`): the microphone is on only after a click and while the page shows it, and nothing that is said is a yes to a step (`act("answer")` only for `ask_user`). Paired devices have no voice. The page's rules allow no scripts from blobs, so the audio code is a file of its own (`ui/listen.js`). The desktop program gives the microphone to the dashboard only, never to the small browser; on macOS it has none for that reason.
- The web for the agent (`agent/web.rs`): only public addresses (`api/web/ssrf.rs`), each hop checked and pinned, and a redirect to another site goes back to the model instead of being followed. A yes is for one site.
- Update (`update.rs`): only after a click with a session, only files of the release of this repository whose SHA-256 is that of GitHub, and not while the agent works. What cannot be replaced safely gets a text that says what to do.
- The members of a team (`agent/team.rs`) only read, and what `tools::permit` would ask the user for is refused for them in every mode, `ultra` included: the user agreed to the provider of the lead, not to those of all members. `run::Inside` marks their requests; it is an extension of the request, so no HTTP client can set it. How much a model takes in stands only in `chat/window.rs`.
- The agent must not over-engineer or make things up: `system.md` says so ("Only what is needed", "Only what you know") and `proof.rs` checks it by code when a turn ends. The model gets a finding back once, then the user sees it. Only what can be looked up counts, so that a right answer is never sent back.
- The small browser of the desktop program (`desktop/src/browser.rs`) shows foreign pages: they have a profile of their own, so no session of the dashboard, and get no command of the program (only the bar does). It has two tabs at most and one small sign-in window, and is made only when it is opened. A page never opens a window without a click, reads the clipboard, or stands under the address of another. Low memory comes first there, but a saving never stops music (`FOR_COMPUTERS` keeps the page for computers) or breaks a sign-in. Only a site in that list is loaded again when a link has led there with the wrong page (`reload`, never `load_url`: an address that a page has chosen must not look like one that was typed).
- Dashboard/UI:
  - `esc()` every value in HTML; `lit()` is for dashboard text that gets translated.
  - Design for non-programmers: plain words, one main action, details behind **Advanced** or a dialog. The default look is light glass: black and white, with a soft light (`.scene.glow`) behind the menu, the chat list and the frames. Chat and code stay on solid sheets (`--sheet`). No other wallpaper, theme, or pet unless chosen by the user.
  - Keep it light: blur only on the menu and only over a drawing or picture, never over the soft light; animate only `translate`, `scale`, `rotate`, and `opacity`; no per-frame timers; respect `prefers-reduced-motion` and Effects: Off.
  - One content, two frames: the browser opens `/dashboard/usage`, the desktop program opens Agent Chat and sets `window.roWindow` (`ui/first.js` → `data-frame="window"`). That mark is for looks only, never for access.
  - Agent Chat: `agent.js` is the open chat, `agent-list.js` the list and what other chats want, `agent-score.js` the steps on one line, `agent-panels.js` steps and dialogs, `agent-remote.js` remote control on both sides, `agent-voice.js` dictation, reading out and calls. The logo is always `ui/logo.svg` as it is; a small ring at its corner says how a chat is doing, and each state has a shape of its own. There is one sidebar: the chats, and below them the menu above Settings. A question of another chat can only be allowed once, and only when all of it is on the screen.
  - Icons come from `ui/icons.svg` (Lucide, ISC). `ui/logo.svg` is the mark; desktop icons in `desktop/icons` derive from it with heavier lines below 64 px.
- Never show the name of another product as ours.
- Versioning & commits: use Conventional Commits (`fix(translator): …`, `feat(...)`), and record notable changes in `CHANGELOG.md`.
