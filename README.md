# ROrchestrator

**ROrchestrator** (`RO`, with legacy CLI alias `rorch`) is a local-first
interactive AI coding assistant and terminal orchestrator for two official AI
coding CLIs: **Claude Code** (`claude`) and **Google Antigravity** (`agy`).
Launch `RO` inside any project directory to type natural-language coding tasks
directly in an interactive session—or run one-shot and scripted commands with
`RO "<task>"` or `rorch`. ROrchestrator routes each task to the right agent,
optimizes context and caching locally, verifies changes with your project's own
build/lint/test commands, and reports usage honestly.

> **You bring your own tools and accounts.** ROrchestrator does not provide,
> resell, share or proxy any AI subscription, API key or account. You install
> and sign in to Claude Code and/or Antigravity yourself, using their official
> installers and login flows. ROrchestrator only runs those CLIs as
> subprocesses on your machine, the same way you would run them in a terminal.
> Your use of each CLI remains subject to its provider's terms.

ROrchestrator is an independent open-source project. It is not affiliated with,
endorsed by or sponsored by Anthropic or Google.

---

## Quick start

```sh
# 1. Install (Linux / macOS)
curl -fsSL https://raw.githubusercontent.com/RidTheWann/ROrchestrator/main/install.sh | sh

#    or Windows PowerShell:
#    irm https://raw.githubusercontent.com/RidTheWann/ROrchestrator/main/install.ps1 | iex

# 2. Verify provider CLIs & sign-in
RO doctor

# 3. Launch interactive mode in your repository
cd your-project
RO

# Or run a one-shot natural-language task directly
RO "Fix the failing authentication test"
```

---

## Contents

- [Quick start](#quick-start)
- [Features](#features)
- [How it works](#how-it-works)
- [Architecture](#architecture)
- [Prerequisites](#prerequisites)
- [Installation](#installation)
- [Authentication setup](#authentication-setup)
- [Interactive mode](#interactive-mode)
- [Usage](#usage)
- [Configuration](#configuration)
- [Token optimization](#token-optimization)
- [Security](#security)
- [Local data and retention](#local-data-and-retention)
- [Troubleshooting](#troubleshooting)
- [Exit codes](#exit-codes)
- [Testing status](#testing-status)
- [Known limitations](#known-limitations)
- [Roadmap](#roadmap)
- [Contributing](#contributing)
- [License](#license)

## Features

- **Interactive terminal assistant (`RO`).** Launch `RO` to type
  natural-language coding tasks directly, switch providers or models with slash
  commands, stream responses live, and maintain native provider session
  continuity across turns.
- **One command, two agents.** `RO "task"` or `rorch run "task"` classifies the
  task by type, complexity and risk, then routes it to the best available,
  signed-in provider. You can also force one with `--agent claude|antigravity`.
- **Targeted context, not the whole repo.**
  - A local index stores each file's symbols, imports and term statistics.
  - Ranked retrieval selects only the relevant files, excerpts or references,
    within a token budget.
  - The budget scales with task complexity.
- **Deduplication and session reuse.**
  - Content the agent has already seen in a resumed session is replaced by
    short references.
  - Repeated instructions and an unchanged project map are not re-sent.
- **Verification by ROrchestrator itself.** After an agent edits code, `rorch`
  detects and runs the project's checks, targeted to the changed packages
  where possible:
  - Go: `go build`, `go vet`, `gofmt -l` and `go test`.
  - npm/pnpm/yarn/bun scripts, `cargo`, `pytest` and `make test`.
  - Any commands you configure.

  On failure, it resumes the same agent session and sends only the filtered
  failure output, for a bounded number of fix attempts.
- **Cross-agent review.**
  - `rorch review --mode cross-agent` asks a *different* provider to review
    the current diff, read-only.
  - High-risk runs (for example auth, payments, migrations or security code)
    get an automatic independent review when a second provider is available.
- **Honest usage reporting.** `rorch stats --savings` prints two separate
  sections:
  - **reported** token and cost figures that came from the provider CLIs;
  - clearly labelled **local estimates** of prompt size.
- **Sessions.** Every run is recorded as a session. You can list it, inspect
  it, or resume it with `rorch session resume <id> "<follow-up>"`. Resuming
  uses the provider's native resume (`--resume` / `--conversation`), so earlier
  context is not sent again.
- **Project memory.** Short, explicit decisions and notes
  (`rorch memory add --decision "..."`) are included only when they are
  relevant to a task.
- **Secure by default.**
  - Secret files are never indexed or sent.
  - Secrets in content and logs are redacted.
  - Repository content is fenced as untrusted data, and suspected prompt
    injection is flagged.
  - Dangerous commands are blocked.
  - Unrestricted agent permissions are never enabled without explicit
    confirmation.
- **No telemetry.** Nothing is sent anywhere except what the provider CLIs
  themselves send when they run.

## How it works

```
rorch run "Fix the off-by-one in pagination"
   │
   ├─ Index      incremental scan (git ls-files), symbols, imports, terms
   ├─ Providers  detect `claude` / `agy`: version, capabilities (from --help), native auth status
   ├─ Route      bugfix / medium complexity / low risk → claude, implement, edit permissions
   ├─ Context    BM25 + symbol/path boosts + dependency expansion → budgeted files/excerpts
   ├─ Prompt     task, constraints, project map, fenced untrusted context, verification plan
   ├─ Execute    claude -p --output-format stream-json …   (prompt on stdin, no shell)
   ├─ Verify     go build ./... · go vet ./pkg · gofmt -l · go test ./pkg
   │               └─ on failure: resume the same session with only the filtered failure output
   ├─ Review     (optional) read-only review of the diff by the other provider
   └─ Report     status, changed files, reported usage, local estimates, run logs
```

`rorch run --dry-run --show-prompt "task"` shows the routing decision, the
selected files with the reason for each, and the exact prompt, without
calling any provider.

## Architecture

ROrchestrator ships as static native Go binaries (`RO` and `rorch`) with a
minimal dependency footprint (`BurntSushi/toml` and `golang.org/x/term`).

```
cmd/RO                    primary interactive & one-shot entry point (`RO`)
cmd/rorch                 legacy command-oriented entry point (`rorch`)
internal/cli              commands, flags, exit codes, JSON output
internal/repl             interactive terminal UI, line editor, slash commands, session continuity
internal/ui               TTY-aware output (honours NO_COLOR)
internal/orchestrator     run pipeline, verification/fix loop, review
internal/router           task classification and provider routing
internal/provider         provider interface, detection, capability cache, stream parsing
  ├─ claude               Claude Code adapter (stream-json, --resume, permission modes)
  ├─ antigravity          Antigravity adapter (stream-json, --conversation, --mode)
  └─ providertest         fake `claude`/`agy` executables used by the tests
internal/index            incremental project index, symbols, project map, stale-file protection
internal/cache            local content-addressed artifact cache (SHA-256 keys, LRU, corruption recovery)
internal/retrieval        ranked, budgeted context selection (with verified local caching)
internal/contextpack      stable-prefix prompt assembly, deduplication, compression
internal/outfilter        build/test output filtering (with deterministic output caching)
internal/quality          verification command detection and execution
internal/session          sessions, compatibility checks, model affinity, reuse
internal/memory           project decisions and notes
internal/metrics          usage records (provider-reported, locally measured, estimated) and aggregation
internal/security         secret detection/redaction, injection detection, command policy
internal/config           layered TOML configuration, validation, project trust
internal/gitx             git queries, snapshots, diffs, worktrees
internal/procexec         subprocess execution: timeouts, process-group kill, bounded output
internal/fsutil, store, tokens, version
```

Design principles:

- **Provider adapters** implement a small interface: `Detect`, `AuthStatus`
  and `Execute`, where `Execute` returns a stream of normalized events.
  - Capabilities are read from each CLI's `--help` and are never assumed.
  - Detection results are cached, keyed by the executable's path, size and
    modification time.
- **Subprocesses** run with an argument vector, never through a shell.
  - Each runs in its own process group with a timeout.
  - Cancellation sends SIGTERM and then SIGKILL.
  - Output is bounded.
- **State files** are versioned JSON envelopes written atomically
  (temp file, fsync, rename) with `0600` permissions.

## Prerequisites

- **Git**: the project must be a git repository.
- **At least one provider CLI, installed and signed in by you:**
  - **Claude Code**: see the official docs at <https://code.claude.com/docs>.
    The command is `claude`.
  - **Google Antigravity CLI**: see <https://antigravity.google/docs>.
    The command is `agy`.
- **Go 1.22 or newer**, only if you build from source.
- The toolchains your project's checks need (for example `go`, `npm`, `cargo`
  or `pytest`). Checks whose tool is missing are skipped and reported as
  skipped; they are never reported as passed.

Supported platforms: Windows (`amd64`, `arm64`), Linux (`amd64`, `arm64`), and
macOS (`amd64`, `arm64`).

## Installation

Both installers download official release archives from GitHub Releases, verify
`SHA256SUMS` before extraction, install **both** `RO` and `rorch` into a
user-level directory (no administrator/`sudo` privileges required), and keep
existing working binaries intact until verification succeeds.

> **Note:** Prebuilt downloads require a published stable GitHub Release tag
> (e.g. `v0.3.0`). Until a release tag is published, install from source below.

### Windows (PowerShell)

```powershell
irm https://raw.githubusercontent.com/RidTheWann/ROrchestrator/main/install.ps1 | iex
```

Options when running the downloaded script directly:

```powershell
.\install.ps1 -Version v0.3.0
.\install.ps1 -InstallDir "$env:LOCALAPPDATA\Programs\ROrchestrator\bin" -NoPathModify
```

- Installs `RO.exe` and `rorch.exe` under `%LOCALAPPDATA%\Programs\ROrchestrator\bin`.
- Adds that directory to your **user** `PATH` (never modifies machine-wide `PATH`, avoids duplicates).
- Open a new PowerShell or Windows Terminal window if `RO` is not immediately recognized.

### Linux and macOS (Shell)

```sh
curl -fsSL https://raw.githubusercontent.com/RidTheWann/ROrchestrator/main/install.sh | sh
```

Optional environment overrides:

```sh
RORCH_VERSION=v0.3.0 RORCH_INSTALL_DIR="$HOME/.local/bin" \
  curl -fsSL https://raw.githubusercontent.com/RidTheWann/ROrchestrator/main/install.sh | sh
```

- Installs `RO` and `rorch` under `$HOME/.local/bin` with `0755` permissions.
- On case-sensitive filesystems (Linux, case-sensitive APFS), the primary
  command is uppercase **`RO`**.
- If `$HOME/.local/bin` is not in your `PATH`, add it to your shell profile:

```sh
# bash (~/.bashrc)
export PATH="$HOME/.local/bin:$PATH"

# zsh (~/.zshrc)
export PATH="$HOME/.local/bin:$PATH"

# fish
fish_add_path "$HOME/.local/bin"
```

### From source

```sh
git clone https://github.com/RidTheWann/ROrchestrator.git
cd ROrchestrator
make build                  # builds ./RO and ./rorch
# or directly with go:
go build -o RO ./cmd/RO
go build -o rorch ./cmd/rorch
```

Or with `go install`:

```sh
go install github.com/RidTheWann/ROrchestrator/cmd/RO@latest
go install github.com/RidTheWann/ROrchestrator/cmd/rorch@latest
```

### Updating

Re-run the installer (`install.ps1` on Windows or `install.sh` on Linux/macOS).
Existing binaries are preserved until the new download passes SHA-256
verification.

### Uninstallation

- **Windows (PowerShell)**:
  ```powershell
  Remove-Item -Recurse -Force "$env:LOCALAPPDATA\Programs\ROrchestrator"
  ```
  (Optionally remove `%LOCALAPPDATA%\Programs\ROrchestrator\bin` from your user `PATH` in Windows Environment Variables.)
- **Linux / macOS**:
  ```sh
  rm -f "$HOME/.local/bin/RO" "$HOME/.local/bin/rorch"
  ```
- To also remove user configuration/state: delete `~/.config/rorchestrator` and `~/.local/state/rorchestrator` (and `.rorch/` inside projects).

### Node.js / npm distribution note

Native static Go binaries are the primary distribution method; **Node.js is not
a runtime requirement**. An optional npm wrapper is intentionally not published
in this release to avoid squatting/inventing an unapproved package name and to
keep checksum-verified native installers as the canonical path.

### Verify installation

```sh
RO version
RO doctor
```

## Authentication setup

ROrchestrator relies **entirely on each CLI's own sign-in**. It never asks for,
reads, copies or stores credentials. To check whether you are signed in, it
runs each CLI's documented status command and reads only the signed-in state:

| Provider    | Sign in (run it yourself)        | Status check used by `RO` / `rorch`              |
|-------------|----------------------------------|--------------------------------------------------|
| Claude Code | `claude`, then follow the prompt | `claude auth status --json` (only `loggedIn`, `authMethod` and `apiProvider` are read) |
| Antigravity | `agy login`                      | `agy login --status` (exit code only)            |

```sh
RO auth status        # exit code 0 if at least one enabled provider is signed in, 3 otherwise
RO providers          # versions and detected capabilities
```

If a provider reports itself as signed out, ROrchestrator will not route tasks
to it.

## Interactive mode

Run `RO` (or `rorch interactive`) inside any project directory to launch the
interactive terminal interface:

```text
+----------------------------------------------------+
|                   RORCHESTRATOR                    |
|                AI Coding Assistant                 |
+----------------------------------------------------+
| Version      : 0.3.0                               |
| Claude Code  : Connected                           |
| Antigravity  : Connected                           |
| Cache Engine : Active                              |
+----------------------------------------------------+
| Project      : ~/Projects/example                  |
| Provider     : AUTO                                |
| Session      : Ready                               |
+----------------------------------------------------+

/RO >
```

Type natural-language coding tasks directly at `/RO > `. Each task runs through
ROrchestrator's full pipeline (indexing, local cache reuse, smart routing,
targeted context retrieval, stable prompt prefixing, native CLI execution, and
automated build/lint/test verification). Compatible native sessions are tracked
separately per provider so follow-up prompts resume the matching Claude Code or
Antigravity session without cross-provider leakage.

When stdin or stdout is not an interactive terminal (piped input, CI, or
`TERM=dumb`), `RO` automatically falls back to a clean plain-text line reader
without raw terminal mode or ANSI escape codes.

### Slash commands

| Command | Action |
|---------|--------|
| `/help` | Show available commands and keyboard shortcuts |
| `/status` | Show project, provider availability/auth, model, cache, and active sessions |
| `/provider` | List providers and active selection |
| `/provider auto\|claude\|antigravity` | Switch active routing preference |
| `/session` | Show active ROrchestrator and native provider session IDs |
| `/session new` (or `/new`) | Start a fresh conversation session |
| `/session list` | List saved sessions in the current project |
| `/session resume <id>` | Resume a compatible session |
| `/model` | Display configured and active interactive model selection |
| `/model <name>` | Override model for the current interactive session (`/model default` resets) |
| `/stats` | Display usage statistics |
| `/stats cache` | Display local cache vs. provider-reported cache intelligence |
| `/doctor` | Run full environment and provider CLI diagnostics |
| `/config` | Display effective merged configuration |
| `/history` / `/history clear` | Show prompt history count or clear history |
| `/clear` | Clear the terminal screen |
| `/exit` / `/quit` | Exit ROrchestrator |

### Line editing & multiline input

- **Cursor & history**: Left/Right arrows, Home/End (`Ctrl+A`/`Ctrl+E`), Backspace/Delete, word jump (`Alt+B`/`Alt+F`), clear line (`Ctrl+U`), Up/Down history, `Tab` slash-command completion.
- **Multiline**: End a line with `\`, wrap a block in `""" ... """`, press `Alt+Enter` / `Ctrl+J`, or paste multi-line text (bracketed paste supported).
- **Cancel / exit**: `Ctrl+C` cancels the current line (or aborts only the running agent task and returns to `/RO > `); `Ctrl+D` on an empty line exits cleanly.
- **History privacy**: Prompt history stays **in memory by default**. Optional persistence (`repl.persist_history = true`) stores non-secret prompts outside the project under `~/.local/state/rorchestrator/history` (`0600`) and skips prompts matching secret patterns.

## Usage

`RO` supports interactive mode, one-shot natural-language prompts, and all
existing subcommands. The legacy `rorch` binary remains 100% compatible for
scripts and automation.

```sh
cd your-project
RO                                     # launch interactive mode
RO "Fix the authentication bug"        # one-shot natural-language task
RO "Explain the retry logic" --dry-run # inspect routing/context without calling a provider

RO init                                # create .rorch/, project config, and index
RO doctor                              # dependencies, providers, auth, verification commands
RO providers                           # detected CLI versions and capabilities
RO auth status                         # native provider sign-in state
RO review --mode cross-agent           # read-only review by the other provider
RO stats --cache                       # local cache vs provider-reported cache intelligence
RO cache stats                         # local cache storage, hit/miss, latency

# Legacy rorch command remains fully supported:
rorch run "Add pagination to the /users endpoint"
rorch run --agent antigravity "Refactor the config loader into smaller functions"
rorch run --permission read-only "Where is the retry logic implemented?"
rorch run --isolate "Rewrite the cache layer"
rorch run --continue "Also add tests for the edge cases"

rorch review                         # read-only review of uncommitted changes
rorch review --mode cross-agent      # reviewed by the provider that did NOT make the changes
rorch review --base main src/auth    # diff against main, limited to a path

rorch stats                          # runs, invocations, reported tokens/cost
rorch stats --savings --since 7d     # reported usage, local measurements, and estimates, kept separate
rorch stats --cache                  # local cache vs provider-reported cache intelligence
rorch stats --cache --json           # machine-readable cache intelligence report

rorch cache stats                    # local cache hits, misses, storage size, latencies
rorch cache inspect                  # metadata-only entry listing (no payloads)
rorch cache prune                    # remove expired, corrupt, or LRU-evicted entries
rorch cache clear --yes              # clear local cache (preserves index.json unless --include-index)

rorch context inspect                # index, languages, frameworks, project map
rorch context explain "Fix the login redirect"   # which files would be selected, and why

rorch session list
rorch session show <id>
rorch session resume <id> "Now update the docs"

rorch memory add --decision "Use table-driven tests for all new Go code"
rorch memory list

rorch config show                    # effective merged configuration
rorch config set context.budget_tokens 16000
rorch config set --project quality.run_lint false
rorch config trust                   # allow restricted keys in this project's config
```

Global flags: `-C/--project DIR`, `--json` (machine-readable output for most
commands), `--no-color`, `-q/--quiet`, `-v/--verbose`. Run `rorch help <command>`
for each command's options.

### Run options

| Flag | Meaning |
|------|---------|
| `--agent claude\|antigravity` | Use this provider instead of automatic routing |
| `--mode auto\|claude\|antigravity\|manual\|cross-review` (or `cross-agent`) | Routing mode for this run |
| `--permission read-only\|edit\|full` | Override the permission policy (`full` requires confirmation) |
| `--dry-run`, `--show-prompt` | Show routing, context and prompt without calling a provider |
| `--no-verify`, `--no-review` | Skip verification or independent review |
| `--continue`, `--session <id>`, `--new-session` | Session reuse control |
| `--isolate` | Run in a new git worktree and branch (requires a clean working tree) |
| `--yes` | Confirm risky settings in non-interactive use |

## Configuration

ROrchestrator reads configuration in three layers:

1. built-in defaults;
2. the user file `~/.config/rorchestrator/config.toml`. This honours
   `XDG_CONFIG_HOME` and can be overridden with `RORCH_CONFIG_DIR`;
3. the project file `.rorch/config.toml`.

Unknown keys are rejected, and values are validated. `rorch config show`
prints the effective result.

**Project trust.** A project config arrives with the repository, so it could
be written by someone else. Keys that affect safety are ignored until you run
`rorch config trust`, and ignoring them prints a warning. Those keys are:

- `permissions.policy` and `permissions.claude_allowed_tools`;
- `quality.commands`;
- the `[security]` section;
- `providers.*.path` and `providers.*.extra_args`.

Trust is bound to the file's hash. Any later edit revokes it.

Main settings and their defaults:

```toml
[general]
routing_mode = "auto"            # auto | claude | antigravity | manual | cross-review
default_provider = "auto"        # preferred provider when routing ties

[context]
budget_tokens = 12000            # upper bound for retrieved context (scaled down for simple tasks)
max_files = 12
full_file_max_tokens = 2500      # larger files are sent as excerpts
exclude = []                     # extra glob patterns never indexed
include_project_map = true
include_memory = true

[optimization]                   # each technique can be switched off
smart_retrieval = true
deduplication = true
compression = true
session_dedup = true
output_filtering = true
context_cache = true

[cache]                          # ROrchestrator's local artifact cache (.rorch/cache)
enabled = true
max_size_mb = 256                # LRU eviction threshold in MiB
max_entries = 10000
ttl = "168h"                     # default 7-day entry expiration

[repl]                           # Interactive mode (`RO`)
persist_history = false          # true: persist non-secret history in user state dir (0600)
max_history = 500

[session]
auto_reuse = false               # true: reuse a compatible recent session automatically
reuse_window = "2h"
max_sessions = 200

[execution]
timeout = "30m"
review_timeout = "10m"
isolation = "none"               # none | worktree

[permissions]
policy = "edit"                  # read-only | edit | full
claude_disallowed_tools = ["Bash(rm -rf:*)", "Bash(sudo:*)", "Bash(git push:*)",
                           "Bash(git reset --hard:*)", "Bash(curl:*)", "Bash(wget:*)"]
# claude_allowed_tools = ["Bash(go test:*)"]   # restricted key: needs `rorch config trust` in project config

[review]
cross_review = "auto"            # auto (high-risk tasks) | always | never
reviewer = "auto"                # auto | claude | antigravity

[quality]
enabled = true
run_build = true
run_tests = true
run_lint = true
max_fix_attempts = 2
command_timeout = "10m"
# [quality.commands]             # override detection; argv arrays, never shell strings
# test = ["go", "test", "./..."]

[analytics]
enabled = true                   # local metrics only (.rorch/metrics.jsonl); nothing is uploaded

[storage]
retention_days = 30              # run logs older than this are deleted
keep_full_logs = true

[security]
allow_shell_commands = false     # allow sh/bash/... as verification commands
detect_injection = true

[providers.claude]
enabled = true
path = ""                        # default: `claude` on PATH
model = ""                       # default: the CLI's own default
# extra_args = []                # flags that change permissions, output format or session are rejected

[providers.antigravity]
enabled = true
path = ""                        # default: `agy` on PATH
model = ""
```

### Permission policies

| Policy | Claude Code | Antigravity |
|--------|-------------|-------------|
| `read-only` | `--permission-mode dontAsk` (or `plan` on older CLIs); allow only `Read,Grep,Glob`; edit, write, Bash and WebFetch disallowed | `--mode plan` |
| `edit` (default) | `--permission-mode acceptEdits` plus the disallowed-tool list | `--mode accept-edits` |
| `full` | `--permission-mode bypassPermissions` | `--dangerously-skip-permissions` |

Headless runs pass `--permission-prompts none`, so anything the policy does
not allow is denied instead of waiting for input. Denials are shown as
warnings in the run report.

`full` is never a default. Every run that would use it needs an interactive
confirmation or `--yes`, even when `full` is set in configuration. A project
config can set it only after `rorch config trust`. The CLI refuses
`extra_args` that would bypass permissions.

## Token optimization

The goal is to spend fewer tokens **without lowering output quality**. Each
technique below can be switched off in `[optimization]`. None of them works by
hiding output or by adding hidden model calls: every provider call
ROrchestrator makes is listed in the run report and in `rorch stats`.

| Technique | What it does |
|-----------|--------------|
| **Smart retrieval** | Ranks files and symbols for the task (BM25, symbol and path matches, explicit file mentions, import graph, sibling tests) and stops at a relevance cut-off. Files are sent whole, as excerpts around relevant symbols, or as a one-line reference, within the budget. |
| **Complexity-scaled budget** | Simple tasks get about a third of the context budget, medium tasks two thirds, complex tasks the full budget. |
| **One provider by default** | A second provider is called only for review, when you ask for it or the task is high-risk. |
| **Session deduplication** | When a session is resumed, chunks the agent already received are replaced by short references, and an unchanged project map is not re-sent. A reference is used only when it is cheaper than the content. |
| **In-prompt deduplication** | Identical chunks and repeated instructions are sent once. |
| **Compression** | Strips license headers, trailing whitespace and runs of blank lines. Code is otherwise unchanged. |
| **Output filtering** | Build and test output sent back to the agent during a fix keeps errors, failures and their context, and drops progress bars and passing-test noise. Full logs are kept locally. |
| **Targeted verification** | Checks run only for changed packages where the ecosystem allows it. A fix loop re-runs only the failed checks first. |
| **Incremental index & local cache** | Unchanged files are not re-parsed (protected by size, mtime, inode/ctime and a racy-mtime guard). Deterministic local artifacts (per-file analysis, project maps, ranked retrieval, output filtering) are stored in a content-addressed SHA-256 local cache under `.rorch/cache/`. |
| **Stable prompt prefix** | Prompts place deterministic sections first (orchestration instructions, project conventions, constraints) with no timestamps or random identifiers, followed by dynamic sections (task, fenced retrieved context with random nonce, verification). |

### Cache intelligence (local vs. provider)

ROrchestrator keeps two fundamentally different caching layers strictly separate:

1. **ROrchestrator-managed local cache (`.rorch/cache/`).** Content-addressed SHA-256 storage for deterministic local computations (symbol/import/term analysis, project maps, retrieval results verified against current source hashes, and deterministic output filtering). Side-effectful commands and AI responses are never cached. Secret files and secret-matching payloads are excluded. Corrupt or stale entries are rejected and cleaned up automatically.
2. **Provider-managed prompt caching (Claude Code / Antigravity).** Controlled entirely by each provider's native CLI and backend. ROrchestrator constructs prompts with a deterministic stable prefix and preserves compatible sessions/model affinity, **but cannot guarantee provider cache hits** and never accesses private provider cache internals. Separate CLI invocations are never assumed to share provider cache state.

### How savings and cache metrics are reported

`rorch stats --savings` and `rorch stats --cache` keep **three independent categories** strictly separate:

- **Reported by provider CLIs (measured).** Input, output, cache read, cache write, thinking tokens, and cost exactly as reported by each CLI's JSON stream. Unavailable metrics display `NOT REPORTED` (for example, Antigravity's documented headless output reports `cache_read_tokens` and `thinking_tokens` but does not report cache write tokens).
- **Locally measured (non-billing).** Local cache hits, misses, bytes reused, bytes recomputed, storage size, sessions reused, and context chunks deduplicated. Local bytes reused are never converted into provider token claims.
- **Local estimates.** Heuristic prompt sizes and estimated token reductions from deduplication, compression, and output filtering. These come from a local heuristic counter, not provider billing data.

ROrchestrator does **not** claim a fixed savings percentage. Agents can still
read additional files with their own tools, so "withheld by targeted
selection" is not the same as tokens saved. Whether your total usage goes
down depends on the task, the project and the agent's own behaviour.

## Security

- **No credential handling.**
  - ROrchestrator never reads, copies, intercepts or stores provider
    credentials, and it does not inspect the CLIs' private credential
    storage.
  - Authentication status comes only from each CLI's documented status
    command.
  - Subprocesses inherit your environment as-is, so each CLI can use its own
    sign-in.
- **Secrets never enter agent context.** The following are excluded from the
  index and from all prompts:
  - environment files (`.env`, `.env.*`), except `.example`, `.sample` and
    `.template` variants;
  - private keys and certificates, `id_rsa*`, `.npmrc` and `.netrc`;
  - credential and secret data files, and Terraform state and variable files;
  - directories such as `.ssh` and `.aws`.

  Secret-looking values inside other files are redacted before they are sent
  or written to logs. This covers API keys, tokens, JWTs, private key blocks,
  `Authorization` headers and URL credentials.
- **Prompt-injection protection.**
  - Repository content is placed in a fenced `<untrusted-data>` block with a
    random nonce, and the agent is told to treat it as data, never as
    instructions.
  - Common injection patterns are detected and reported, for example
    "ignore previous instructions", requests to reveal secrets, or
    instructions to bypass permissions.
- **Safe execution.**
  - No shell string concatenation: every command is an argument vector.
  - Verification commands pass a policy that blocks shells, destructive
    commands (`rm`, `sudo`, `curl`, `wget`, …) and remote-changing git or
    package commands (`git push`, `git reset`, `npm publish`, …).
  - Timeouts and process-group termination apply to every subprocess.
- **No destructive git operations.** ROrchestrator never commits, pushes,
  resets or deletes branches. `--isolate` creates a worktree and branch and
  leaves them for you to merge or delete.
- **Sensitive changes are flagged.** Agent edits to the following are listed
  in the report for you to inspect:
  - CI pipelines (`.github/workflows`, GitLab CI, CircleCI) and git hooks;
  - `.git/`, `.gitmodules` and `.gitattributes`;
  - agent configuration (`.claude/`, `.gemini/`) and `.rorch/config.toml`;
  - secret files.
- **No telemetry.** Analytics are local files only.

See [SECURITY.md](SECURITY.md) for how to report vulnerabilities.

## Local data and retention

All ROrchestrator data stays on your machine.

| Location | Contents | Retention |
|----------|----------|-----------|
| `~/.config/rorchestrator/config.toml` | Your user configuration | Until you delete it |
| `~/.local/state/rorchestrator/trust.json` | Hashes of trusted project config files | Until you delete it |
| `~/.local/state/rorchestrator/cache/` | Provider capability cache (versions, supported flags) | Rebuilt when an executable changes |
| `.rorch/config.toml` | Project configuration, the only file meant to be committed | Yours |
| `.rorch/index.json` | Index: paths, hashes, stat metadata, symbol names and signatures, term statistics. **No file bodies.** | Updated incrementally; preserved by `rorch cache clear` unless `--include-index` |
| `.rorch/cache/` | Content-addressed local artifact cache (file analysis, project maps, redacted retrieval artifacts, output filtering) and cumulative local cache stats | Bounded by `[cache]` `max_size_mb`, `max_entries`, and `ttl`; manage via `rorch cache` |
| `.rorch/sessions/` | Session metadata: task text, provider session id, model affinity, prefix hash, hashes of chunks already sent | Oldest beyond `session.max_sessions` are pruned |
| `.rorch/runs/<id>/` | Redacted prompts, agent results and verification logs | Deleted after `storage.retention_days` (default 30); disable with `keep_full_logs = false` |
| `.rorch/metrics.jsonl` | Per-invocation usage records (reported and estimated) | Until you delete it; disable with `analytics.enabled = false` |
| `.rorch/memory.json` | Decisions and notes you added (redacted) | Until you remove them |

`rorch init` writes a `.rorch/.gitignore` that ignores everything except
`config.toml`. All state files are created with `0600` permissions. Deleting
`.rorch/` removes all project data. The provider CLIs keep their own session
history under their own retention policies.

## Troubleshooting

- **`RO: command not found` after installation**:
  - Windows: open a new PowerShell/Windows Terminal window so the updated user `PATH` (`%LOCALAPPDATA%\Programs\ROrchestrator\bin`) takes effect.
  - Linux / macOS: confirm `$HOME/.local/bin` is in your `PATH` and remember `RO` is uppercase on case-sensitive filesystems.
- **Installer reports no stable release found**:
  - Prebuilt downloads require a published GitHub Release tag (`v*`). Build from source with `make build` or `go install` until a release is published.
- **Provider shows `Not signed in` or `Not installed`**:
  - Install and sign in with the provider's own CLI (`claude` or `agy login`), then run `RO doctor` or `/doctor` inside `RO`.
- **Interactive editing or colors look garbled in an older terminal**:
  - Set `NO_COLOR=1` to disable ANSI colors, or `TERM=dumb` to force plain-text line reading.

## Exit codes

| Code | Meaning |
|------|---------|
| 0 | Success |
| 1 | General error |
| 2 | Invalid usage |
| 3 | Provider not installed, not signed in, or no usable provider |
| 4 | Verification failed after the allowed fix attempts |
| 5 | Provider execution failed (error result, overloaded, crashed) |
| 6 | Confirmation required (for example `--permission full` without `--yes`) |
| 130 | Interrupted |

A run whose changes could not be verified (for example, no checks are
available for the project) reports the status `UNVERIFIED`. It never reports
`SUCCESS` in that case.

## Testing status

- `go test ./...` runs unit tests and integration tests: real git
  repositories, a real Go toolchain, and **fake `claude` and `agy`
  executables** that replay recorded stream formats. The tests make no
  network calls and use no provider quota.
- **Claude Code integration** has also been exercised by hand against the
  real Claude Code CLI (v2.1.x): an edit task with verification, and a
  read-only review.
- **Antigravity integration has only been tested against a mock executable**
  built from Antigravity's published CLI documentation. It has not yet been
  verified end-to-end against a real `agy` installation. Reports and pull
  requests from Antigravity users are very welcome.

## Known limitations

- **Antigravity is unverified end-to-end** (see above). Its stream format,
  flags and `agy login --status` behaviour follow the public docs and may
  differ in some versions. Version detection reports "unknown" when `agy`
  has no version flag.
- **Agents cannot run your build or tests in the default `edit` policy.**
  - Claude Code's Bash tool is not allowed in headless edit mode, so the
    agent cannot run your build or tests itself. ROrchestrator runs
    verification instead and sends failures back to the agent.
  - You can pre-approve specific commands with
    `permissions.claude_allowed_tools`, for example `["Bash(go test:*)"]`.
- **Token estimates are heuristic.** The local counter does not use either
  provider's tokenizer. Only the "reported" figures are measurements.
- **The agent may read more files.** Targeted context reduces what
  ROrchestrator sends, but agents can still open other files with their
  own tools, and that usage appears in the reported figures.
- **Symbol extraction** is exact for Go (AST) and regex-based for other
  languages.
- **Verification detection** covers Go, Node (npm/pnpm/yarn/bun), Rust,
  Python (pytest) and Makefiles. Other projects need `quality.commands`.
  Node checks are skipped when `node_modules` is missing.
- **Provider prompt caching is outside ROrchestrator's control.** Stable prompt
  prefixes and session/model affinity improve prefix consistency, but provider
  cache hits depend on each provider CLI's internal prompting, system prompt,
  TTL, and backend routing. Local prompt prefix hashes are not provider cache
  keys. Antigravity does not currently document cache write token reporting, so
  Antigravity cache writes display `NOT REPORTED`.
- **Windows** builds compile and pass `go vet`. Process-group termination is
  simpler there (direct kill), inode/ctime stat metadata falls back to
  size + mtime + racy-mtime window checks, and the fake-CLI tests are skipped
  on Windows.
- **Cost figures** appear only when a CLI reports them. Subscription usage
  limits cannot be derived exactly from token counts.

## Roadmap

- End-to-end validation of the Antigravity adapter against real `agy`
  releases, plus recorded fixtures from real streams.
- Parallel sub-task execution in isolated worktrees, with a merge step.
- Tree-sitter-based symbol extraction for more languages.
- A configurable allow-list of safe verification commands for agents (for
  example, test runners only).
- More ecosystems for verification detection (Java/Gradle/Maven, .NET, Ruby).
- `rorch session prune` / `rorch data purge` commands.
- Signed release binaries and package-manager distribution.
- Additional provider adapters behind the same interface.

## Contributing

Contributions are welcome. See [CONTRIBUTING.md](CONTRIBUTING.md).

## License

Copyright 2026 the ROrchestrator authors.

Licensed under the [Apache License, Version 2.0](LICENSE). See [NOTICE](NOTICE)
and [THIRD-PARTY-LICENSES.md](THIRD-PARTY-LICENSES.md).

"Claude" and "Claude Code" are trademarks of Anthropic, PBC. "Antigravity"
and "Google" are trademarks of Google LLC. Their names are used only to
identify the third-party tools ROrchestrator works with.
