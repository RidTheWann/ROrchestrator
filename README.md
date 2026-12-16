<div align="center">

# ROrchestrator

**Local-first interactive AI coding assistant & terminal orchestrator for Claude Code and Google Antigravity.**

[![Release](https://img.shields.io/github/v/release/RidTheWann/ROrchestrator?style=flat-square&color=0ea5e9)](https://github.com/RidTheWann/ROrchestrator/releases/latest)
[![CI](https://img.shields.io/github/actions/workflow/status/RidTheWann/ROrchestrator/ci.yml?branch=main&style=flat-square&label=CI)](https://github.com/RidTheWann/ROrchestrator/actions/workflows/ci.yml)
[![Go Version](https://img.shields.io/badge/Go-1.22%2B-00ADD8?style=flat-square&logo=go&logoColor=white)](https://go.dev/)
[![Platforms](https://img.shields.io/badge/platforms-Windows%20%7C%20Linux%20%7C%20macOS-475569?style=flat-square)](#installation)
[![License](https://img.shields.io/badge/license-Apache--2.0-22c55e?style=flat-square)](LICENSE)

[Quick Start](#quick-start) · [Interactive Mode](#interactive-mode-ro) · [Installation](#installation) · [CLI Reference](#cli-reference) · [Cache Intelligence](#token-optimization--cache-intelligence) · [Configuration](#configuration) · [Security](#security--privacy)

</div>

---

**ROrchestrator** (`RO`, with full backward compatibility for `rorch`) turns your terminal into a fast, cache-aware coding workspace backed by two official native CLIs: **Claude Code** (`claude`) and **Google Antigravity** (`agy`).

Launch `RO` inside any Git repository to type natural-language coding tasks interactively—or script workflows with `RO "<task>"` and `rorch`. ROrchestrator routes tasks intelligently, builds targeted context with its local **Cache Intelligence Engine**, preserves native provider sessions across turns, verifies edits with your project's own build/lint/test suite, and reports usage honestly.

> [!IMPORTANT]
> **Bring your own tools and accounts.** ROrchestrator does not resell, share, wrap, or proxy any AI subscription, API key, or account. You install and sign in to `claude` and/or `agy` through their official installers and login flows. ROrchestrator executes them strictly as local subprocesses on your machine under each provider's terms.
>
> *ROrchestrator is an independent open-source project and is not affiliated with, endorsed by, or sponsored by Anthropic or Google.*

---

## Why ROrchestrator? *(Beyond Any Single-Agent CLI)*

| Capability | What it does |
|---|---|
| **Dual-Agent Arena (`RO compete`)** | Runs **Claude Code AND Antigravity in parallel** inside isolated Git worktrees (or, for projects without git such as local games, private copies of the project folder), verifies both with your project's own build/lint/test suite, ranks them objectively, and lets you apply the winner with one command (`/apply best`). |
| **Plan + Cross-Provider Critique (`RO plan --critique`)** | Drafts a read-only architecture plan with one provider, has the **other provider critique it for blind spots**, and executes the approved plan with `/execute`—before a single line of code is edited. |
| **Unified Project Rules (`RO.md` / `AGENTS.md` / `CLAUDE.md`)** | Automatically discovers project instruction files and injects them into the deterministic stable prompt prefix for **both** Claude Code and Antigravity (secret-redacted & injection-scanned). |
| **Time-Travel Checkpoints (`/checkpoint`, `/restore`)** | Lightweight named workspace snapshots under `.rorch/checkpoints/` (plus single-turn `/undo`) so you can experiment aggressively and roll back in milliseconds without rewriting Git history. |
| **Interactive Terminal (`RO`)** | Natural-language prompts, `@file` + `Tab` autocomplete, live streaming, `/diff`, `/review --cross`, provider badges, and separate native session continuity per provider. |
| **Intelligent Provider Router & Safe Failover** | Evaluates installed CLIs, verified auth, detected capabilities, reported quota, configurable task preferences, and optional local historical reliability—shown as `[RO PROVIDER ROUTER]` strictly separate from `[RO ROUTER]` model/effort selection—with failure-classified, workspace-safe failover (`general.auto_failover = true`). |
| **Cache Intelligence Engine** | Content-addressed SHA-256 local artifact cache (`.rorch/cache/`) + stable prompt prefixes—kept strictly separate from provider-managed prompt caching with honest 3-category reporting. |
| **Zero Telemetry & Zero Proxy** | Runs official native CLIs locally with strict secret exclusion, prompt-injection fencing, and static Go binaries (no Node.js runtime, no API proxy, no credential extraction). |

---

## Quick Start

### 1. Install `RO` (includes `rorch`)

**Windows (PowerShell):**
```powershell
irm https://raw.githubusercontent.com/RidTheWann/ROrchestrator/main/install.ps1 | iex
```

**Linux / macOS:**
```sh
curl -fsSL https://raw.githubusercontent.com/RidTheWann/ROrchestrator/main/install.sh | sh
```

### 2. Verify provider CLIs & launch

```sh
RO doctor                              # verify git, claude / agy, auth status, and checks
cd your-project
RO                                     # start interactive terminal mode
```

Or run one-shot and multi-agent workflows directly:

```sh
RO "Fix the off-by-one bug in pagination"
RO --agent claude "Refactor the session manager"          # explicit provider override
RO --agent antigravity "Propose a plugin architecture"    # explicit provider override
RO compete "Add rate limiting middleware" --apply best    # Claude vs Antigravity head-to-head
RO compete --copy "Add a double-jump to the player"       # same, on folder copies (no git needed)
RO plan --critique "Migrate auth to JWT rotation"         # read-only plan + 2nd-provider critique
RO "Explain the retry logic" --dry-run                    # inspect [RO PROVIDER ROUTER] + [RO ROUTER] with zero model calls
```

---

## Interactive Mode (`RO`)

Running `RO` (or `rorch interactive`) inside a repository opens the interactive terminal assistant:

```text
╭─ RO 1.3.1 ─────────────────────────────────────────────────╮
│ ~/Projects/example                                         │
│ ● claude  work (Max)   ◆ agy  Connected                    │
│ cache on (42 entries) · routing AUTO                       │
╰────────────────────────────────────────────────────────────╯
  Type a task, /help for commands, Ctrl+D or /exit to quit.

> add a retry to the HTTP client
✻ Gathering context… · 2s · Ctrl+C to stop
● claude · work · sonnet · high
  I'll add a bounded retry with backoff…
  ⏺ Edit(internal/http/client.go)
✓ Done · claude (implement) · 1m0s · $0.0719 · session s-20261215-1…

╭────────────────────────────────────────────────────────────╮
│ > /compete Add refresh token rotation to auth middleware   │
╰────────────────────────────────────────────────────────────╯
  AUTO · claude:work(Max) · antigravity · Model auto · … · /help
[ARENA] detecting providers and building shared context
[COMPETE] running antigravity vs claude in parallel isolated worktrees
...
Dual-Agent Arena Scorecard (18.4s):
  PROVIDER       STATUS   SCORE  CHECKS  FILES  DIFF      DURATION
  ★ claude       success  105    3/3 ok  2      64 lines  14.2s
  antigravity    success  105    3/3 ok  2      71 lines  18.1s

Winner: claude — claude tied on score (105) and won tie-break (faster / cleaner)
Apply winner with `/apply best`, or choose explicitly with `/apply claude` or `/apply antigravity`.
```

### Key Interactive Features

- **Intelligent Provider Router (v0.9):** Deterministic, explainable, locally computed provider selection (the `Provider Router` stage) kept strictly separate from model and thinking-effort selection (the `Router` stage). Enforces hard eligibility checks (verified auth, detected capabilities, session ownership, reported quota exhaustion), supports configurable per-task preferences and optional local historical reliability, and lets you override anytime with `RO --agent claude|antigravity "<task>"` or `/provider auto|claude|antigravity`. See [docs/router.md](docs/router.md).
- **Model capability intelligence (v0.9.5):** a local registry of what each CLI reports about its models (tri-state capabilities: supported / unsupported / unknown; unknown is never guessed), with a cached, TTL-bound discovery that keeps a failed discovery distinct from an unavailable model. `RO models --capabilities`, `RO models --details <model>` and `/models`. See [docs/models.md](docs/models.md).
- **Session intelligence and context transfer (v0.9.5):** versioned, checksummed, lock-protected session records with status (`active`, `running`, `interrupted`, `native_missing`, `archived`), crash recovery, decisions and pending work, checkpoint links, and explicit cross-provider or cross-account transfer through a compact context package (native sessions are never transferred). See [docs/sessions.md](docs/sessions.md) and [docs/context-transfer.md](docs/context-transfer.md).
- **Adapter architecture (v0.9.5):** provider CLIs are compiled-in adapters registered in one place with optional capability interfaces; no code is loaded at run time. See [docs/adapters.md](docs/adapters.md).
- **Accounts, quota and model routing (v0.8):** several Claude Code accounts with `/account use <id>` (Antigravity: one native account), `/quota` dashboards from what the CLIs report, and per-task model and thinking-effort selection shown as a `Router` decision. You can always override with `/model` and `/effort`. A status line under the input box shows provider · accounts · model · effort · routing · quota · branch. See [docs/accounts.md](docs/accounts.md), [docs/quota.md](docs/quota.md) and [docs/router.md](docs/router.md).
- **Composer (v1.1)**: input sits in a rounded box with the status line under it, like Claude Code; a sent prompt stays on screen as `> text`. Typing `/` opens a command menu, `Ctrl+R` searches history, `Ctrl+G` opens `$EDITOR`, and `Esc` discards the input.
- **Responses (v1.1)**: each response starts with a header marked and colored per provider (`● claude` in orange, `◆ agy` in blue) with account, model and effort; tool calls show as `⏺ Edit(path)` and failed ones as `⎿ error`; preparation stages collapse into one `✻` activity line (`--verbose` prints each). Markdown, code fences and diffs stay readable without color, and `RO_ASCII=1` swaps every mark for an ASCII one.

- **Dual-Agent Arena & Plan+Critique**: Pit Claude Code and Antigravity head-to-head with `/compete <task>` + `/apply best`, or draft & cross-critique plans read-only with `/plan --critique <task>` + `/execute`.
- **Per-Provider Session Continuity**: Follow-up prompts automatically resume the matching native Claude Code (`--resume`) or Antigravity (`--conversation`) session. Switching providers via `/provider` updates the status line (`CLAUDE · …`; piped input keeps the `/RO (claude) > ` badge) and maintains separate histories per provider.
- **Automatic Provider Failover**: In `auto` routing mode (`general.auto_failover = true`), if the primary provider hits a rate limit or temporary unavailability, or its CLI program crashes (v1.0), before modifying files (never on auth/execution/verification failures or resumed sessions), ROrchestrator automatically fails over to the highest-ranked eligible backup provider with a clean session.
- **Crash diagnosis (v1.0)**: when a provider CLI itself crashes (a Bun or Node.js runtime crash report, a Go panic, or termination by `SIGABRT`/`SIGSEGV`/...), the error says so in one line, for example `the Bun runtime inside the CLI crashed: panic: ...`, instead of a generic execution error, and names the other provider to use meanwhile. Exit code `5`.
- **Time breakdown (v1.0)**: the task summary shows where the time went (`Time:` in interactive mode, `Time spent` in `RO run`): `index · providers · prepare · agent · other`, where `agent` is the provider CLI itself. `--json` reports it as `timings` (nanoseconds, like `duration`).
- **Faster start (v1.0)**: provider detection runs while the project index is built; a CLI's `--version` and `--help` are read at the same time; and in interactive mode a sign-in confirmed by the CLI is reused for up to 10 minutes by tasks (an authentication failure forgets it at once, and `/status`, `/provider` (without arguments), `/account` and `/doctor` always ask the CLI again). A cold index of 3,000 files went from about 8.6s to 1.2s in our measurements.
- **Mistyped commands are not tasks (v1.0)**: `RO Doctor` (a command in other letter case, on its own) stops with `did you mean RO doctor?` instead of sending one word to a provider, and in interactive mode a lone `exit`, `doctor`, `undo`, ... without its `/` prints which command it names. Sentences are always tasks.
- **Line Editing, `@file` Autocomplete & Multiline Input**:
  - Arrows, `Home`/`End` (`Ctrl+A`/`Ctrl+E`), `Alt+B`/`Alt+F` word jump, `Ctrl+U`/`K`/`W` edit keys, and `Up`/`Down` history.
  - Press `Tab` to autocomplete slash commands, saved `/session resume <id>` IDs, and **`@file` project paths** anywhere inside a prompt (secret files are automatically excluded).
  - Multiline prompts via trailing `\`, triple-quoted blocks (`""" ... """`), `Alt+Enter` / `Ctrl+J`, or bracketed paste.
  - `Ctrl+C` cancels the current input line or aborts only the running agent task and returns to the prompt. `Ctrl+D` on an empty line exits cleanly.
- **Non-TTY Fallback**: Piped stdin/stdout, CI environments, or `TERM=dumb` automatically fall back to a clean plain-text line reader with zero raw terminal escape codes.
- **Private Prompt History**: Stays **in memory by default**. Optional persistence (`repl.persist_history = true`) stores non-secret entries outside the project under `~/.local/state/rorchestrator/history` (`0600`) and skips prompts matching secret patterns.

### Slash Commands

| Command | Description |
|---|---|
| `/help` | Show interactive commands and keyboard shortcuts |
| `/status` | Show project, provider availability/auth, cache status, and active sessions |
| `/compete [--copy\|--worktree] <task>` *(alias `/arena`)* | Run Claude Code vs Antigravity in parallel and score both objectively: in git worktrees, or in copies of the project folder when there is no git repository (`--copy` forces copies) |
| `/apply [best\|claude\|antigravity]` | Apply an Arena competitor's changes into your working tree. `best` applies the winner only if its checks passed (name the candidate to apply it anyway); files you edited after the arena started are never overwritten |
| `/plan [--critique] <task>` | Draft a read-only plan (with optional second-provider critique) |
| `/execute` *(alias `/approve`)* | Execute the approved `/plan` from the current session |
| `/diff [path...]` | Show colorized uncommitted git changes (secret hunks stripped) |
| `/review [--cross] [path...]` | Run read-only code review (or cross-agent review) directly inside `RO` |
| `/undo` | Safely revert only the files modified/created by the most recent agent turn |
| `/checkpoint [name\|list]` | Capture or list named workspace checkpoints (non-destructive) |
| `/restore <id\|name>` | Time-travel working tree back to any saved checkpoint |
| `/rules` | Show unified project rule files (`RO.md`, `AGENTS.md`, `CLAUDE.md`, `.rorch/rules.md`) |
| `/context [query]` | Show index stats or preview which files are retrieved for a query |
| `/provider` | List available providers and active routing selection |
| `/provider auto\|claude\|antigravity` | Switch active routing preference |
| `/session` | Show active ROrchestrator and native provider session IDs |
| `/session new` (or `/new`) | Start a fresh conversation session |
| `/session list` | List saved sessions in the current project |
| `/session info [<id>]` | Identity, status, routing, last execution, decisions and transfer origin of a session |
| `/session resume <id>` | Resume a compatible saved session (`Tab` completes saved IDs) |
| `/session transfer <provider> [account]` | Continue the current session's work on another provider or account (context package; native sessions never move) |
| `/session rename <title>` · `/session note <text>` | Title the current session or record a decision on it |
| `/model` / `/model <name>` | Show or override model for the current session (`/model default` resets) |
| `/model auto\|manual\|list` | Automatic per-task model selection, manual selection, or the models the CLIs report |
| `/models [refresh\|capabilities\|<model>]` | Models with capability states, a fresh discovery, or one model's details |
| `/effort [auto\|low\|medium\|high\|xhigh\|max]` | Show or set thinking effort (unsupported levels are lowered, never sent) |
| `/routing [manual\|auto\|model-auto\|effort-auto]` | Routing mode for this interactive session |
| `/computer [on\|off]` | Let Claude Code use your Chrome (Claude in Chrome) for the next tasks |
| `/mode [manual\|auto\|read-only\|bypass\|ultra]` | Show or set the permission mode of the next tasks |
| `!command` | Run a shell command in the project and show its output |
| Shift+Tab | Switch the permission mode of the next tasks: manual → auto → read-only (plus bypass / ultra once chosen with `/mode`) |
| `/account [list\|use <id>\|status [<id>]\|default <id>]` | Show or switch accounts for new conversations |
| `/accounts` | Registered accounts and the Antigravity native-profile panel |
| `/quota` / `/usage` | Plan quota as reported by the native CLIs (`/quota refresh`) |
| `/stats` / `/stats cache` | Display usage analytics or Cache Intelligence breakdown |
| `/doctor` | Run environment, provider CLI, and configuration diagnostics |
| `/config` | Display effective merged configuration |
| `/history` / `/history clear` | Show prompt history count or clear history |
| `/update` | Check if a newer ROrchestrator release is available |
| `/clear` | Clear the terminal screen |
| `/exit` / `/quit` | Exit ROrchestrator |

---

## Installation

### Prerequisites

- **Git** (your workspace should be a Git repository).
- **At least one official provider CLI installed and signed in:**
  - **Claude Code** (`claude`) — [code.claude.com/docs](https://code.claude.com/docs)
  - **Google Antigravity CLI** (`agy`) — [antigravity.google/docs](https://antigravity.google/docs)
- **Supported platforms**: Windows (`amd64`, `arm64`), Linux (`amd64`, `arm64`), macOS (`amd64`, `arm64`).
- **Go 1.22+** (only required when building from source).

Both official installers download prebuilt archives from [GitHub Releases](https://github.com/RidTheWann/ROrchestrator/releases), verify **`SHA256SUMS`** before extraction, install both **`RO`** and **`rorch`** into a user-level directory (no Administrator/`sudo` required), and keep any existing working binaries untouched if verification fails.

### Windows (PowerShell)

```powershell
irm https://raw.githubusercontent.com/RidTheWann/ROrchestrator/main/install.ps1 | iex
```

- Installs `RO.exe` and `rorch.exe` to `%LOCALAPPDATA%\Programs\ROrchestrator\bin`.
- Adds that directory to your **user** `PATH` (without duplicates or machine-wide changes).
- Open a new PowerShell or Windows Terminal window if `RO` is not immediately recognized.

Custom flags when invoking [install.ps1](install.ps1) directly:
```powershell
.\install.ps1 -Version v0.7.0
.\install.ps1 -InstallDir "$env:LOCALAPPDATA\Programs\ROrchestrator\bin" -NoPathModify
```

### Linux & macOS (Shell)

```sh
curl -fsSL https://raw.githubusercontent.com/RidTheWann/ROrchestrator/main/install.sh | sh
```

- Installs `RO` and `rorch` to `$HOME/.local/bin` (`0755`).
- On case-sensitive filesystems (Linux, case-sensitive APFS), the primary command is uppercase **`RO`**.
- Pin a version or custom directory via environment variables:
  ```sh
  RORCH_VERSION=v0.7.0 RORCH_INSTALL_DIR="$HOME/.local/bin" \
    curl -fsSL https://raw.githubusercontent.com/RidTheWann/ROrchestrator/main/install.sh | sh
  ```
- If `$HOME/.local/bin` is not in your `PATH`, add it to your shell profile:
  ```sh
  # bash (~/.bashrc) or zsh (~/.zshrc)
  export PATH="$HOME/.local/bin:$PATH"

  # fish
  fish_add_path "$HOME/.local/bin"
  ```

### Build from Source

```sh
git clone https://github.com/RidTheWann/ROrchestrator.git
cd ROrchestrator
make build                    # builds ./RO and ./rorch
```

Or via `go install`:
```sh
go install github.com/RidTheWann/ROrchestrator/cmd/RO@latest
go install github.com/RidTheWann/ROrchestrator/cmd/rorch@latest
```

### Shell Autocompletion

Enable `Tab` completion for both `RO` and `rorch` in your shell:

```sh
# Bash (~/.bashrc)
eval "$(RO completion bash)"

# Zsh (~/.zshrc)
eval "$(RO completion zsh)"

# Fish
RO completion fish > ~/.config/fish/completions/RO.fish

# PowerShell ($PROFILE)
RO completion powershell | Out-String | Invoke-Expression
```

### Updating & Uninstalling

- **Built-in self-update**:
  ```sh
  RO update --check            # check latest release without modifying binaries
  RO update                    # download, verify SHA-256, and atomically update RO & rorch
  ```
  You can also re-run `install.ps1` (Windows) or `install.sh` (Linux/macOS).
- **Uninstall**:
  - Windows: `Remove-Item -Recurse -Force "$env:LOCALAPPDATA\Programs\ROrchestrator"`
  - Linux / macOS: `rm -f "$HOME/.local/bin/RO" "$HOME/.local/bin/rorch"`
  - Optional data cleanup: remove `~/.config/rorchestrator`, `~/.local/state/rorchestrator`, and `.rorch/` inside projects.

> [!NOTE]
> **Native binaries first (no Node.js required).** ROrchestrator distributes static Go binaries via checksum-verified native installers and `RO update`. Node.js is not a runtime dependency.

---

## Authentication Setup

ROrchestrator relies **100% on each native CLI's own authentication session**. It never reads, copies, intercepts, or stores credentials.

| Provider | Sign in (you run this once) | Status check used by `RO` / `rorch` |
|---|---|---|
| **Claude Code** | `claude` (follow the login flow) | `claude auth status --json` (reads only `loggedIn`, `authMethod`, `apiProvider`, `configDirectory`, `loginExpiresAt`) |
| **Antigravity** | `agy login` | `agy login --status` (exit code only) |

```sh
RO auth status      # exit 0 if at least one enabled provider is signed in; exit 3 otherwise
RO providers        # detected CLI versions and capabilities (read from --help)
```

### Accounts (v0.8)

| | Claude Code | Antigravity |
|---|---|---|
| Multiple accounts | Yes: one private `CLAUDE_CONFIG_DIR` profile per account | No: single native account (profile `default`) |
| Sign-in | `RO accounts login <id>` runs Claude Code's own login in that profile | You run `agy login` yourself |
| Switching | Per new conversation (`--account`, `/account use`) | Not supported |

```sh
RO accounts add claude claude-max-1 --plan Max
RO --account claude-max-1 "refactor the auth module"
RO accounts status
RO quota
```

Conversations always continue on the account that started them, and
ROrchestrator never rotates accounts to get around usage or rate limits. No
token, password or keyring entry is read or stored. Details:
[docs/accounts.md](docs/accounts.md).

---

## CLI Reference

Every subcommand works identically under both **`RO`** and legacy **`rorch`**. Global flags (`--json`, `--no-color`, `-q`/`--quiet`) work before or after subcommands (e.g. `RO doctor --json`, `RO -V`). Other global flags: `-C/--project DIR`, `-v/--verbose`, `-V/--version`.

### Core Execution & Review

```sh
RO                                                   # launch interactive mode
RO "Fix the authentication bug"                      # one-shot natural-language task
RO "Explain the retry logic" --dry-run --show-prompt # inspect routing, context, and prompt only

RO init                                              # initialize .rorch/ config and project index
RO doctor --json                                     # check git, providers, auth, and checks
RO review                                            # read-only review of uncommitted changes
RO review --mode cross-agent                         # reviewed by the other provider
RO review --base main src/auth                       # diff against main scoped to a path
RO update --check                                    # check for newer releases
RO completion zsh                                    # generate shell completion script
RO --version                                         # show version info (alias: -V)

# Legacy `rorch` scripting interface remains 100% compatible
rorch run "Add pagination to /users"
rorch run --agent antigravity "Refactor config loader"
rorch run --permission read-only "Where is retry logic defined?"
rorch run --isolate "Rewrite cache layer"            # isolated git worktree & branch
rorch run --continue "Add edge-case tests"           # resume latest compatible session
```

### Accounts, Quota & Models

```sh
RO accounts [list|add|login|status|use|default|enable|disable|remove|doctor]
RO quota [--all] [--provider claude|antigravity] [--refresh|--cached] [--json]
RO models [--provider ID] [--refresh|--cached] [--capabilities] [--details MODEL] [--json]
RO providers --adapters                # registered adapters and their optional interfaces
RO run --model ID --effort high --routing auto "..."
RO stats --accounts | --account ID | --provider P | --quota
```

Full reference: [docs/commands.md](docs/commands.md).

### Cache Intelligence & Analytics

```sh
RO stats                             # runs, invocations, provider-reported tokens/cost
RO stats --savings --since 7d        # reported usage, local measurements, and estimates (separate)
RO stats --cache                     # local cache vs. provider-reported cache intelligence
RO stats --cache --json              # machine-readable cache intelligence report

RO cache stats                       # local cache hits, misses, storage size, operation latencies
RO cache inspect                     # metadata-only entry listing (no payloads/secrets)
RO cache prune                       # remove expired, corrupt, or LRU-evicted entries
RO cache clear --yes                 # clear local cache (preserves index.json unless --include-index)
```

### Context, Sessions, Memory & Config

```sh
RO context inspect                                   # index stats, languages, frameworks, project map
RO context explain "Fix the login redirect"          # show selected files and ranking reasons

RO sessions list [--all]                             # list saved sessions (archived with --all)
RO sessions show <id>                                # inspect session details
RO sessions resume <id> "Now update the docs"        # resume a specific session
RO sessions rename|note|archive|export|delete ...    # manage a session (delete needs --yes)
RO sessions transfer <id> --to antigravity "..."     # continue the work on another provider

RO memory add --decision "Use table-driven tests for Go"
RO memory list

RO config show                                       # effective merged TOML configuration
RO config set context.budget_tokens 16000            # update user config
RO config set --project quality.run_lint false       # update project config
RO config trust                                      # trust restricted keys in .rorch/config.toml
```

### Run Options

| Flag | Meaning |
|---|---|
| `--agent claude\|antigravity` | Pin a specific provider instead of automatic routing |
| `--account ID` | Run with a registered account (its provider is used) |
| `--model ID`, `--effort LEVEL`, `--routing MODE` | Override the model, the thinking effort (`low`…`max`) or the model routing mode |
| `--mode auto\|claude\|antigravity\|manual\|cross-review` | Routing mode for this run (`cross-agent` alias supported) |
| `--permission read-only\|manual\|auto\|bypass\|ultra` | Override the permission mode (`edit` = `manual`, `full` = `bypass`; `bypass` and `ultra` always require confirmation or `--yes`) |
| `--dry-run`, `--show-prompt` | Inspect routing, context selection, and assembled prompt without calling a provider |
| `--no-verify`, `--no-review` | Skip automated verification or cross-agent review |
| `--continue`, `--session <id>`, `--new-session` | Control native session reuse |
| `--isolate` | Execute in a fresh git worktree & branch (requires clean working tree) |
| `--yes` | Confirm elevated permissions or destructive cache clears non-interactively |

### Exit Codes

| Code | Meaning |
|---:|---|
| `0` | Success |
| `1` | General error |
| `2` | Invalid CLI usage |
| `3` | Provider unavailable, not installed, or not signed in |
| `4` | Verification failed after allowed fix attempts |
| `5` | Provider execution failed (error result, overloaded, crashed) |
| `6` | Confirmation required (e.g. `--permission full` or `cache clear` without `--yes`) |
| `130` | Interrupted (`SIGINT`/`SIGTERM`) |

> [!NOTE]
> **`SUCCESS`** means your project's checks ran and passed. When there is nothing to check (no tests or linters for the changed files, a linter that is not installed, or `--no-verify`), the task simply ends as **`DONE`** with a one-line note saying why it was not checked, and exits `0`. It is never reported as `SUCCESS`, and `--json` keeps the status `"unverified"` for scripts.

---

## Architecture

ROrchestrator compiles to minimal static Go binaries (`RO` and `rorch`) using only the Go standard library plus `BurntSushi/toml`, `golang.org/x/term`, and `golang.org/x/sys`.

```mermaid
flowchart LR
    User["RO / rorch CLI"] --> REPL["Interactive REPL / One-Shot Dispatch"]
    REPL --> Index["Incremental Index & Local Cache (.rorch/cache)"]
    Index --> Router["Task Classifier & Smart Router"]
    Router --> Context["Ranked Retrieval & Stable-Prefix ContextPack"]
    Context --> Provider["Native CLI Adapter (claude / agy)"]
    Provider --> Verify["Targeted Verification & Filtered Fix Loop"]
    Verify --> Review["Optional Cross-Agent Read-Only Review"]
    Review --> Metrics["Honest Metrics & Session Store"]
```

<details>
<summary><strong>Package layout</strong> (click to expand)</summary>

```text
cmd/RO                    primary interactive & one-shot entry point (`RO`)
cmd/rorch                 legacy command-oriented entry point (`rorch`)
internal/cli              subcommands, flags, exit codes, JSON output
internal/repl             interactive terminal UI, cross-platform editor, slash commands, session continuity
internal/ui               TTY-aware output (honours NO_COLOR and TERM=dumb)
internal/orchestrator     run pipeline, verification/fix loop, cross-agent review
internal/router           task classification and provider routing
internal/provider         provider abstraction, adapter registry & lifecycle, capability caching, stream parsing
  ├─ builtin              the one place that registers the compiled-in adapters
  ├─ claude               Claude Code CLI adapter (stream-json, --resume, permission modes)
  ├─ antigravity          Antigravity CLI adapter (stream-json, --conversation, --mode)
  └─ providertest         fake `claude` / `agy` executables for zero-quota tests
internal/index            incremental project index, symbols, project map, racy-mtime guard
internal/cache            local content-addressed artifact cache (SHA-256 keys, LRU, corruption recovery)
internal/retrieval        ranked, budgeted context selection with verified local caching
internal/contextpack      stable-prefix prompt assembly, deduplication, compression
internal/outfilter        build/test output filtering with deterministic caching
internal/quality          verification command detection and execution
internal/session          versioned session records, locking, recovery, ownership, context transfer briefs
internal/modelcap         model capability registry: tri-state capabilities, discovery cache, observations
internal/modelroute       model and thinking-effort router (reads modelcap; never chooses providers)
internal/modelview        shared rendering of `RO models` and `/models`
internal/memory           project decisions and notes
internal/metrics          3-category analytics (provider-reported, locally measured, estimated)
internal/security         secret exclusion/redaction, prompt-injection fencing, command policy
internal/config           layered TOML configuration, validation, hash-bound project trust
internal/gitx             git snapshots, diffs, and isolated worktrees
internal/workspace        git-free project copies, content snapshots and unified diffs (Arena copy isolation)
internal/procexec         no-shell argv execution, timeouts, process-group kill, bounded output
internal/fsutil, store, tokens, version
```

</details>

---

## Token Optimization & Cache Intelligence

ROrchestrator reduces unnecessary model consumption **without hiding failures or adding hidden LLM calls**. Every provider call appears in the run report and `RO stats`.

| Technique | How it works |
|---|---|
| **Local Artifact Cache** | Content-addressed SHA-256 cache under `.rorch/cache/` reuses deterministic file analysis, project maps, verified retrieval results, and filtered terminal output—with atomic writes, LRU eviction, TTL expiration, and corruption recovery. Entries are rebuildable, so they are written atomically without an `fsync` each (v1.0); a full scan for expired entries runs at most once a day, and when a write puts the cache over `max_entries` or `max_size_mb`, least-recently-used entries are evicted down to 90% of the limit. |
| **Incremental Indexing** | Unchanged files are skipped using size, mtime, inode/ctime, and a racy-mtime window guard so same-size/same-timestamp edits cannot serve stale data. Changed files are read and analyzed in parallel (up to 8 workers), with results merged in a fixed order so the index is identical to a sequential build. |
| **Smart Retrieval** | Combines BM25, symbol/path matches, explicit mentions, import graph, and sibling tests within a complexity-scaled token budget. |
| **Stable Prompt Prefix** | Places deterministic orchestration rules, conventions, and constraints first (no timestamps or random IDs), followed by dynamic task requirements, fenced retrieved context, and verification instructions. |
| **Session & In-Prompt Dedup** | Avoids re-sending unchanged project maps and previously sent chunks on resumed native sessions; strips license headers and excess whitespace. |
| **Filtered Verification Feedback** | Sends concise error/failure excerpts back to the agent during fix loops while keeping full logs locally. |

### Local Cache vs. Provider Prompt Cache

ROrchestrator keeps **two completely separate cache systems** distinct at every layer:

1. **ROrchestrator-Managed Local Cache (`.rorch/cache/`)** — caches deterministic local computations only. AI responses and side-effectful commands are never cached; secrets are excluded; corrupt or stale entries are rejected automatically.
2. **Provider-Managed Prompt Caching (`claude` / `agy`)** — controlled entirely by each provider's native CLI and backend. ROrchestrator improves prefix stability and preserves compatible sessions/model affinity, **but never claims guaranteed provider cache hits** and never accesses private provider cache internals.

### Three-Category Usage Reporting

`RO stats --savings` and `RO stats --cache` never mix billing numbers with local heuristics:

- **Provider-reported (measured)**: Exact tokens (`input`, `output`, `cache_read`, `cache_write`, `thinking`) and cost reported by each CLI's JSON stream. Unexposed metrics explicitly display **`NOT REPORTED`** (e.g. Antigravity cache writes).
- **Locally measured (non-billing)**: Local cache hits/misses, bytes reused/recomputed, storage size, sessions reused, and chunks deduplicated. Local bytes reused are never converted into provider token claims.
- **Local estimates**: Heuristic prompt sizes and estimated token reductions from local deduplication, compression, and output filtering.

---

## Configuration

Configuration merges in three layers (unknown keys are rejected and values are validated):

1. Built-in defaults
2. User config: `~/.config/rorchestrator/config.toml` (honors `XDG_CONFIG_HOME` and `RORCH_CONFIG_DIR`)
3. Project config: `.rorch/config.toml`

> [!TIP]
> **Hash-bound project trust.** Until you explicitly run `RO config trust`, a repository's `.rorch/config.toml` may only set an allowlist of non-security keys: `general.default_provider`, `general.routing_mode`, `general.auto_failover`, `general.log_level`, `general.color`, `[context]`, `[optimization]`, `[cache]`, `repl.max_history`, `repl.show_chat_header`, `repl.show_status_bar`, `session.auto_reuse`, `session.reuse_window`, `session.max_sessions`, `session.transfer_budget_tokens`, `session.interrupted_after`, `execution.timeout`, `execution.review_timeout`, `execution.kill_grace`, `[arena]`, `review.reviewer`, `quality.max_fix_attempts`, `[analytics]`, `[router]`, and `providers.*.{enabled,model,model_discovery,quota_aware_routing}`. Every other key (permissions, `[computer]`, `[quality]` switches and commands, `execution.isolation`, `review.cross_review`, `[storage]`, `[security]`, `providers.*.path`, `providers.*.extra_args`, and any key added in the future) is ignored with a warning, however its name is capitalized. `RO config set --project` only re-trusts the file when it created it or it was already trusted. Any later edit revokes trust automatically.

New in v0.9.5: `[arena]` (`isolation`, `copy_max_mb`) and `[session] retention_days / transfer_budget_tokens / interrupted_after`. New in v0.9: `[router.provider_selection]` (strategy, priority, per-task preferences, capability requirements, and local history settings). New in v0.8: `[accounts]` (user config only, never from a project), `[router]` and `[repl] show_chat_header / show_status_bar`. Existing v0.8 and v0.7 configurations load unchanged without migration. See [docs/router.md](docs/router.md) and [docs/accounts.md](docs/accounts.md).

### Permission Policies

| Mode (policy) | Claude Code | Antigravity |
|---|---|---|
| `read-only` | `--permission-mode dontAsk` (or `plan` on older CLIs); read/search tools only | `--mode plan` |
| `manual` (`edit`, *default*) | `--permission-mode acceptEdits` + disallowed destructive tools; other tools only when pre-approved | `--mode accept-edits` |
| `auto` | `--permission-mode auto`: Claude Code's classifier approves safe actions and blocks risky ones (`acceptEdits` on versions without it) + disallowed destructive tools | `--mode auto` |
| `bypass` (`full`) | `--permission-mode bypassPermissions`; `claude_disallowed_tools` still apply *(requires confirmation or `--yes`)* | `--dangerously-skip-permissions` *(requires confirmation or `--yes`)* |
| `ultra` | `--permission-mode bypassPermissions` with **no** disallowed tools: `rm -rf`, `sudo`, `git push`, `curl`, ... are allowed *(requires confirmation or `--yes`)* | `--dangerously-skip-permissions` *(requires confirmation or `--yes`)* |

For agy, `bypass` and `ultra` are the same: `--dangerously-skip-permissions` is the CLI form of Antigravity's **Turbo** preset (every command runs without asking; only your own agy deny rules apply). agy's `auto` mode needs its terminal sandbox and a personal account (on Windows: agy 1.4.4+ and Windows 11 24H2 with the August 2026 update); where that is missing, agy warns and runs in its `default` mode, which denies commands in a headless run. To allow specific commands in any mode, add rules under `permissions.allow` in `~/.gemini/antigravity-cli/settings.json`, for example `"command(git)"`; on Windows a rule must match the whole command line, so use a regex such as `"command(regex:Get-ChildItem( .*)?)"`. Deny rules always win.

In interactive mode, `/mode bypass` or `/mode ultra` is the confirmation; Shift+Tab then cycles through it too. Questions and reviews always run read-only, whatever the mode. Use `bypass` and `ultra` only in a project you can restore (git, `/undo`, `/checkpoint`).

<details>
<summary><strong>Full default configuration (TOML)</strong> — click to expand</summary>

```toml
[general]
routing_mode = "auto"            # auto | claude | antigravity | manual | cross-review
default_provider = "auto"        # auto | claude | antigravity
auto_failover = true             # auto-switch to backup provider on rate-limit/unavailability

[router]
mode = "auto"                    # model/effort routing: manual | auto | model-auto | effort-auto
collaboration = "auto"           # off | auto (complex/high-risk changes: plan → implement → review → fix) | always

[router.provider_selection]
strategy = "intelligent"         # intelligent | priority | default
priority = ["claude", "antigravity"]
balance = true                   # spread work: questions/docs/tests → antigravity, complex/security → claude
# require_capabilities = []      # optional: resume, effort, model_selection, ...
# [router.provider_selection.task_preferences]
# question = "antigravity"
# architecture = "claude"
# complex = "claude"
# security = "claude"

[router.provider_selection.history]
enabled = true                   # strictly local (.rorch/metrics.jsonl & outcomes.jsonl)
min_observations = 5             # minimum runs before local history influences ranking
window = "720h"                  # 30 days

[context]
budget_tokens = 12000            # upper bound for retrieved context (scaled by task complexity)
max_files = 12
full_file_max_tokens = 2500      # larger files are sent as excerpts
exclude = []                     # extra glob patterns never indexed
include_project_map = true
include_memory = true

[optimization]
smart_retrieval = true
deduplication = true
compression = true
session_dedup = true
output_filtering = true
context_cache = true

[cache]                          # local content-addressed cache (.rorch/cache/)
enabled = true
max_size_mb = 256                # LRU eviction threshold in MiB
max_entries = 10000
ttl = "168h"                     # 7-day entry expiration

[repl]                           # interactive mode (`RO`)
persist_history = false          # true: persist non-secret history in user state dir (0600)
max_history = 500

[session]
auto_reuse = false               # true: auto-reuse a compatible recent session in one-shot runs
reuse_window = "2h"
max_sessions = 200
retention_days = 0               # delete sessions idle this many days (0 = keep; archived are kept)
transfer_budget_tokens = 1200    # session context package budget for transfers
interrupted_after = "0s"         # 0 = execution.timeout + 5m (executions on other machines)

[execution]
timeout = "30m"
review_timeout = "10m"
isolation = "none"               # none | worktree

[arena]                          # Dual-Agent Arena (RO compete, /compete)
isolation = "auto"               # auto (worktree in a git repo with a commit, else a copy) | worktree | copy
copy_max_mb = 2048               # size limit per sandbox copy in copy mode

[permissions]
policy = "edit"                  # read-only | edit (manual) | auto | full (bypass) | ultra
claude_disallowed_tools = [
  "Bash(rm -rf:*)", "Bash(sudo:*)", "Bash(git push:*)",
  "Bash(git reset --hard:*)", "Bash(curl:*)", "Bash(wget:*)"
]
# claude_allowed_tools = ["Bash(go test:*)", "mcp__blender"]  # restricted key in project config; mcp__<server> allows an MCP server's tools
allow_personal_tools = true      # pre-approve your own MCP servers, enabled plugins' servers and skills for Claude Code (restricted)

[computer]
browser = false                  # Claude in Chrome for Claude Code runs (/computer on, RO run --browser); restricted

[review]
cross_review = "auto"            # auto (high-risk tasks) | always | off
reviewer = "auto"                # auto | claude | antigravity

[quality]
enabled = true
run_build = true
run_tests = true
run_lint = true
max_fix_attempts = 2
command_timeout = "10m"
# [quality.commands]             # argv arrays only, never shell strings
# test = [["go", "test", "./..."]]

[analytics]
enabled = true                   # local metrics only (.rorch/metrics.jsonl & outcomes.jsonl)

[storage]
retention_days = 30
keep_full_logs = true

[security]
allow_shell_commands = false
detect_injection = true

[providers.claude]
enabled = true
path = ""                        # default: `claude` on PATH
model = ""                       # default: CLI default
quota_aware_routing = true

[providers.antigravity]
enabled = true
path = ""                        # default: `agy` on PATH
model = ""
model_discovery = true
quota_aware_routing = true
```

</details>

---

## Security & Privacy

- **Zero credential access & zero telemetry**: No API keys, OAuth tokens, or private CLI credential stores are ever inspected, copied, or transmitted.
- **Secret exclusion & redaction**: `.env*` (except `.example`/`.sample`/`.template`), private keys/certs, `id_rsa*`, `.npmrc`, `.netrc`, `.ssh`, `.aws`, and Terraform state/vars are never indexed or sent. Inline secrets (API keys, tokens, JWTs, auth headers, private key blocks) are redacted from prompts, cache entries, and logs.
- **Prompt-injection defense**: Repository content is fenced inside `<untrusted-data>` blocks with a random per-prompt nonce, and common injection phrases are flagged.
- **No shell execution & safe verification**: All subprocesses execute via explicit `argv` arrays with timeouts and process-group termination; background processes a check leaves behind are stopped when it exits. Destructive or remote-mutating commands (`rm`, `sudo`, `curl`, `wget`, `git push`, `git reset`, `npm publish`) are blocked by policy, including when hidden behind wrappers such as `env`, `xargs`, `nohup` or `timeout`, `find -exec`, or `git -c`.
- **Git runs without repository-configured programs**: ROrchestrator's own git calls disable `core.fsmonitor`, hooks, and diff `textconv` drivers, so a repository's config cannot make them execute commands.
- **Verification runs project code**: Auto-detected checks run your project's own build, lint, and test tooling, which the agent may just have edited (a test, a `package.json` script, a Gradle build file). Edits to sensitive paths are flagged, but for untrusted tasks prefer `--isolate` and review the changes before running them elsewhere.
- **No destructive git operations**: ROrchestrator never commits, pushes, resets, or deletes branches. Sensitive file edits (`.github/workflows`, `.git/`, `.claude/`, `.gemini/`, `.rorch/config.toml`) are flagged in every run report.

See [SECURITY.md](SECURITY.md) for vulnerability reporting.

<details>
<summary><strong>Local storage & retention paths</strong> — click to expand</summary>

All data stays local with `0600` file permissions. `RO init` creates `.rorch/.gitignore` ignoring everything except `config.toml`.

| Path | Contents | Retention |
|---|---|---|
| `~/.config/rorchestrator/config.toml` | User configuration | Until deleted |
| `~/.local/state/rorchestrator/trust.json` | Trusted project config hashes | Until deleted |
| `~/.local/state/rorchestrator/cache/` | Provider CLI capability cache | Rebuilt when binary changes |
| `~/.local/state/rorchestrator/history` | Optional persisted prompt history *(opt-in)* | Cleared via `/history clear` |
| `.rorch/config.toml` | Project config *(safe to commit)* | Managed by project |
| `.rorch/index.json` | File metadata, symbols, term stats *(no file bodies)* | Incremental; kept by `cache clear` unless `--include-index` |
| `.rorch/cache/` | Content-addressed local artifact cache & stats | Bounded by `[cache]` limits |
| `.rorch/sessions/` | Session IDs, model affinity, chunk dedup hashes | Pruned past `session.max_sessions` |
| `.rorch/runs/<id>/` | Redacted prompts, results, and verification logs | Pruned after `storage.retention_days` (default 30) |
| `.rorch/metrics.jsonl` | Per-invocation usage analytics | Until deleted (`analytics.enabled = false` disables) |
| `.rorch/outcomes.jsonl` | Local verification pass/fail outcomes for historical reliability | Until deleted (`analytics.enabled = false` disables) |
| `.rorch/memory.json` | Redacted project decisions and notes | Until removed |

</details>

---

## Troubleshooting

| Symptom | Fix |
|---|---|
| `RO: command not found` | **Windows**: open a new PowerShell / Windows Terminal window so `%LOCALAPPDATA%\Programs\ROrchestrator\bin` loads in `PATH`. **Linux/macOS**: ensure `$HOME/.local/bin` is in `PATH` and note uppercase `RO` on case-sensitive filesystems. |
| Provider shows `Not installed` or `Not signed in` | Install and sign in with the native CLI (`claude` or `agy login`), then verify with `RO doctor` (or `/doctor` inside `RO`). |
| `provider denied an action that needed approval` (for example agy: `a tool required the "command" permission that headless mode cannot prompt for`) | A headless run cannot ask you for approval, and the default `manual` mode lets the agent edit files but not run commands. Switch with `/mode auto` (Shift+Tab) or `--permission auto` so the CLI approves safe actions itself (for agy only where its terminal sandbox is available), use `/mode bypass` (for agy: the Turbo preset), or allow the command for good: agy reads `permissions.allow` in `~/.gemini/antigravity-cli/settings.json`, Claude Code `[permissions] claude_allowed_tools`. A run that produced nothing because of a denial is reported as failed. |
| Terminal styling looks off on an older terminal | Set `NO_COLOR=1` to disable ANSI colors, or `TERM=dumb` to use plain-text mode. |
| Want to verify what will be sent before spending tokens | Run `RO "<task>" --dry-run --show-prompt` or `RO context explain "<task>"`. |
| `provider CLI crashed` / `the Bun runtime inside the CLI crashed` | The provider's own program crashed (not ROrchestrator). Run it directly (`claude --version`, then `claude -p "hi"`) to reproduce, and update or reinstall it. In `auto` mode the task fails over to the other provider when the workspace is unchanged. Under `proot` on Android (Termux), prefer running the CLI natively in Termux. |
| A task feels slow | Read the `Time:` line after the task: `agent` is the provider CLI working on the task; `index` and `prepare` are ROrchestrator; `providers` is the wait for the provider CLIs' version, help and sign-in checks. `time RO run --dry-run "<task>"` measures everything except the task itself (it still runs those checks, but sends no prompt). |

---

## Verification Auto-Detection

ROrchestrator verifies edits with your project's own tooling. With no `[quality.commands]` override, it detects checks from files at the repository root, and (for Go, Java/Kotlin, .NET, Ruby, and Lua/Luau) only runs them when the change set can affect that ecosystem, so a docs-only edit never triggers a Gradle build.

| Ecosystem | Detected by | Build | Lint | Test |
|---|---|---|---|---|
| Go | `go.mod` | `go build` | `go vet`, `gofmt -l` | `go test` (affected packages) |
| Node | `package.json` | `build` script | `typecheck`, `lint` scripts | `test` script |
| Rust | `Cargo.toml` | `cargo build` | — | `cargo test` |
| Python | `pyproject.toml`, `pytest.ini`, `tests/` | — | — | `pytest` (changed test files) |
| **Java / Kotlin (Gradle)** | `build.gradle[.kts]`, `settings.gradle[.kts]` | `gradle assemble` | — | `gradle test` |
| **Java (Maven)** | `pom.xml` | `mvn test-compile` | — | `mvn test` |
| **.NET** | `*.sln`, `*.slnx`, `*.csproj`, `*.fsproj`, `*.vbproj` | `dotnet build` | `dotnet format --verify-no-changes` | `dotnet test` |
| **Ruby** | `Gemfile` | — | `bundle exec rubocop` (when configured; changed files only) | `bundle exec rspec` (changed specs) or `bundle exec rake test` |
| **Lua / Luau (Roblox)** | `selene.toml`, `stylua.toml` / `.stylua.toml` | — | `selene`, `stylua --check` (changed files only) | — |

Notes:

- **Wrappers first.** `./gradlew` / `./mvnw` (`gradlew.bat` / `mvnw.cmd` on Windows) are preferred over a global `gradle` / `mvn`. A wrapper that is not executable (`chmod +x gradlew`) falls back to the global tool, or is reported as **skipped** with the reason.
- **Gradle wins over Maven** when both are present, so the build is not run twice.
- **.NET** passes the solution (preferred) or project explicitly, choosing alphabetically if there are several at the root, because `dotnet build` rejects an ambiguous directory. Solutions in subdirectories are not discovered; set `[quality.commands]` for those layouts.
- **Ruby** assumes dependencies are installed (`bundle install`); a missing tool is reported as skipped and never as passed.
- **Lua / Luau** runs each tool only when the project configures it (selene needs a standard library such as `std = "roblox"`). With `std = "roblox"`, selene downloads the Roblox API dump on first use and needs network access until it is cached. No build or test check is inferred, because Roblox tests need the engine runtime: add a runner (for example a Lune-based test script) under `[quality.commands]` if you have one. `.luau` and `.lua` files are indexed with symbol extraction for functions, `Module:Method`, `export type`, and `require(...)` dependencies.
- Anything not covered here, or any non-standard layout, can be set explicitly with `[quality.commands]` (argv arrays, never shell strings).

---

## Testing Status & Known Limitations

- **Automated tests**: `go test ./...` and `go test -race ./...` exercise real Git repos, real Go toolchains, and deterministic fake `claude` / `agy` executables with zero network calls and zero provider quota.
- **Claude Code**: Verified against real Claude Code CLI (`v2.1.x`) for editing, verification, and read-only review.
- **Antigravity**: Currently validated against a mock executable based on Antigravity's public CLI documentation; end-to-end validation reports from real `agy` users are welcome.
- **Default `edit` policy**: Claude Code's headless edit mode disallows Bash by default; ROrchestrator runs verification itself and feeds failures back to the agent (or allow specific commands via `permissions.claude_allowed_tools`).
- **Heuristic estimates**: Local token counters are heuristic approximations, not provider tokenizers; only provider-reported values represent measured CLI output.
- **Symbol extraction**: Exact AST parsing for Go; regex-based for other languages.
- **Antigravity quota and model list**: the `agy usage --json` and `agy models` output formats could not be verified against a live CLI for v0.8. The parsers accept only recognized fields, and anything they cannot read is reported as unknown (never guessed). Real output samples are welcome.
- **Antigravity accounts**: single native account by design; no multi-account, switching or keyring handling.
- **Model capabilities**: only what the CLIs report. Claude Code has no model list command, so its models are shown only as documented examples (unverified) or as observed in local runs, and most capabilities of most models are `unknown`. `coding` is not reported by any supported CLI.
- **Adapters**: new adapters are compiled in; account, quota and some interactive shortcuts still name the two built-in providers (see [docs/adapters.md](docs/adapters.md)).
- **Arena copy isolation** (no git): dependency and cache folders (`node_modules`, `.venv`, ...) and secret files such as `.env` are not copied into the sandboxes, so checks that need them can fail in the arena. Symbolic links that point outside the project are not copied.
- **Session recovery on Windows**: crashed-process detection uses `OpenProcess`/`GetExitCodeProcess`; it is cross-compiled and vetted but not covered by the automated tests, which run on Linux.
- **Claude quota**: only rate-limit events Claude Code emits during runs; otherwise `N/A` with a link to https://claude.ai/settings/usage.
- **Status line**: shown under the input box with the permission mode and the token-savings bar (`[repl] show_status_bar`). While a task runs, the activity line, the input box and a hint stay docked at the bottom of the terminal and output scrolls above them; there is no full-screen view, so PgUp/PgDn use the terminal's own scrollback.

---

## Roadmap

- End-to-end validation and recorded stream fixtures from real `agy` installations
- Parallel sub-task execution in isolated worktrees with structured merge assistance
- Tree-sitter-based symbol extraction across additional languages
- Verification auto-detection for nested solutions/multi-module layouts (.NET subdirectories, Gradle/Maven sub-projects) and Ruby/.NET targeted test selection
- Signed release artifacts and package-manager distribution (`winget`, Homebrew, Scoop)
- Additional native provider adapters behind the same `provider.Provider` interface

---

## Contributing & License

Contributions, bug reports, and provider compatibility feedback are welcome—see [CONTRIBUTING.md](CONTRIBUTING.md). Release notes are in [CHANGELOG.md](CHANGELOG.md).

Copyright 2026 the ROrchestrator authors. Licensed under the [Apache License, Version 2.0](LICENSE) (see [NOTICE](NOTICE) and [THIRD-PARTY-LICENSES.md](THIRD-PARTY-LICENSES.md)).

*"Claude" and "Claude Code" are trademarks of Anthropic, PBC. "Antigravity" and "Google" are trademarks of Google LLC. Their names are used solely to identify the third-party tools ROrchestrator integrates with.*
