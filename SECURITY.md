# Security policy

## Supported versions

Security fixes go into the latest release and the `main` branch. Only the
latest 1.x release is supported; please upgrade (`RO update`, or re-run the
installer) before reporting a problem in an older version.

## Reporting a vulnerability

**Please do not open a public issue for security problems.**

Report vulnerabilities privately through GitHub's
[private vulnerability reporting](https://github.com/RidTheWann/ROrchestrator/security/advisories/new)
("Report a vulnerability" on the repository's Security tab). Please include:

- the affected version or commit (`rorch version`);
- your operating system and the versions of the provider CLIs involved;
- steps to reproduce, with a minimal repository if possible;
- the impact you observed or expect.

Do not include real credentials, tokens or private repository contents in a
report. Redact them, or use throwaway values.

We aim to acknowledge reports within 7 days. We will keep you informed while
we work on a fix, and credit you in the release notes unless you prefer not to
be named.

## Scope

The following are in scope:

- Secret material reaching agent prompts, logs or `.rorch/` state despite the
  exclusion and redaction rules.
- Bypasses of the permission model. This includes agent runs with broader
  permissions than configured, `full` permission without confirmation, an
  untrusted project config changing restricted keys, or `extra_args`
  smuggling forbidden flags.
- Command-policy bypasses that let verification run shells or destructive
  commands.
- Prompt-injection paths where repository content escapes the untrusted-data
  fence in a way that changes ROrchestrator's own behaviour.
- Path traversal, symlink escapes or unsafe file permissions in state files.
- Any network transmission by ROrchestrator itself. It has no telemetry and
  should make no network calls of its own.

The following are out of scope:

- Vulnerabilities in Claude Code, Antigravity or other third-party tools.
  Report those to their vendors.
- An AI agent doing something you explicitly allowed with `--permission full`.
- Prompt injection that only affects the content of an agent's answer, when
  ROrchestrator's fencing and warnings worked as documented. No tool can
  fully prevent a model from being influenced by the text it reads; please
  still report notable cases.

## Security design summary

- ROrchestrator never reads, stores, proxies or shares provider credentials.
  Authentication is entirely handled by the official CLIs.
- Secret files are excluded from indexing and prompts, and secret-like values
  are redacted.
- Repository content is sent as fenced, untrusted data. Suspected injection is
  flagged.
- Subprocesses run without a shell, with timeouts and process-group
  termination.
- Unrestricted agent permissions are never enabled by default and always need
  explicit confirmation.
- No telemetry. All data stays in local files with `0600` permissions.

See the [Security section of the README](README.md#security) for details.
