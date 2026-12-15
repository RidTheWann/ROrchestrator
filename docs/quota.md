# Quota sources

`RO quota`, `/quota` and `/usage` show plan quota **only as the native CLIs
report it**. ROrchestrator never estimates a subscription percentage from
token counts, never invents a cost or a reset time, and never shows an
unknown value as zero. Unknown values are shown as `N/A`.

```sh
RO quota                       # all enabled accounts
RO quota --provider antigravity --refresh
RO quota --cached --json
```

## Antigravity: `agy usage --json`

- Requires agy **1.5.22 or later**. ROrchestrator first reads `agy --version`
  and the CLI's command list. An older CLI, or one without `usage`, is
  reported as `UNSUPPORTED` and the command is not run.
- Not available when agy is signed in with a Gemini API key. ROrchestrator
  never substitutes Gemini API-key or Google Cloud billing for a subscription.
- Per quota group, ROrchestrator shows the model group, remaining quota and reset time when the CLI
  reports them, plus the time of the last check.
- The parser accepts only fields it recognizes (remaining or used fraction or
  percentage, reset time, group and model names). Output it cannot interpret is
  reported as an error (`UNKNOWN`) and nothing is guessed. **The exact JSON
  schema of `agy usage --json` could not be verified against a live CLI while
  this version was built**, so the test fixture is representative only. If
  your agy prints a different structure, please open an issue with the
  output (remove anything personal).
- Results are cached in `<state dir>/quota.json` and refreshed after
  `accounts.quota.refresh_interval` (default 5 minutes). Older values are marked `STALE`.
- A command that runs too long is stopped and reported. Errors are never hidden.

## Claude Code: rate-limit events

Claude Code has no documented command that prints plan usage. During runs it
emits `rate_limit_event` messages (`status`, `resetsAt`, `rateLimitType`,
`utilization`). ROrchestrator records those per account (five-hour and weekly
windows, when reported). Without such an event, Claude quota is shown as
`N/A` with a link to <https://claude.ai/settings/usage>. ROrchestrator does not
call private web endpoints or read browser sessions.

## Levels

| Level | Meaning |
|---|---|
| `AVAILABLE` | Reported remaining quota above 20% |
| `LOW` | Reported remaining quota at or below 20% |
| `EXHAUSTED` | Reported remaining quota 0%, or the CLI reported the limit as reached |
| `UNKNOWN` | Not reported, or output that could not be interpreted |
| `UNSUPPORTED` | The installed CLI (or its sign-in method) cannot report quota |
| `STALE` | The cached value is older than the refresh interval |

## Where quota is used

- The status line in interactive mode (`Quota: N/A` when unknown).
- The model router (see [router.md](router.md)) skips a model whose quota
  group was *reported* as exhausted, and stops with a clear message when no
  listed model is left. It never switches accounts to get around a limit.
- `accounts.auto_selection` (off by default) lets a new conversation skip an
  account whose quota was verified as exhausted.
- When an account or provider runs low, nothing moves automatically. You can
  continue the work elsewhere with an explicit
  `RO sessions transfer <id> --to <provider> [--account <id>]`
  ([context-transfer.md](context-transfer.md)). This is a user action, never an
  automatic rotation around limits.
