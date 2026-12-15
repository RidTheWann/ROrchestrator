# Command reference (v0.8 / v0.9 / v0.9.5 / v1.0 additions)

The full command list is printed by `RO help`, and each command has `--help`.
This page covers the commands and options added in v0.8, v0.9, v0.9.5 and v1.0. Every command that
prints data accepts `--json`.

## Accounts — `RO accounts`

| Command | Description |
|---|---|
| `RO accounts [list]` | Registered accounts, defaults, last known auth state, and the Antigravity native-profile panel |
| `RO accounts add claude [<id>] [--plan L] [--name N] [--model M] [--native] [--no-login] [--yes]` | Register a Claude account with its own profile (or Claude Code's global login with `--native`) |
| `RO accounts add antigravity` | Register agy's own login as profile `default` (the only allowed profile) |
| `RO accounts login <id>` | Claude: run Claude Code's sign-in inside the account's profile. Antigravity: check status and ask you to run `agy login` yourself |
| `RO accounts status [<id>]` | Verify authentication now with the native CLIs |
| `RO accounts use <id>` | Use this account for new conversations of its provider |
| `RO accounts default <id>` | Make it the provider's default account |
| `RO accounts enable\|disable <id>` | Enable or disable an account |
| `RO accounts rename <id> <name>` · `plan <id> <label>` · `model <id> <model\|->` | Edit metadata |
| `RO accounts remove <id> [--delete-profile] [--yes]` | Unregister an account (its sessions become orphaned) |
| `RO accounts doctor` | Check profiles, permissions and CLI support |
| `RO accounts sync-agy [--dry-run] [--yes]` | Add the MCP servers, plugins and skills of your personal Claude Code setup that agy lacks to agy's own configuration, after showing the plan |

Global flags:
- `RO --agent claude|antigravity "<task>"` (explicit provider override; also `RO run --agent ...`)
- `RO --account <id> "<task>"` (also `RO run --account <id>`)
- `RO run --browser "<task>"` (Claude in Chrome for this run; see `[computer] browser`)
- `RO run --permission auto|manual|read-only|bypass|ultra "<task>"` (`bypass` and `ultra` ask for confirmation, or pass `--yes`)

See [accounts.md](accounts.md).

## Quota — `RO quota`

`RO quota [--all] [--provider claude|antigravity] [--refresh|--cached] [--json]`

See [quota.md](quota.md).

## Models — `RO models`

`RO models [--provider ID] [--refresh|--cached] [--capabilities] [--details MODEL] [--json]`

For each provider, shows whether `--model` and `--effort` are supported, the
documented effort levels, and the configured model. For Antigravity it also
shows the model list from `agy models`, with tier, reported effort levels,
last-checked time, and added or removed models. For Claude Code, which has no
model list command, it shows the model names quoted in `claude --help`
(unverified) and models that completed local runs.

| Option | Description |
|---|---|
| `--provider ID` | Only one provider (unknown IDs are rejected) |
| `--refresh` (or `RO models refresh`) | Run the model list command now |
| `--cached` | Show the cache only |
| `--capabilities` | Capability columns R/C/T/S/V (reasoning, coding, tool calling, streaming, vision): `+` supported, `-` unsupported, `?` unknown |
| `--details MODEL` | Every known field of one model, its sources, and the list of unknown fields |
| `--json` | v0.8 keys plus `model_selection`, `capability_snapshot`, `observed_models`, `identity` |

See [models.md](models.md).

## Sessions — `RO sessions`

`RO session` and `RO sessions` are the same command.

| Command | Description |
|---|---|
| `RO sessions [list] [--all] [--provider ID] [--limit N]` | Sessions, newest first, with status and title. `--all` includes archived ones. Corrupt or unreadable files are reported |
| `RO sessions current` | The latest session of this project |
| `RO sessions show <id>` | Metadata, routing, last execution, decisions, pending work, provider changes, turns |
| `RO sessions resume <id> ["task"]` | Continue on the session's own provider and account |
| `RO sessions rename <id> <title>` | Set a title |
| `RO sessions note <id> "<text>"` | Record a decision or constraint (sent with transfers) |
| `RO sessions archive [--undo] <id>` | Hide a session; kept on disk and never resumed automatically |
| `RO sessions export <id> [--output FILE] [--force]` | Write the session as JSON to a local file (never overwrites without `--force`) |
| `RO sessions delete <id> [--yes]` | Delete a session; asks in a terminal, needs `--yes` otherwise |
| `RO sessions transfer <id> --to <provider> [--account ID] [--reason TEXT] ["task"]` | Continue the work on another provider or account through a context package |
| `RO sessions recover` | Mark executions that never finished as interrupted |

See [sessions.md](sessions.md) and [context-transfer.md](context-transfer.md).

## Dual-Agent Arena — `RO compete` (copy isolation since v0.9.5)

`RO compete [--apply best|claude|antigravity] [--no-verify] [--isolation auto|worktree|copy] [--copy] "<task>"`

Both providers solve the same task in parallel, each in its own isolated
directory, and are scored by the project's own checks.

| Isolation | When | How |
|---|---|---|
| `worktree` | Git repository with at least one commit and a clean working tree | One git worktree and `rorch/*` branch per agent |
| `copy` | No git needed (local games, prototypes, any folder); also works with uncommitted changes | A private copy of the project folder per agent, in the user state directory (outside the project, so git commands an agent runs cannot reach your repository) |
| `auto` *(default, `arena.isolation`)* | | `worktree` in a git repository with a commit, otherwise `copy` |

Copy mode details:

- Changes are found by comparing SHA-256 content snapshots, and diffs are
  produced without git.
- `.git`, `.rorch`, dependency and cache folders (`node_modules`, `.venv`,
  `__pycache__`, ...) and secret files (`.env`, keys) are not copied.
- Symbolic links are copied as links. Links pointing outside the project are
  skipped and reported.
- Each copy is limited to `arena.copy_max_mb` (default 2048 MiB).
- Applying a candidate refuses files you edited after the arena started.
  Before applying, the project files it replaces are saved to
  `<state dir>/arena/<arena-id>-backup`, so `/undo` works without git.
- Sandboxes are removed after the arena (or after `/apply`). Leftovers older
  than seven days are removed by the next arena.

Interactive: `/compete [--copy|--worktree] <task>`, then `/apply best|claude|antigravity`, `/undo`.

## Providers and adapters

`RO providers --adapters` lists the registered adapters and the optional adapter
interfaces each implements. See [adapters.md](adapters.md).

## Run options

| Option | Description |
|---|---|
| `--agent NAME` | Force provider (`claude` or `antigravity`); works globally (`RO --agent claude "<task>"`) or on `run`/`review`/`plan` |
| `--model ID` | Model for this run (needs `--agent` or `--account` so the provider is known). Checked against the cached Antigravity model list when one exists |
| `--effort LEVEL` | `low` · `medium` · `high` · `xhigh` · `max`. Lowered to the nearest supported level when needed |
| `--routing MODE` | `manual` · `auto` · `model-auto` · `effort-auto` for this run |
| `--account ID` | Run with a registered account |

`--dry-run` (and `-v`/`--verbose`) shows both the `[RO PROVIDER ROUTER]` provider decision report (eligibility, scores, reasons, alternatives, decision sources) and the `[RO ROUTER]` model/effort decision without calling a provider on `--dry-run`.

## Command names (v1.0)

Commands are lower case. `RO Doctor` on its own (a command name in another
letter case, optionally followed by flags) is not sent to a provider as a
coding task: it stops with exit code `2` and the message
``error: commands are lower case: did you mean `RO doctor`?``. Anything with more
words (`RO "Doctor the flaky test"`) is a task as before, and
`RO run Doctor` still runs the single word as a task. No fuzzy matching is
done: `RO halo` is a task.

In interactive mode a lone command word without its slash (`exit`, `Exit`,
`doctor`, `undo`, ...) prints `Did you mean /exit?` and runs nothing. Slash
commands themselves accept any letter case (`/Doctor`).

## Time breakdown (v1.0)

After a task, `RO run` shows `Time spent` and interactive mode shows `Time:`:

| Phase | What it covers |
|---|---|
| `index` | Updating the local project index |
| `providers` | Waiting for provider detection after the index was ready (detection runs during indexing) |
| `prepare` | Context retrieval, routing and the prompt |
| `agent` | All provider CLI calls (task, failover, fix attempts, review) |
| `other` | Verification commands, change inspection and saving state |

Values are rounded to 0.1 s. `--json` has the same values in `timings`
(nanoseconds), and each invocation has its own `duration`.

## Statistics

`RO stats --accounts | --account ID | --provider P | --quota` breaks usage down
per account (`--account native` = the native login without an account) and
shows cached quota next to it. Token counts are the CLIs' reported usage;
no subscription percentage or cost is derived from them.

## Interactive commands (`RO`)

| Command | Description |
|---|---|
| `/provider` | Show providers, status, auth, reported quota, model, and active provider routing strategy |
| `/provider auto\|claude\|antigravity` | Switch between Intelligent Auto provider routing and an explicit provider (separate native session histories preserved) |
| `/account` | Accounts used by this interactive session |
| `/account list` · `/accounts` | Registered accounts and the Antigravity panel |
| `/account use <id>` | Use the account for new conversations (the current conversation stays on its account) |
| `/account status [<id>]` | Verify authentication now |
| `/account default <id>` | Change the provider default |
| `/quota` · `/usage` · `/quota refresh` | Quota dashboard |
| `/model auto` · `/model manual` · `/model list` · `/model <name>` · `/model default` | Model routing and overrides |
| `/effort` · `/effort auto` · `/effort <level>` | Thinking effort |
| `/routing [manual\|auto\|model-auto\|effort-auto]` | Routing mode for this interactive session |
| `/computer [on\|off]` | Claude in Chrome for the next tasks: Claude Code can open pages, click, type and read them in your Chrome |
| `!command` | Run a shell command in the project (`sh -c`, or `cmd /C` on Windows); Ctrl+C stops it |
| `/mode [manual\|auto\|read-only\|bypass\|ultra]` | Show or set the permission mode of the next tasks (aliases `/permission`, `/permissions`). `bypass` and `ultra` print a warning; choosing one is the confirmation |
| Shift+Tab | Switch the permission mode of the next tasks: manual → auto → read-only, plus bypass / ultra once chosen with `/mode` (or set as `permissions.policy`) |
| `/models` · `/models refresh` · `/models capabilities` · `/models <model>` | Models, capabilities and details (same data as `RO models`) |
| `/session info` | Session ID, identity, status, routing, last execution, transfer origin |
| `/session transfer <provider> [account]` | Transfer the current session's context to another provider or account |
| `/session rename <title>` · `/session note <text>` | Title the current session or record a decision |

Keys:

| Key | Action |
|---|---|
| Enter | Send the prompt |
| Alt+Enter, Ctrl+J | New line |
| Up / Down | History |
| Ctrl+R | Search history (Ctrl+R again for older matches) |
| Tab | Complete commands, `@file` paths, session and account IDs |
| `/` | Open the command menu below the composer |
| Ctrl+G | Edit the prompt in `$VISUAL` / `$EDITOR` |
| Esc | Discard the current input (cancels a history search) |
| Ctrl+L | Clear the screen |
| Ctrl+C | Cancel the input or the running task |
| Ctrl+D | Exit on an empty line |
| PgUp / PgDn | Scroll back (handled by your terminal) |

In a terminal the input sits in a rounded box. A status line under it shows
provider, accounts, model, effort, routing, reported quota (`Quota: N/A` when
unknown) and git branch (`repl.show_status_bar`,
`accounts.quota.show_status_bar`); the slash menu takes its place while a
command is typed. A sent prompt stays on screen as `> text`. The startup
header can be turned off with `repl.show_chat_header = false`.

Each agent response starts with a header marked per provider, `● claude`
(orange) or `◆ agy` (blue), followed by the account, model and effort of
that run. Tool calls appear as `⏺ Tool(detail)` (`● Tool(detail)` on Windows) and a failed one adds
`⎿ <first line of the error>`. While RO prepares and the agent works, one
`✻ <stage>… · 3s · Ctrl+C to stop` line shows progress; with `--verbose`,
and in piped sessions, each stage prints as `◦ Stage · detail`. Responses
keep Markdown headings, bullets, fenced code (with a gutter and language
label) and diffs (keeping their `+`/`-` markers, so color is never the only
signal). `RO_ASCII=1` (also a non-UTF-8 locale or `TERM=linux`) uses ASCII
marks instead. Piped input, CI and `TERM=dumb` get plain text with no box and
no escape codes.
