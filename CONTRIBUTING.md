# Contributing to ROrchestrator

Thanks for your interest in improving ROrchestrator. Bug reports, fixes,
documentation, and validation reports from users of either provider CLI are
all welcome.

## Ground rules

These are project invariants. A pull request that breaks one will not be
merged:

1. **Never handle provider credentials.**
   - Do not read, copy, parse, intercept or store tokens, cookies or
     credential files belonging to Claude Code, Antigravity or any other
     tool.
   - Authentication status must come from a CLI's documented status command.
2. **No subscription bypass, proxying or credential sharing** of any kind.
3. **No telemetry.** ROrchestrator itself must make no network calls.
4. **Secrets never reach agent context or logs.** New code paths that send
   content to a provider or write it to disk must go through the existing
   secret-path exclusion (`security.IsSecretPath`) and redaction
   (`security.Redact`).
5. **No shell strings.**
   - Run subprocesses with `internal/procexec`, using an argument vector, a
     timeout and a cancellable context.
   - Never use `sh -c` with interpolated input.
6. **Safe defaults.** Do not widen default agent permissions. Never add
   flags that skip permission checks unless the user has explicitly
   confirmed them.
7. **Honest metrics.**
   - Keep usage reported by a provider separate from local estimates.
   - Do not add claimed savings percentages.
   - Do not add optimizations that hide output while adding model calls.
8. **Honest verification.**
   - Do not report success unless checks actually ran and passed.
   - Integrations tested only with the fake CLIs must be described that way.

## Development setup

```sh
git clone https://github.com/RidTheWann/ROrchestrator.git
cd ROrchestrator
go build ./...
go test ./...
```

Requirements: Go 1.22 or newer, and git. The test suite also uses the Go
toolchain to verify generated projects. No provider CLI, account or network
access is needed: tests use the fake `claude` and `agy` executables in
`internal/provider/providertest`.

Before you open a pull request, run `make check`, which runs the same
checks as CI (gofmt, `go vet`, pinned staticcheck and govulncheck, and the
tests with the race detector), or by hand:

```sh
gofmt -l .        # must print nothing
go vet ./...
go run honnef.co/go/tools/cmd/staticcheck@v0.8.2 ./...
go run golang.org/x/vuln/cmd/govulncheck@v1.11.0 ./...
go test -race -count=1 ./...
# cross-platform build checks
GOOS=windows go build ./... && GOOS=darwin go build ./...
```

CI also runs the tests natively on Windows for every pull request, and on
macOS for pull requests that touch platform-specific code.

## Code guidelines

- Prefer the standard library. Add a dependency only when there is a strong
  reason. It must have a permissive license, and you must add it to
  `THIRD-PARTY-LICENSES.md` and `NOTICE`.
- Keep packages focused. Provider-specific behaviour belongs in
  `internal/provider/<name>`, and the orchestrator talks only to the
  `provider.Provider` interface.
- Detect provider capabilities from the CLI (`--help`, documented commands)
  rather than assuming them, and degrade gracefully when a flag is missing.
- Persisted state uses versioned JSON envelopes written with
  `fsutil.WriteVersionedJSON` (atomic, `0600`).
- User-facing errors should say what to do next.
- New behaviour needs tests. Provider behaviour is tested by extending the
  fake CLIs, never by calling a real provider in tests.

## Adding or updating a provider adapter

1. Implement `provider.Provider` in `internal/provider/<name>`.
2. Parse the CLI's structured output (JSON stream) into `provider.Event`
   values. Map usage only from fields the CLI actually reports, and set
   `Usage.Reported`.
3. Map permission policies conservatively, and document the mapping in the
   README.
4. Add a fake to `providertest` that reproduces the real stream format,
   including error and auth-failure cases.
5. State clearly in the pull request whether you also tested against the real
   CLI, and which version.

## Validation reports

If you use Antigravity, a report of `rorch doctor` and a real
`rorch run --agent antigravity` would help a great deal, because that adapter
has only been tested against a mock so far. Redact anything private,
including account details, paths and code.

## Commit messages and pull requests

- Use a short imperative summary line. Explain the *why* in the body.
- Keep pull requests focused. Describe the user-visible change and how you
  tested it.

## License

By contributing, you agree that your contributions are licensed under the
Apache License, Version 2.0, the same as the project.
