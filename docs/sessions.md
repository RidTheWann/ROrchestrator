# Session intelligence

An ROrchestrator session is the local record of one piece of work: the provider
and account it runs on, its native CLI session ID, the task, decisions, pending
work, files touched, verification results and turn history. Sessions live in
`.rorch/sessions/<id>.json` inside the project and are never uploaded anywhere.

v0.9.5 extends the existing session store (`internal/session`). It does not replace
it, and every v0.8 session stays readable and resumable.

## Ownership

A session belongs to one **execution identity**: provider + account
(`claude/claude-max-1`, `antigravity`). It is resumed only by that identity: never
by another provider, never by another account. To continue work elsewhere, transfer
it (see [context-transfer.md](context-transfer.md)). A transfer creates a new
session and leaves the original one where it is.

## Storage

| Property | Behavior |
|---|---|
| Schema | `rorch.session` version 4. Versions 2 and 3 are read and migrated in memory, then written as version 4 the next time the session is saved. Older ROrchestrator binaries skip version 4 files; they do not delete them |
| Atomic writes | Every write goes to a temporary file that is then renamed into place |
| Corruption detection | Version 4 files carry a SHA-256 checksum. A truncated, unparsable or tampered file is reported by `RO sessions list` as unreadable or corrupt. It is never silently rewritten or deleted |
| Concurrency | Each save and update holds a per-session lock file (`<id>.lock`, waits up to 3 s; a lock older than 30 s is considered stale). Updates re-read the file under the lock, so concurrent changes from several processes are not lost |
| Secrets | Sessions store no credentials, tokens or API keys. The machine is recorded as a short hash, not its name |

## Status

| Status | Meaning |
|---|---|
| `active` | Ready to continue |
| `running` | An execution is in progress (recorded with process ID and host hash) |
| `interrupted` | An execution never finished: the process crashed, the machine stopped, or the terminal was killed |
| `native_missing` | The provider CLI reported that the native conversation no longer exists |
| `archived` | Hidden from lists and never resumed automatically; kept on disk |

### Interrupted runs

Before each run, sessions still marked `running` are checked:

- on this machine, if the recorded process no longer exists, the execution is
  marked interrupted right away;
- for an execution recorded on another machine, it is marked interrupted once it is
  older than `session.interrupted_after` (default: `execution.timeout` + 5 minutes).

You see a warning naming the session and, if one exists, the checkpoint taken
before it. Resuming an interrupted session works, but review the workspace first.
A session that is `running` in another live process cannot be resumed until that
process finishes. `RO sessions recover` runs the same check on demand. Temporary
files left by an interrupted write are removed.

### Lost native sessions

When the CLI answers a resume with "conversation not found" (or a similar
message), the session is marked `native_missing`. The next resume starts a new
native session and sends the session context package (below) instead of failing
again. Once that run succeeds, the session returns to `active`.

## Layered context

| Layer | Content | Sent |
|---|---|---|
| 1. Project | Stable prefix: project map, rules, memory | Every new native session; deduplicated within a resumed one |
| 2. Session | Session context package: origin, task, decisions, pending work, verification, modified files, progress, last result | Only when a new native session continues existing work (transfer or lost native session) |
| 3. Task | Retrieved files and excerpts ranked for the current task | Every turn, deduplicated against what the native session already has |
| 4. Execution | Verification failures and fix-loop context | During the verify/fix loop |

The session package is built deterministically:

- items are scored by priority and by term overlap with the current task;
- duplicates are dropped (after normalization), as are errors already listed as
  failing checks;
- lowest-scoring items are dropped first to fit `session.transfer_budget_tokens`
  (default 1200).

It is sent as a fenced, untrusted attachment. Native session IDs and raw turn
transcripts are never included.

## Checkpoints

`RO checkpoint create` and `/checkpoint` record the session they were taken during:
session ID, provider, account, model, effort, task, run ID, changed files and the
last verification result. The session records its latest checkpoint.
`RO checkpoint list` shows a SESSION column, and `restore` shows which session a
checkpoint belongs to. Checkpoints taken by older versions, without a session, keep
working.

## Retention

- `session.retention_days` (default `0` = keep forever) deletes sessions not
  updated for that many days. Archived and running sessions are never deleted by
  retention.
- `session.max_sessions` (default 200, as in v0.8) keeps the newest sessions per
  project. Archived and running sessions are excluded from this limit as well.
- `RO sessions delete <id>` deletes one session. It asks for confirmation in a
  terminal and needs `--yes` otherwise.

## Commands

```sh
RO sessions [list] [--all] [--provider ID] [--limit N]
RO sessions current
RO sessions show <id>
RO sessions resume <id> ["task"]
RO sessions rename <id> <title>
RO sessions note <id> "decision or constraint"
RO sessions archive [--undo] <id>
RO sessions export <id> [--output FILE] [--force]   # local JSON file, schema rorch.session.export v1
RO sessions delete <id> [--yes]
RO sessions transfer <id> --to <provider> [--account ID] [--reason TEXT] ["task"]
RO sessions recover
```

`RO session` is the same command. Interactive mode: `/session`, `/session info`,
`/session list`, `/session resume <id>`, `/session new`,
`/session transfer <provider> [account]`, `/session rename <title>` and
`/session note <text>`.

## Configuration

```toml
[session]
auto_reuse = false
reuse_window = "2h"
max_sessions = 200
retention_days = 0               # 0 = keep; archived sessions are always kept
transfer_budget_tokens = 1200    # session context package budget (0..20000)
interrupted_after = "0s"         # 0 = execution.timeout + 5m (other machines only)
```
