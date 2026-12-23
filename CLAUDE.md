# CLAUDE.md

Guidance for Claude Code (claude.ai/code) in this repository.

## What this is

ROrchestrator is a fork of [9Router](https://github.com/decolua/9router) (MIT, decolua and contributors), rewritten in Rust with its own
dashboard, desktop program and brand. The goal is the same behaviour as 9Router, plus our own features: the `orchestrator` combo strategy, Agent Chat and the desktop.

The sources of 9Router are **not** in this repository. Compare with a separate checkout (on the main machine: `D:\9router`). Never copy it into the repository.
`LICENSE` keeps the copyright line of 9Router, and README, the Settings page and `/ui/license.txt` name it as the origin: keep that.

## Layout

| Path | What |
|---|---|
| `crates/rorchestrator-server` | server, API, dashboard, CLI; the executable is `rorchestrator` |
| `crates/rorchestrator-server/src/ui`, `crates/rorchestrator-server/ui` | server-rendered dashboard: one Rust module, script and style sheet per page; `ui/css/theme.css` holds the look |
| `crates/rorchestrator-server/src/agent` | Agent Chat: `run.rs` the loop, `tools.rs` tools and permissions, `extensions.rs` what other agents have installed, `mcp.rs` MCP client, `enhance.md` the rules for prompts |
| `crates/rorchestrator-server/src/mitm` | optional MITM service; `system.rs` is the only file that changes the computer |
| `crates/rorchestrator-exec` | upstream calls, token refresh, quota |
| `crates/rorchestrator-translator`, `rorchestrator-stream`, `rorchestrator-rtk` | request translation, streaming, token savers |
| `crates/rorchestrator-providers` | provider, model and price tables |
| `crates/rorchestrator-db` | SQLite |
| `crates/parity` | replays calls recorded from 9Router (`cases/`) against the Rust code |
| `desktop` | Tauri program with its own lockfile |

## Commands

```bash
cargo check --locked -p rorchestrator-server            # fastest feedback
cargo build --locked -p rorchestrator-server
cargo test --locked -p rorchestrator-server --test server name_of_test
cargo test --locked --workspace
node tools/sync-9router.mjs D:/9router --check   # do our provider tables match? without --check: update them
```

- Tests use temporary directories and local mock servers. Set `RORCHESTRATOR_OFFLINE=1` (debug builds) and `HTTPS_PROXY=http://127.0.0.1:9` so that nothing reaches a provider; a dead proxy alone falls back to a direct connection.
- `cargo test -p rorchestrator-exec --test web_pages` drives the installed Chrome or Edge against pages made in the test. `RORCHESTRATOR_WEB_WINDOW=1` also opens the sign-in window.
- `node tools/check-pxpipe-atlas.mjs <unpacked pxpipe-proxy 0.18.4>` checks the PXPIPE font and the requests that `api/pxpipe/tests.rs` replays; `--write` makes them again.
- `RORCHESTRATOR_MITM_FAKE=1` (debug builds) shows the whole MITM page without changing the computer. Never start the real service in a test.
- On Windows a running `rorchestrator.exe` blocks the build: stop it or copy it elsewhere first.

## Rules

- Security comes first: sessions and origin checks, no secrets in HTML, URLs or logs, SSRF checks, `guard.rs`. Audit these before functional logic and mention risks in reviews.
- Only trust forwarding headers from a loopback reverse proxy (`client_ip.rs`).
- Token savers fail open: an error leaves the request as it was.
- Web sessions (`executors/{gemini,muse,perplexity}_web.rs`) use the account of the user as it is. No solving of challenges, no hiding of automation, no made-up browser identity.
- Agent Chat: files, commands, skills and MCP servers only for a user on this computer (`agent::is_here`). Every new tool needs a rule in `tools::permit`. A working folder may come from a stranger: its settings must not start a program without a yes.
- `esc()` every value in HTML; `lit()` is for text of the dashboard, which gets translated.
- Icons come from `ui/icons.svg` (Lucide, ISC).
- Never show the name of another product as ours. Conventional Commits; changes go in `CHANGELOG.md`.
