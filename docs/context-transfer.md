# Cross-provider context transfer

A native conversation belongs to the CLI that created it: a Claude Code session ID
means nothing to Antigravity, and one account's conversation must not be continued
by another account. To move work to another provider or account, ROrchestrator
transfers **context**, never the native session.

## What happens

```sh
RO sessions transfer <id> --to antigravity --reason "claude quota low"
RO sessions resume <new-id> "Continue: add the missing tests"
# or in one step:
RO sessions transfer <id> --to antigravity "Continue: add the missing tests"
```

Interactive mode: `/session transfer antigravity` (optionally with an account).

1. **Checks.** The target provider must be registered. The source session must
   belong to this project and must not be running in another process. With
   `--account`, the account must belong to the target provider. The target identity
   must differ from the source's, unless the source's native session was lost.
2. **New session.** A new session is created for the target identity with
   `parent_session_id` pointing to the source. It receives the structured state
   only: task, task class, files touched, outstanding errors, decisions, pending
   work, last verification result, last result summary and a short progress list.
   It receives **no** native session ID, turn transcripts, sent-context hashes or
   model.
3. **Recorded on both sides.** The source records a provider change (from, to,
   reason, time, new session ID). The new session records where it came from.
4. **First run.** The target CLI starts a new native session. Its prompt includes
   the session context package as a fenced attachment labelled "Session context
   from ROrchestrator (continuing earlier work)", alongside the normal project and
   task context. When the run succeeds, the transfer is marked delivered.
5. **Later runs** resume the target's own native session. The package is not sent
   again.

The source session is unchanged and can still be resumed on its own identity.

## The session context package

Built by `session.BuildBrief`, deterministically, within
`session.transfer_budget_tokens` (default 1200):

| Section | Content |
|---|---|
| Origin | Source ROrchestrator session ID, provider and model (never the native session ID) |
| Task | The original task and its classification |
| Decisions | Decisions and constraints recorded on the session (`RO sessions note`) |
| Pending work | Pending items and unresolved errors |
| Verification | Last verification result and failing checks |
| Files modified | Files the earlier work touched (not their contents) |
| Progress | A few recent turn summaries |
| Last result | Short summary of the last result |

Items relevant to the new task rank higher. Duplicates are removed, and the
lowest-ranked items are dropped first when the budget is exceeded. File contents
are never part of the package; the normal retrieval layer decides which files to
send for the new task.

## Automatic failover

When the Provider Router fails over to another provider during a run (see
[router.md](router.md)), the backup provider's session records the provider
change and the reason. Failover never applies to a resumed session.

## Guarantees

- Native session IDs are never sent to another provider or account.
- Credentials are never copied, shared or stored. Each CLI uses its own sign-in.
- The package is assembled locally and sent only to the CLI you are running.
- A transfer never deletes or modifies the source's native conversation.
