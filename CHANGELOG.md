# Changelog

All notable changes to ROrchestrator are listed here. Versions follow
[Semantic Versioning](https://semver.org/); dates are release dates (UTC).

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
