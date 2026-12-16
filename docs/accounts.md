# Accounts and authentication

ROrchestrator separates **providers** (the native CLIs: Claude Code and the
Antigravity CLI `agy`) from **accounts** (the identities those CLIs are signed
in with). A conversation's identity is *provider + account + native session ID*.
A conversation is never resumed with another account or another provider.

ROrchestrator stores **no credentials**: no OAuth tokens, refresh tokens,
passwords or API keys. It never reads, copies, moves or injects them, and it never
touches the operating-system keyring (Windows Credential Manager, macOS
Keychain, Linux Secret Service). Every sign-in uses the provider CLI's own login.

## Support matrix

| | Claude Code | Antigravity (`agy`) |
|---|---|---|
| Multiple accounts | **Yes**: one private `CLAUDE_CONFIG_DIR` per account | **No**: single native account (profile `default`) |
| Account switching | Per conversation (`--account`, `/account use`) | Not supported |
| Sign-in | `RO accounts login <id>` runs `claude auth login` inside the account's profile | Manual only: run `agy login` yourself |
| Auth check | `claude auth status --json` (profile directory confirmed when the CLI reports it) | `agy login --status` |
| Isolation | `config-dir` (credential env variables are removed from the child process) | `native` (agy's own login) |
| Quota | Rate-limit events Claude Code emits during runs | `agy usage --json` (agy 1.5.22+) |

## Claude Code: several accounts

```sh
RO accounts add claude claude-max-1 --plan Max      # creates a private profile and opens Claude Code's sign-in
RO accounts add claude claude-pro-1 --plan Pro --no-login
RO accounts login claude-pro-1                      # sign in later
RO accounts add claude --native                     # register Claude Code's existing global login instead
RO accounts list
RO accounts status                                  # verify every account now with the native CLI
RO --account claude-max-1 "refactor the auth module"
RO accounts use claude-pro-1                        # use this account for NEW conversations
RO accounts default claude-max-1
```

How it works:

- Each account gets a profile directory under the user configuration directory
  (`<config>/accounts/claude/<id>`, mode `0700`, symlinks refused). Claude Code
  is started with `CLAUDE_CONFIG_DIR` pointing there **for that child process
  only**. ROrchestrator never calls `os.Setenv` for account selection.
- `ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN`, `CLAUDE_CODE_OAUTH_TOKEN`,
  `ANTHROPIC_PROFILE` and an inherited `CLAUDE_CONFIG_DIR` are removed from an
  isolated account's environment. Otherwise they would override the profile's own login.
  So are the variables that send Claude Code to another backend or endpoint
  (`CLAUDE_CODE_USE_BEDROCK`, `CLAUDE_CODE_USE_VERTEX`, `CLAUDE_CODE_USE_FOUNDRY`,
  `ANTHROPIC_BASE_URL`, `ANTHROPIC_CUSTOM_HEADERS` and the Bedrock, Vertex AI
  and Foundry base URL and key variables): an isolated account always uses
  its own Anthropic login.
- The account registry (`<config>/accounts/registry.json`) is changed under a
  lock (`registry.json.lock`) and re-read first, so ROrchestrator processes
  running at the same time do not undo each other's changes.
- An account counts as signed in only when `claude auth status --json`
  reports a `claude.ai` login. When the CLI also reports `configDirectory`
  (Claude Code 2.1.268+), ROrchestrator checks that it is the account's own directory.
- Plan labels (`--plan Max`) are informational and never verified.

### What an isolated account inherits

Because an isolated account has its own `CLAUDE_CONFIG_DIR`, Claude Code would
not see what you set up in your personal Claude Code configuration (the one
`claude` uses outside ROrchestrator: `CLAUDE_CONFIG_DIR` if you set it,
otherwise `~/.claude` and `~/.claude.json`). For each run, ROrchestrator
passes it on with Claude Code's per-session flags:

| What | From | Passed with |
|---|---|---|
| MCP servers | user scope (`claude mcp add -s user`), and local scope of this project (`claude mcp add`) in `.claude.json` | `--mcp-config <profile>/ro-inherited/mcp-<hash>.json` |
| Plugins | `plugins/installed_plugins.json`, when enabled for this project (`settings.json`, or the project's `.claude/settings.json` / `.claude/settings.local.json`) | `--plugin-dir <install path>` for each plugin, which brings its MCP servers, skills, commands, agents and hooks |
| Skills, commands, agents | `skills/`, `commands/`, `agents/` | a copy in `<profile>/ro-inherited/personal-plugin-<hash>`, loaded as plugin `personal` (so a skill `hello` is `personal:hello`) |

- The personal configuration is only read, never changed. Project `.mcp.json`
  servers are not involved: Claude Code reads them from the project itself.
- What the account has itself wins: a server or plugin with the same name in
  the account's own profile is not passed on.
- The MCP config is owner-only because server definitions can hold API keys.
  The skills copy is rebuilt only when a source file changed; symbolic links
  (for example a skill linked to a checkout) are followed.
- Both are named after a hash of their content and never changed or deleted
  while a run may use them, so several runs of the same account (in one or
  more RO processes) can use different servers or skills at once. Copies no
  run has used for 48 hours are removed.
- Read-only runs get no MCP servers: their tools could not be used there.
- Hooks and permissions from your personal `settings.json` are **not**
  inherited, and an MCP server that signs in with OAuth must be signed in
  again for the account.
- A headless run cannot ask you to approve a tool, so Claude Code denies MCP
  tools that are not pre-approved. ROrchestrator says which servers that
  affects; allow them in your user config:

  ```toml
  [permissions]
  claude_allowed_tools = ["mcp__blender", "mcp__Roblox_Studio", "mcp__exa"]
  ```

  Tools of a plugin's MCP servers are named `mcp__plugin_<plugin>_<server>__<tool>`.
- Turn any part off under `[accounts.inherit]` (see Configuration).
- Accounts on Claude Code's native login already run with the personal
  configuration, so they inherit nothing.

### Giving agy your Claude Code setup: `RO accounts sync-agy`

Antigravity always runs with its own native configuration, so in ROrchestrator
`agy` already loads the MCP servers, plugins and skills that `agy mcp list` and
`agy plugin list` show. agy has no per-session flag for extra MCP servers or
plugins, so your Claude Code setup cannot be handed to it for one run the way
it is for isolated Claude accounts. Instead, `RO accounts sync-agy` adds what
agy lacks to agy's own configuration, once, with agy's own commands:

| What | agy command |
|---|---|
| Each personal MCP server agy has no server of that name for (user scope, and local scope of the current project) | `agy mcp add [--env K=V]… [--header "K: V"]… [--type http] <name> -- <command> [args…]` |
| Enabled Claude Code plugins agy lacks | `agy plugin import claude` (agy's own importer) |
| Personal skills, commands and agents | `agy plugin import <config>/accounts/antigravity/ro-inherited/personal-plugin` (plugin `personal`) |

```bash
RO accounts sync-agy --dry-run   # show the plan, change nothing
RO accounts sync-agy             # show the plan, ask, then run it (--yes when not on a terminal)
```

- First it runs `agy mcp list` and `agy plugin list --json`; if either fails,
  nothing is changed. A server or plugin agy already has (same name, any
  letter case) is never changed.
- Environment values and headers are passed to `agy mcp add`, which stores
  them in agy's configuration, but are never printed (`***`).
- agy supports stdio and http MCP servers only; `sse` servers are skipped.
- `agy plugin import claude` is agy's own importer: what it imports is up to
  agy, and it may import more than the plugins that are enabled.
- The `[accounts.inherit]` switches apply here too.
- Run it again after you add something to Claude Code. A `personal` plugin agy
  already has is not imported again; to refresh it, uninstall it in agy
  (`agy plugin uninstall personal`) and sync again.

## Antigravity: one native account

The Antigravity CLI manages its own Google sign-in. ROrchestrator supports
exactly one Antigravity profile: ID `default`, provider `antigravity`, runner `native`.

- `RO accounts add antigravity` registers the profile `default`. Any other ID,
  or a second Antigravity profile, is refused. Old registry entries that do
  not follow this rule are ignored with a warning when the registry is loaded.
- ROrchestrator never runs `agy login` or `agy logout` and never opens a
  browser sign-in. When agy is signed out you see
  `Authentication : NOT AUTHENTICATED` and `Action : Run agy login manually`.
- A missing `agy` binary shows `NOT INSTALLED`. A status the CLI cannot
  confirm shows `UNKNOWN`, never `AUTHENTICATED`.
- `accounts.default_antigravity` may only be empty or `"default"`.

### Deliberately not implemented

Multiple Google accounts, account switching, keyring isolation, token backup
or restore, credential injection, and separate OS users, WSL, Docker or VMs used
to combine subscriptions are **not** implemented. The capability flags
(`SupportsMultipleAccounts`, `SupportsAccountSwitching`) are reported as
`false` for Antigravity so a future official mechanism could be adopted
without redesign.

## Auth states

| State | Meaning |
|---|---|
| `AUTHENTICATED` | The CLI reports the account as signed in (for isolated Claude profiles: with its own login) |
| `UNAUTHENTICATED` / `NOT AUTHENTICATED` | The CLI reports no sign-in |
| `EXPIRED` | The CLI reports an expired login |
| `CHECKING` | A check is running |
| `UNAVAILABLE` | The account cannot be used (profile problem, disabled) |
| `NOT ISOLATED` | A credential in the environment would override the account's own login |
| `NOT INSTALLED` | The provider CLI is not on PATH |
| `UNKNOWN` | Never checked, or the CLI's answer could not be interpreted |

## Account selection

For a **new** conversation, the account is chosen in this order: an explicit `--account`,
then the interactive `/account use` selection, then `accounts.default_<provider>`,
then the registry default, then the provider's native login.

With `accounts.auto_selection = true` (off by default), a new conversation may
skip a preferred account that is disabled, verified as signed out, or verified
as out of quota. A running conversation never changes account, and
ROrchestrator never rotates accounts to get around usage limits, rate limits or
subscription restrictions. When a limit is reached, it reports the limit and
leaves the account choice to you.

## Sessions

- v0.7 sessions (no account recorded) belong to the provider's native login.
- Sessions of a removed account are **orphaned**: they are kept, listed, and
  never resumed with another account.
- `RO accounts remove <id>` keeps the profile directory unless you pass
  `--delete-profile`, which also deletes the sign-in stored in it.
- To continue a conversation's work with another account (or provider), transfer
  it explicitly: `RO sessions transfer <id> --to claude --account <other>`. This
  creates a new session for that account and sends a compact context package to a
  new native conversation. The original conversation, its native session ID and
  its account's sign-in are never moved or shared. See
  [context-transfer.md](context-transfer.md).

## Configuration

```toml
[accounts]
enabled = true
default_claude = "claude-max-1"
default_antigravity = "default"   # only "" or "default"
auto_selection = false

[accounts.inherit]                 # isolated Claude accounts and `RO accounts sync-agy`
mcp_servers = true
plugins = true
skills = true                      # skills, commands and agents

[accounts.quota]
enabled = true
refresh_interval = "5m"
show_status_bar = true

[accounts.session]
preserve_account_affinity = true   # cannot be turned off
```

The `[accounts]` section is read **only** from the user configuration. A
project's `.rorch/config.toml` can never change it, trusted or not, and no
account data is ever written inside a project.
