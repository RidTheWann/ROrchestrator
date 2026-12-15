# Command reference (v0.8 / v0.9 additions)

The full command list is printed by `RO help`, and each command has `--help`.
This page covers the commands and options added in v0.8 and v0.9. Every command that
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

Global flags:
- `RO --agent claude|antigravity "<task>"` (explicit provider override; also `RO run --agent ...`)
- `RO --account <id> "<task>"` (also `RO run --account <id>`)

See [accounts.md](accounts.md).

## Quota — `RO quota`

`RO quota [--all] [--provider claude|antigravity] [--refresh|--cached] [--json]`

See [quota.md](quota.md).

## Models — `RO models`

`RO models [--provider claude|antigravity] [--refresh|--cached] [--json]`

For each provider, shows whether `--model` and `--effort` are supported, the
documented effort levels, and the configured model. For Antigravity it also
shows the model list from `agy models`, with tier, reported effort levels,
last-checked time, and added or removed models.

## Run options

| Option | Description |
|---|---|
| `--agent NAME` | Force provider (`claude` or `antigravity`); works globally (`RO --agent claude "<task>"`) or on `run`/`review`/`plan` |
| `--model ID` | Model for this run (needs `--agent` or `--account` so the provider is known). Checked against the cached Antigravity model list when one exists |
| `--effort LEVEL` | `low` · `medium` · `high` · `xhigh` · `max`. Lowered to the nearest supported level when needed |
| `--routing MODE` | `manual` · `auto` · `model-auto` · `effort-auto` for this run |
| `--account ID` | Run with a registered account |

`--dry-run` (and `-v`/`--verbose`) shows both the `[RO PROVIDER ROUTER]` provider decision report (eligibility, scores, reasons, alternatives, decision sources) and the `[RO ROUTER]` model/effort decision without calling a provider on `--dry-run`.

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

A status line above the composer shows provider, accounts, model, effort,
routing, reported quota (`Quota: N/A` when unknown) and git branch
(`repl.show_status_bar`, `accounts.quota.show_status_bar`). The startup
header can be turned off with `repl.show_chat_header = false`. Agent responses
appear as an `RO` block with Markdown headings, bullets, fenced code (with a
gutter and language label) and diffs (keeping their `+`/`-` markers, so color is
never the only signal). Piped input, CI and `TERM=dumb` get plain text with no
escape codes.
