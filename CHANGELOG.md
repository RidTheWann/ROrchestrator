# Changelog

All notable changes to ROrchestrator are listed here. Versions follow
[Semantic Versioning](https://semver.org/); dates are release dates (UTC).

## [Unreleased]

## [1.3.2] — 2026-12-16

Security and reliability release from a full audit of 1.3.1. It closes
several ways an untrusted repository could run commands or read secrets,
fixes Windows and macOS breakage, and corrects quota routing. Sessions,
caches and `--json` output from 1.3.1 keep working; see **Changed** for
the few configuration changes.

### Security

- `RO config set --project` no longer trusts a repository's existing,
  untrusted `.rorch/config.toml`.
- Untrusted project configs may only set an allowlist of non-security
  keys; everything else (permissions, quality switches and commands,
  isolation, provider paths and `extra_args`, …) waits for
  `RO config trust`.
- Rule files (`RO.md`, `AGENTS.md`, `CLAUDE.md`) with prompt-injection
  findings are fenced as untrusted data and reported in the security
  notice.
- The command policy closes bypasses through wrappers (`env`, `timeout`,
  `xargs`, `npx`, …), `env -S`, dangerous environment variables,
  `find -fprint*` and inline interpreter code.
- Git filter drivers defined in a repository's own config no longer run
  during RO's internal git calls.
- Symlink escapes closed in path confinement, workspace copies,
  checkpoint restore and Arena apply (now transactional with rollback).
- Secret files stay out of diffs for paths with spaces, quoted paths and
  renames; redaction covers JSON `Authorization` headers, password-only
  URLs and quoted values with spaces.
- The release workflow no longer interpolates inputs into shell, and dev
  builds are published only as prereleases.

### Fixed

- Windows: command output with CRLF line endings is no longer erased;
  whole process trees are stopped (Job Objects); a lone `Esc` no longer
  hangs; `install.ps1` works under StrictMode.
- macOS: project rule files load again (`/var` → `/private/var`).
- An exhausted Opus pool now routes Claude to Sonnet instead of retrying
  Opus.
- A long-running local session is no longer marked interrupted.
- Line numbers or addresses containing 401/429/503 no longer hide crashes
  or look like auth/rate-limit errors.
- `SIGTERM` at the prompt restores the terminal and exits; coloured text
  and wide characters are truncated correctly.
- Session context dedup is only saved after a successful call; failover
  only switches once the backup is ready; git errors are no longer
  reported as "no changes"; worktree runs verify the worktree's code.
- Cross-process locks now use OS file locks, and the account registry,
  quota, model, memory and cache-stats files are updated under them.
- The local cache no longer reads and hashes every entry at startup.
- `/undo` keeps file modes, does not write through symlinks and removes
  staged new files; split escape sequences no longer cancel a task.
- Indonesian and English requests such as "halo perbaiki bug login" or
  "Can you fix this bug?" are routed as edits; `--effort High` works.
- `RO update`: no silent truncation, atomic RO + rorch swap with rollback,
  correct prerelease ordering.
- `--json` output of `init` and `accounts remove` stays valid JSON;
  `doctor`'s status matches its exit code.

### Added

- `RO cache verify` checks every cache entry.
- `RO compete --yes` confirms bypass/ultra arenas.
- Windows CI job; shell completions are generated from one table and
  cover every command.

### Changed

- `providers.*.extra_args` rejects more agent flags (`--add-dir`,
  `--append-system-prompt`, `--mcp-config`, `--plugin-dir`, …) in every
  config. A config that sets one of them no longer loads.
- `install.sh` requires curl, or a wget that can enforce HTTPS-only.
- Cache artifacts larger than a quarter of `max_size_mb` are not stored.

## [1.3.1] — 2026-12-15

A headless run that agy (or Claude Code) could not finish because an
action was denied now fails with the reason and the way to allow it,
instead of being reported as done. Configuration, sessions, caches and
`--json` output from 1.3.0 keep working unchanged.

### Fixed

- **A run blocked by a denied action is no longer reported as done.** When
  the agent ends without a result because a headless run could not approve
  an action it needed (agy in `manual` mode denies every command, even
  listing a folder), the run fails with that reason. RO keeps agy's whole
  advice (it was cut off before its example allow rule) and says how to
  allow the action: `/mode auto` (for agy only where its terminal sandbox
  is available: on Windows, Windows 11 24H2 with the August 2026 update),
  `/mode bypass` (for agy, Antigravity's Turbo preset), or an allow rule in
  the CLI's own settings.

## [1.3.0] — 2026-12-15

Claude Code and agy share ordinary work evenly, every call (plans,
reviews, partner plans, fixes, Arena) gets the model and effort its task
calls for, heavy Claude tasks use Opus, and Indonesian prompts are
classified as fully as English ones. Configuration, sessions, caches and
`--json` output from 1.2.0 keep working unchanged.

### Changed

- **Neutral tasks are shared.** An ordinary feature, bugfix, small refactor
  or review (no preference from you or balanced routing) goes to the
  provider with the fewest recent runs (`+8`), instead of always starting
  at `claude`.
- **History bonuses need comparable records.** A provider's good local
  record only earns a bonus once every eligible provider has
  `min_observations` runs, so the provider used first no longer keeps all
  work because the other was never observed. Penalties still apply.
- **Claude's reasoning tier uses `opus`.** Complex, critical and extreme
  tasks run with `--model opus` instead of the plan's default model;
  `[router.models.claude] reasoning = ""` keeps the default.
- **A conversation moves up a model tier for a heavier task** (never down),
  with a note: small talk on the fast model no longer pins the session to
  it until `/new`.
- **Model tiers from identifiers** look at the family first: `sonnet`
  variants are balanced (also `-thinking`), `pro`/`opus` `-low` variants
  are balanced, `flash` variants stay fast. Within a tier the variant
  closest to the recommended effort (`-high`, `-low`) is preferred.

### Fixed

- **Supporting calls are model-routed.** The collaboration partner's plan,
  reviews, `RO plan` and its critique, and Arena competitors used the
  configured model with no effort; fixes after verification or review
  could switch the conversation's model. They now get a routed model and
  effort, and fixes keep the implementation's.
- **Indonesian prompts** are classified fully: review (`tinjau`),
  architecture (`rancang`, `arsitektur`), security (`keamanan`,
  `kata sandi`, `autentikasi`, `pembayaran`), scope (`seluruh`,
  `tulis ulang`), deep debugging (`kebocoran memori`, `akar masalah`) and
  extreme depth (`mendalam`, `analisis menyeluruh`).
- **Run, session and Arena IDs no longer collide** when several are made
  in the same second: their random part is 48 bits (was 24).

## [1.2.0] — 2026-12-15

The input box stays on screen while a task runs, Claude Code and agy share
the work and collaborate on hard changes, permission modes go from
read-only to ultra bypass, and light chat goes to the cheapest model.
Configuration, sessions, caches and `--json` output from 1.1.0 keep
working unchanged.

### Added

- **The input box stays on screen while a task runs.** The activity line,
  the box and a hint stay at the bottom of the terminal; output scrolls
  above them. Text typed meanwhile is kept: Enter queues it as the next
  message, sent when the task ends (a stopped task puts it back in the box
  instead). Esc with nothing typed stops the task, like Ctrl+C.
- **Your own MCP servers, plugin servers and skills are pre-approved for
  Claude Code** (`[permissions] allow_personal_tools`, on by default). A
  headless run cannot ask for permission, so their tools used to be denied
  ("needs approval"). RO now adds `--allowedTools` rules for user-scope
  servers, local-scope servers of the project, the MCP servers of enabled
  plugins (`mcp__plugin_<plugin>_<server>`) and the `Skill` tool, for native
  logins and isolated accounts, in runs that edit. A repository's own
  `.mcp.json` servers are never approved; the key is restricted in project
  configs. agy keeps its own setup: `RO accounts sync-agy` gives it yours.
- **Computer use through Claude in Chrome.** `/computer on`, `RO run
  --browser` or `[computer] browser = true` start Claude Code with
  `--chrome` (when its `--help` lists it) and pre-approve its browser
  tools, so it can open pages, click, type and read them in your Chrome.
  Read-only runs never use it; agy says it cannot.
- **Tokens saved bar** under the input box: the prompt tokens kept out of
  this session's prompts by targeted context, deduplication, compression
  and output filtering, the share of prompt size that is, and the cache
  reads providers report.
- **Shift+Tab** switches the permission mode of the next tasks (edits on /
  read-only), shown under the box. **`!command`** runs a shell command in
  the project and prints its output.
- **Grounded answers.** Every prompt asks the agent to base claims on files
  it opened and commands it ran, never to invent names, APIs or results,
  and never to say tests pass without running them. When a reply says
  tests pass but no test run was seen, the summary flags the claim as
  unconfirmed.

- **Providers collaborate on complex changes** (`[router] collaboration`,
  `auto` by default). For complex or high-risk changes the second provider
  drafts a plan, the selected one implements it, the second reviews the
  diff and gives a verdict, and the first fixes what it asked for once.
  The summary shows the chain, e.g. `antigravity planned → claude
  implemented → antigravity reviewed: approved`.

- **Permission modes: manual, auto, bypass and ultra bypass.** `/mode`,
  Shift+Tab, `RO run --permission` and `[permissions] policy` take
  `manual` (= `edit`), `auto` (Claude Code's auto mode, agy `--mode
  auto`), `read-only`, `bypass` (= `full`) and the new `ultra`, which
  also drops RO's deny list (`rm -rf`, `sudo`, `git push`, `curl`, ...)
  so nothing is blocked. Both bypass modes need a confirmation: `--yes`,
  or choosing them with `/mode`.

- **Light chat goes to the cheapest model.** Claude Code runs now use
  `--model haiku` for simple questions and small talk and `--model sonnet`
  for normal tasks, keeping your default model for complex ones; agy
  already picks from every model `agy models` lists (flash for light
  chat). Pin or turn off a tier in `[router.models.claude]`; a model set in
  `providers.claude.model` or on the account turns the aliases off.
- **Indonesian prompts and small talk are understood by the router.**
  `jelaskan`, `apa itu`, `kenapa` are questions; `buatkan`, `tambahkan`,
  `bikin` are changes; `perbaiki` is a fix. A greeting or thanks (`halo`,
  `terima kasih`) is answered read-only by the fastest model instead of
  being treated as a code change.

### Changed

- **Balanced routing** (`[router.provider_selection] balance`, on by
  default). Ties used to go to Claude Code on priority order, so agy was
  rarely picked. Questions, docs and tests now go to agy and security,
  architecture and complex work to Claude Code, unless your
  `task_preferences` say otherwise; and when one provider handled most of
  the recent runs, the other gets a small boost.
- A `permissions.policy = "full"` in your user config works in interactive
  mode; it used to stop every task with "re-run with --yes".
- Interactive output is word-wrapped to the terminal width, and wrapped
  lines continue under their text instead of at column 0. Sent prompts
  are shaded, with a blank line between each reply and the next prompt.
- Python verification uses pytest when the project configures it or it is
  installed, and otherwise the standard library's `unittest`. A project
  without Python test files gets no test check (pytest failed with "no
  tests collected"), and a `tests/` folder in a non-Python project no
  longer adds one.

### Fixed

- Tool calls in interactive mode showed as a blue emoji square on Windows
  (Windows Terminal draws `⏺` as an emoji). Windows now uses `●`, as
  Claude Code does there.

## [1.1.0] — 2026-12-15

Isolated accounts bring your own MCP servers, plugins and skills along, agy
can be given the same setup, and interactive mode takes on the look of
Claude Code and agy. Configuration, sessions, caches and `--json` output
from 1.0.0 keep working unchanged.

### Added

- **Isolated Claude accounts inherit your personal Claude Code setup.** An
  account with its own `CLAUDE_CONFIG_DIR` used to see none of the MCP
  servers, plugins and skills you set up for `claude` outside ROrchestrator.
  Each run now passes them on with Claude Code's per-session flags, reading
  the personal configuration only:
  - MCP servers of user scope and of the project's local scope, as
    `--mcp-config <profile>/ro-inherited/mcp.json` (owner-only; not in
    read-only runs).
  - Installed plugins enabled for the project, as `--plugin-dir`, with their
    MCP servers, skills, commands, agents and hooks.
  - Personal `skills/`, `commands/` and `agents/`, copied into a plugin named
    `personal` (refreshed only when a file changed).
  The account's own servers and plugins win on a name clash. Each run says
  once what was inherited, and warns when MCP tools would be denied because
  a headless run cannot ask for approval, with the
  `permissions.claude_allowed_tools` entry that allows them. Configure with
  `[accounts.inherit]` `mcp_servers`, `plugins`, `skills` (all on by
  default). Native Claude logins already use the personal configuration and
  are unchanged. See
  [docs/accounts.md](docs/accounts.md#what-an-isolated-account-inherits).
- **`RO accounts sync-agy`** gives the Antigravity CLI the same setup. agy
  has no per-session flag for MCP servers or plugins, so this command adds
  what agy lacks to agy's own configuration with agy's own commands, after
  showing the plan (`--dry-run` to only look, `--yes` without a terminal):
  `agy mcp add` for each missing personal MCP server (stdio and http; values
  of environment variables and headers are never printed), `agy plugin
  import claude` for missing enabled plugins, and `agy plugin import` of a
  `personal` plugin with your skills, commands and agents. Servers and
  plugins agy already has are never changed; nothing changes when
  `agy mcp list` or `agy plugin list --json` fails.

### Changed

- **Interactive mode looks like Claude Code and agy.** In a terminal the
  input sits in a rounded box with the status line under it, and a sent
  prompt stays as `> text`. Each response starts with a header marked and
  colored per provider (`● claude` orange, `◆ agy` blue) with the account,
  model and effort of the run; tool calls show as `⏺ Tool(detail)` and
  failed ones as `⎿ error`. Preparation stages collapse into one
  `✻ <stage>… · 3s · Ctrl+C to stop` line (each still prints with
  `--verbose` and in piped sessions, now as `◦ Stage · detail` instead of
  `[RO ROUTER]`-style tags). The startup banner is a box titled
  `RO <version>` with the project, the account each provider uses, and the
  cache and routing state; the task summary starts with `✓ Done`,
  `✗ Failed` or `! No changes` and the reported cost. ASCII marks with
  `RO_ASCII=1`; piped sessions stay plain.

## [1.0.0] — 2026-12-15

First stable release. Configuration files, session records, caches and
`--json` output from 0.9.x keep working unchanged; `--json` only gains fields.

### Added

- **Provider CLI crash diagnosis.** When a provider CLI crashes (a Bun or
  Node.js runtime crash report, a Go panic with its goroutine dump, or
  termination by `SIGABRT`, `SIGSEGV`, `SIGILL`, `SIGBUS`, `SIGFPE` or
  `SIGTRAP`), the task fails with `provider CLI crashed` and the first line of
  the crash, for example `the Bun runtime inside the CLI crashed: panic:
  malloc: ...`, instead of a generic execution error. Termination by
  `SIGKILL` is reported as `the CLI was killed by SIGKILL (often the system
  running out of memory)` in the same category. Timeouts and Ctrl+C are never
  reported as crashes. A Node.js or Go crash report without a crash signal
  could come from a program the CLI ran, so it counts only when stderr shows
  no sign-in, rate-limit or availability error; those keep their category
  (an authentication failure still never fails over).
  - New failure category `provider_crash`. In `auto` mode with
    `general.auto_failover = true` it fails over like a temporary error: only
    when the workspace is provably unchanged and the session is not resumed.
  - With a pinned provider, the warning says the CLI itself crashed, how to
    reproduce it, and which other provider can be used meanwhile.
  - Exit code `5` (provider execution failed), as before.
- **Time breakdown.** Run reports have `timings` (`index`, `providers_wait`,
  `prepare`, `agent`, `other`) and each invocation a `duration`, shown as
  `Time spent` in `RO run` and `Time:` in interactive mode, so time spent in
  ROrchestrator is told apart from time spent in the provider CLI.
- **Mistyped commands are not sent as tasks.** `RO Doctor` (a command name in
  another letter case, alone or followed only by flags) stops with
  `did you mean RO doctor?` and exit code `2` instead of running the word as a
  coding task. In interactive mode a lone command word without its `/`
  (`exit`, `doctor`, `undo`, ...) prints which command it names and runs
  nothing. Sentences are tasks as before; there is no fuzzy matching.

### Changed

- **Much faster cold start on large projects.** Measured with fake provider
  CLIs: a cold index of 3,000 real source files went from 8.6s to 1.2s and
  5,000 small files from 35s to 3.4s; warm runs are not slower.
  - The local cache tracks its entry count and size in memory and prunes only
    when over `max_entries` / `max_size_mb` (or a single entry is over a
    quarter of the size limit), plus a full sweep for expired entries at most
    once a day (marker file `last-sweep` in the cache directory). Before, every
    64 writes re-read and verified every entry.
  - A write that puts the cache over a limit evicts least-recently-used
    entries down to 90% of that limit (before: to exactly the limit), so a
    full cache is not rescanned on every write. The limits themselves are
    unchanged. Each process counts its own writes, so processes running at
    the same time can exceed the limits briefly until one of them prunes.
  - Cache entries are written atomically (temporary file and rename) without
    an `fsync` each, because they can always be rebuilt and every read checks
    them. Session, checkpoint and configuration files are still synced.
  - Changed files are read, checked and analyzed by up to 8 workers; results
    are merged in listing order, so the index and its statistics are the same
    as before.
  - Secret detection and redaction skip patterns whose required literal text
    (for example `sk-ant-`, `ghp_`, `-----BEGIN `) is absent. Results are
    identical, which tests and a fuzz test check against the unfiltered
    patterns.
  - Provider detection runs at the same time as indexing, and each CLI's
    `--version` and `--help` are read at the same time.
  - In interactive mode, a sign-in the CLI confirmed is reused by tasks for up
    to 10 minutes instead of running the CLI's auth status command before
    every task. Only a confirmed sign-in is remembered; an authentication
    failure forgets it at once; `/status`, `/provider` (without arguments),
    `/account` and `/doctor` always ask the CLI again. Nothing is written to disk.

## [0.9.5] — 2026-12-15

### Added

- **Dual-Agent Arena without git worktrees.** `RO compete --isolation copy`
  (or `--copy`, `/compete --copy`) runs each agent in a private copy of the
  project folder, so the arena works in projects without git (local games,
  prototypes) and with uncommitted changes. `arena.isolation = "auto"` (the
  default) keeps git worktrees in a git repository with a commit and uses
  copies otherwise.
  - Copies live in the user state directory, outside the project. VCS,
    dependency and cache folders and secret files are not copied; links
    leaving the project are skipped; each copy is limited by
    `arena.copy_max_mb`.
  - Changes come from SHA-256 snapshots, and diffs from a built-in unified diff
    (`internal/workspace`).
  - Applying refuses files edited since the arena started and backs up the
    files it replaces, so `/undo` works without git.
- Config: new `[arena]` section (`isolation = "auto" | "worktree" | "copy"`,
  `copy_max_mb`). Existing configurations load unchanged; with the default
  `auto`, git repositories keep using worktrees.
- **Model capability intelligence (`internal/modelcap/`).** A central registry
  of what each CLI reports about its models: tri-state capabilities
  (`supported` / `unsupported` / `unknown`, never inferred from names), context
  window and output limits only when reported, per-model effort levels,
  availability (`listed`, `observed`, `documented`, `removed`) and the source of
  every field. Discovery runs the adapter's official list command, is cached per
  identity in `models.json` (schema v2, v1 migrated) for
  `router.model_selection.discovery_ttl`, records added/removed models, and on
  failure keeps the previous list marked stale with an error kind (`unsupported`,
  `auth`, `format`, `canceled`, `execution`), so a failed discovery is never
  mistaken for an unavailable model. Successful local runs are recorded as
  observations. The registry never routes; the Model Router reads it.
- **`RO models --capabilities | --details <model>`** and **`/models`
  (`refresh`, `capabilities`, `<model>`)**. Unknown fields are listed explicitly.
  Claude Code models quoted in `claude --help` are shown as documented
  (unverified); models used in successful runs as observed. `--json` keeps the
  v0.8 keys and adds `model_selection`, `capability_snapshot`, `observed_models`.
- **Model Router evidence.** `[RO ROUTER]` shows `Evidence :` lines with the facts
  behind the model and effort choice. Within a tier, a model that reports the
  recommended effort level is preferred.
- **Adapter architecture.** Adapters are registered in `internal/provider/builtin`
  through `provider.Registry` (validated IDs, duplicate rejection). Optional
  interfaces: `ModelLister`, `ModelSelectionDescriber`, `Initializer`, `Closer`
  (plus the existing `EnvBinder` and `CapabilityAssessor`). Engines initialize
  adapters on creation (a failed `Init` makes the adapter unusable) and shut them
  down when a command or interactive session ends. `provider.RunLifecycle` is the
  conformance check. `RO providers --adapters` lists each adapter's optional
  interfaces. The orchestrator, model router, model listing and `RO models` no
  longer contain provider-specific branches. No code is loaded at run time.
- **Session intelligence (`internal/session/`, schema v4).**
  - Checksummed records (corrupt or truncated files are reported, never rewritten),
    per-session lock files for cross-process updates, atomic writes.
  - Status `active`, `running`, `interrupted`, `native_missing`, `archived`.
  - Execution tracking with crash recovery: a dead local process is detected
    immediately, an execution on another machine after
    `session.interrupted_after`. A session running in another live process cannot
    be resumed.
  - Detection of a lost native session: the next resume continues in a new native
    session with a context package.
  - Titles, decisions, pending work, verification results, routing history and
    provider changes.
  - Optional age-based retention (`session.retention_days`, off by default).
    Archived and running sessions are never pruned.
- **Cross-provider context transfer.** `RO sessions transfer <id> --to <provider>
  [--account ID]` and `/session transfer <provider> [account]` create a linked
  session for the target identity, which continues through a deterministic,
  budgeted (`session.transfer_budget_tokens`, default 1200), deduplicated session
  context package. Native session IDs, transcripts and credentials are never
  transferred. Automatic failover records the provider change on the backup
  session.
- **`RO sessions`** (alias of `RO session`): `list [--all --provider --limit]`,
  `current`, `show`, `resume`, `rename`, `note`, `archive [--undo]`,
  `export [--output --force]` (local JSON), `delete [--yes]`, `transfer`,
  `recover`. Interactive: `/session info|transfer|rename|note`.
- **Checkpoints linked to sessions.** A checkpoint records the session it was
  taken during (provider, account, model, effort, task, run, changed files,
  verification). `checkpoint list` shows a SESSION column.
- Docs: `docs/models.md`, `docs/adapters.md`, `docs/sessions.md`,
  `docs/context-transfer.md`.

### Changed

- `modelroute.CapsFor` is replaced by `modelroute.CapsOf` / `CapsFromSelection`,
  which read the adapter's `ModelSelectionDescriber`.
- The capability cache is version 2 (adds models documented in `--help`); older
  entries are detected again once.
- Session files are written as schema v4. v2/v3 files are read and migrated when
  next saved. Older ROrchestrator versions skip v4 files and do not delete them.
- `session.max_sessions` pruning no longer removes archived or running sessions.

## [0.9.0] — 2026-12-15

### Added

- **Intelligent Provider Router (`internal/router/`).** Deterministic, explainable,
  locally computed provider selection kept strictly separate from model and
  thinking-effort routing (`internal/modelroute/`):
  - **Hard eligibility checks:** evaluates enabled config, CLI installation,
    verified authentication (`UNKNOWN` auth is never treated as confirmed
    availability), detected provider-neutral `CapabilityProfile` (headless
    `stream-json`, required permission mode, native resume, `--model`,
    `--effort`, and configured `require_capabilities`), session ownership, and
    verified provider-level quota exhaustion.
  - **Configurable task-aware scoring:** supports strategies `intelligent`
    (default), `priority`, and `default` (v0.8 compatibility), with opt-in
    `[router.provider_selection.task_preferences]` per task type (`question`,
    `bugfix`, `feature`, `refactor`, `architecture`, `review`, `test`, `docs`),
    task profile (`simple`, `normal`, `complex`, `critical`, `extreme`), or
    `security`, plus deterministic `priority` tie-breaking. No hardcoded vendor
    superiority claims.
  - **Local historical performance awareness:** optional, strictly local
    reliability signals aggregated from `.rorch/metrics.jsonl` (v4 adds
    `task_type` and `error_category`, backward compatible with v1–v3) and
    `.rorch/outcomes.jsonl` (verification outcomes). Bounded adjustments apply
    only when observations meet `min_observations` (default `5`); insufficient
    history is explained transparently.
  - **Decision transparency (`[RO PROVIDER ROUTER]`):** structured
    `ProviderDecisionReport` included in `RunReport` (`--json`), `--dry-run`,
    verbose run summaries, and interactive stage output alongside `[RO ROUTER]`.
- **Global `--agent` override:** `RO --agent claude|antigravity "<task>"` now
  works directly as a global flag as well as on `run`, `review`, and `plan`.
- **Classified failure taxonomy & safer failover:** distinguishes
  `provider_unavailable`, `auth_failure`, `temporary_error`,
  `rate_limit_or_quota`, `execution_failure`, `verification_failure`, and
  `canceled`. Automatic failover runs only on availability/temporary/rate-limit
  errors in auto mode, never on auth/execution/verification failures or resumed
  sessions, never when workspace cleanliness cannot be proven, picks the
  highest-ranked eligible alternative, and never retries indefinitely.
- **Capability-aware cross-provider review:** `router.SelectReviewer` verifies
  read-only capability and auth across `RO run` cross-review, `RO review`,
  `/review --cross`, and `RO plan --critique`, preferring a different eligible
  provider and explaining any fallback or rejection.
- **Session provider affinity:** resuming via `--session <id>` resolves session
  ownership before provider routing and locks to the owning provider even when
  task preferences favor another provider; conflicting `--agent` is rejected.

### Changed

- `router.Availability.Usable()` now requires confirmed `AUTHENTICATED` state
  and detected headless capabilities; unknown auth or capability states are no
  longer treated as confirmed availability.
- `/provider` in interactive mode now displays reported quota state and the
  active provider routing strategy; `/provider auto` properly overrides a
  configured non-auto `general.routing_mode`, and `routing_mode = "manual"` is
  honored in the REPL without silently choosing a provider.
- v0.8 configuration files continue to load unchanged without migration.

## [0.8.0] — 2026-12-15

### Added

- **Accounts.** `RO accounts` registers several Claude Code accounts, each
  with its own private `CLAUDE_CONFIG_DIR` profile (`0700`,
  symlink-protected) and Claude Code's own sign-in. Select one with
  `--account <id>`, `RO accounts use` or `/account use`. Auth states include
  `AUTHENTICATED`, `UNAUTHENTICATED`, `EXPIRED`, `NOT ISOLATED`,
  `NOT INSTALLED` and `UNKNOWN`. ROrchestrator stores no credentials and
  never reads or moves tokens or keyring entries.
- **Account-aware conversations.** A conversation's identity is provider +
  account + native session. It is never resumed with another account or
  provider. v0.7 sessions belong to the native login, and sessions of a
  removed account are kept as orphaned. A running conversation never
  switches account, and accounts are never rotated to get around limits.
- **Antigravity single native account.** Antigravity has exactly one
  profile (`default`), managed by agy itself. ROrchestrator checks
  `agy login --status` and never runs `agy login` or `agy logout`; when you
  are signed out it asks you to run `agy login` yourself. Multi-account
  Antigravity configuration is rejected.
- **Quota.** `RO quota`, `/quota` and `/usage` show quota as reported by the
  CLIs: `agy usage --json` (agy 1.5.22+) per quota group, and the rate-limit
  events Claude Code emits during runs. Levels are `AVAILABLE`, `LOW`,
  `EXHAUSTED`, `UNKNOWN`, `UNSUPPORTED` and `STALE`. Unknown values are
  shown as N/A, never as zero.
- **Model and thinking-effort router.** Local rule-based classification picks
  a task profile (simple → low effort, ... architecture → xhigh). Models come
  only from `agy models` for the signed-in account (cached; changes are
  reported) or from your pins. A model whose reported quota is exhausted is
  skipped. Effort is sent only when the CLI documents `--effort` and is
  lowered to the nearest supported level. A resumed conversation keeps its
  model. Each decision is shown as `[RO ROUTER]`. New: `RO models`,
  `RO run --model/--effort/--routing`, `/model auto|manual|list`, `/effort`
  and `/routing`.
- **Interactive mode.** A status line (provider · accounts · model ·
  effort · routing · quota · branch); an `RO` response block with Markdown,
  code fences and diffs that stay legible without color; an activity
  indicator; a slash-command menu; Ctrl+R history search; Ctrl+G external
  editor; Esc to discard input; and account ID completion.
- **Statistics per account:** `RO stats --accounts | --account | --provider | --quota`.
- **Configuration:** `[accounts]` (user config only), `[accounts.quota]`,
  `[accounts.session]`, `[router]`, `[repl] show_chat_header /
  show_status_bar`, and `providers.*.model_discovery / quota_aware_routing`.
  v0.7 configurations load unchanged.
- Docs: `docs/accounts.md`, `docs/quota.md`, `docs/router.md`, `docs/commands.md`.

### Changed

- The default routing mode `auto` passes `--effort` to CLIs that document it
  (for example `--effort low` for a simple question). Set
  `[router] mode = "manual"` to keep v0.7 behavior.
- Interactive conversations are tracked per provider *and* account.

### Known limitations

- The `agy usage --json` and `agy models` output formats could not be
  verified against a live CLI. Their parsers accept only recognized fields
  and report anything else as unknown.

## [0.7.0] — 2026-12-15

### Added

- **Lua / Luau (Roblox) support.** `.luau` files are indexed with symbol
  extraction (functions, `Module:Method`, `export type`, `require`), and
  `selene` / `stylua --check` run on changed files when the project
  configures them. Neither tool is required.
- **DONE status.** A task whose files have no tests or linters now ends as
  `DONE` with a plain reason ("not checked: no tests or linters found for
  these files") instead of `UNVERIFIED`. Failing checks end as `FAILED`.
- **CI:** `staticcheck` and `govulncheck` run in the Lint job.
- `CHANGELOG.md`.

### Fixed — safety

- **Undo and checkpoint restore never touch files they did not back up.**
  Files skipped at checkpoint time (too large, unreadable, symlinks, special
  files) are left as they are on restore and listed, instead of being
  deleted or reset to `HEAD`. A symlink is replaced, never written through.
- **Project config trust.** An untrusted `.rorch/config.toml` could change
  restricted settings by using different letter case or by nesting them;
  `permissions.claude_disallowed_tools` and `quality.command_timeout` were
  not restricted at all. Changes to restricted settings from an untrusted
  file are now reverted with a warning. A project that configures only part
  of a provider keeps the remaining defaults.
- **Git commands ignore repository-configured programs.** `core.fsmonitor`,
  `diff.*.textconv` and hooks from a repository's own config are no longer
  run by ROrchestrator's git calls.
- **Command policy bypasses closed.** Wrappers such as `env`, `xargs`,
  `nohup`, `timeout` and `busybox`, `find -delete/-exec`, `git -c …`, and
  Windows-style paths or `.exe` suffixes could hide a blocked command.
- **Background processes from checks.** A verification command that started
  a background process (a watcher or dev server) made the check hang until
  its timeout and left the process running. Checks now finish when the
  command exits, and leftovers in its process group are stopped.
- **Secrets in review diffs.** An untracked symlink to a secret file
  (`notes.txt -> .env`) put the secret in the diff sent to the reviewer.
  Redaction now also covers PGP private key blocks, URL passwords containing
  `/`, `*_PASS` keys, Stripe keys and webhook secrets, and quoted values with
  spaces.

### Fixed — Arena (`compete`)

- An interrupted arena no longer goes on to apply the winner and exit 0.
- `--apply best` / `/apply best` applies only a winner whose checks passed
  (or that had nothing to check). Naming the candidate still applies it.
- `/apply` refuses to overwrite files edited in the project after the arena
  started.
- Renamed files no longer leave the old path behind when applied, and
  symlinks are copied as links.

### Fixed — runs

- Resuming a session that ran in an isolated worktree continues in that
  worktree. It used to create a second one and report "no changes".
- After an automatic failover, a review by the same provider that wrote the
  changes is labelled as such.
- A repository with no commits that uses SHA-256 objects can be diffed.

## [0.6.0] — 2026-12-15

- **Verification for Java/Kotlin, .NET and Ruby.** Gradle (preferred over
  Maven when both exist), Maven, `dotnet build/format/test` and
  `bundle exec rubocop/rspec/rake test` are detected and run only when the
  changed files can affect that ecosystem. Wrappers (`./gradlew`, `./mvnw`)
  are preferred over global tools.
- Version strings and install examples brought in line with the releases.

## [0.5.0] — 2026-12-15

- Dual-Agent Arena (`compete`): the same task in parallel isolated
  worktrees, scored by the project's own checks.
- Plan + Critique mode, unified project rules, checkpoints and `/undo`.
- Rate-limit-resilient self-update; CI checkout for SHA-256 repositories.

## [0.4.0] — 2026-12-14

- CLI ergonomics, REPL power commands and `@file` completion.
- Automatic failover between providers on availability errors.
- Self-update.

## [0.3.0] — 2026-12-14

- Interactive `RO` terminal mode with REPL and session continuity.
- Cross-platform installers and release workflow.

## [0.2.0] — 2026-12-14

- Cache Intelligence Engine: content-addressed local cache, session
  deduplication and usage analytics.

## [0.1.0] — 2026-12-14

- First release: CLI orchestrator for Claude Code and Antigravity with
  routing, context packing, verification and cross-agent review.
