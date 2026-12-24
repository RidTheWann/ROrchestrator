# CLAUDE.md

Guidance for Claude Code (claude.ai/code) in this repository.

## What this is

ROrchestrator is a fork of [9Router](https://github.com/decolua/9router) (MIT, decolua and contributors), rewritten in Rust with its own
dashboard, desktop program and brand. It began with the behaviour of 9Router v0.6.5. Newer versions come in through a daily pull request (`tools/9router/sync.mjs`): tables, logos, and code in JavaScript. The dashboard has its own design, but the pages for accounts, address and keys, apps and MITM are those of 9Router.

Sources of 9Router are in two folders only, `crates/rorchestrator-exec/open-sse-bridge/{open-sse,src}` and `crates/rorchestrator-server/connect-ui/vendor`. They stay as 9Router wrote them, so that the sync can replace them: put what has to be different into the `build.mjs` beside them, and run it. Never edit the bundles that it makes.
`LICENSE` keeps the copyright line of 9Router, and README, the Settings page and `/ui/license.txt` name it as the origin: keep that.

## Layout

| Path | What |
|---|---|
| `crates/rorchestrator-server` | server, API, dashboard, CLI; the executable is `rorchestrator` |
| `crates/rorchestrator-server/src/ui`, `crates/rorchestrator-server/ui` | server-rendered dashboard: one Rust module, script and style sheet per page. `ui/css/00-tokens.css` holds the colours and themes, `shell.css` the menu, `look.rs` and `look.js` what a person can choose. `build.rs` takes only the used rules of `ui/source.css`, joins and compresses everything |
| `crates/rorchestrator-server/assets/benchmarks.json` | places of models on public leaderboards, for the ready-made combos (`ui/pages/ready.rs`). Every number needs a source and a day |
| `crates/rorchestrator-server/src/agent` | Agent Chat: `run.rs` the loop, `tools.rs` tools and permissions, `extensions.rs` what other agents have installed, `mcp.rs` MCP client, `rgecosystem.rs` what the model learns about the shell of this computer, `enhance.md` the rules for prompts |
| `crates/rorchestrator-server/assets/rgecosystem` | rules, cards and guides of RGEcosystem, a feature of Agent Chat and not a plugin. Every rule needs a case in `tests/` |
| `crates/rorchestrator-server/src/mitm` | optional MITM service; `system.rs` is the only file that changes the computer |
| `crates/rorchestrator-exec` | upstream calls, token refresh, quota. `js_bridge.rs` runs the JavaScript of 9Router, `assets/9router/own.json` names the services that the Rust code sends for |
| `tools/9router` | takes over a version of 9Router, see `crates/README.md` |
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
```

- Tests use temporary directories and local mock servers. Set `RORCHESTRATOR_OFFLINE=1` (debug builds) and `HTTPS_PROXY=http://127.0.0.1:9` so that nothing reaches a provider; a dead proxy alone falls back to a direct connection.
- `cargo test -p rorchestrator-exec --test web_pages` drives the installed Chrome or Edge against pages made in the test. `RORCHESTRATOR_WEB_WINDOW=1` also opens the sign-in window.
- `node tools/check-pxpipe-atlas.mjs <unpacked pxpipe-proxy 0.18.4>` checks the PXPIPE font and the requests that `api/pxpipe/tests.rs` replays; `--write` makes them again.
- `RO_JS_BRIDGE=0` leaves the JavaScript of 9Router out, `1` uses it in tests too, also for addresses on this computer. It does not know `RORCHESTRATOR_OFFLINE`, so give it a relay or a proxy of the test. `RO_NO_NODE=1` (debug builds) plays a computer without Node.js. Tests that replay recordings begin with `parity::as_recorded()`.
- `RORCHESTRATOR_MITM_FAKE=1` (debug builds) shows the whole MITM page without changing the computer. Never start the real service in a test.
- On Windows a running `rorchestrator.exe` blocks the build: stop it or copy it elsewhere first.

## Rules

- Security comes first: sessions and origin checks, no secrets in HTML, URLs or logs, SSRF checks, `guard.rs`. Audit these before functional logic and mention risks in reviews.
- Only trust forwarding headers from a loopback reverse proxy (`client_ip.rs`).
- The JavaScript of 9Router runs with the rights of the user: it can read files and sees the environment. Read what a sync brings before it is merged. Give it no more than the account of the call. The workflow that makes the bundles runs foreign code and must not get a token that can write.
- Token savers fail open: an error leaves the request as it was.
- Web sessions (`executors/{gemini,muse,perplexity}_web.rs`) use the account of the user as it is. No solving of challenges, no hiding of automation, no made-up browser identity.
- Agent Chat: files, commands, skills and MCP servers only for a user on this computer (`agent::is_here`). Every new tool needs a rule in `tools::permit`; `rgecosystem.rs` may only turn a command back, never permit one. A working folder may come from a stranger: its settings must not start a program without a yes.
- `esc()` every value in HTML; `lit()` is for text of the dashboard, which gets translated.
- The dashboard is for people who are not programmers: plain words, one main action, details behind **Advanced** or a dialog. Without a choice of the user it is plain: no theme, wallpaper or pet.
- Keep it light: blur only on the menu and only over a wallpaper, animate only `translate`, `scale`, `rotate` and `opacity`, no timer per frame, and nothing that moves without `prefers-reduced-motion` and Effects: Off.
- Icons come from `ui/icons.svg` (Lucide, ISC). `ui/logo.svg` is the mark; the desktop icons in `desktop/icons` are drawn from it, with heavier lines below 64 px.
- Never show the name of another product as ours. Conventional Commits; changes go in `CHANGELOG.md`.
