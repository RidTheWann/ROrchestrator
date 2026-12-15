# Adapter development guide

An adapter connects ROrchestrator to one **official native coding CLI**. Adapters
are compiled into the binary. There is no plugin loading at run time: no Go
plugins, no shared libraries, no downloaded executables, no scripts. Adding a
provider means adding Go code to this repository and having it reviewed.

Adapters are instantiated only from `internal/provider/builtin`. The run pipeline,
model router, model listing and session store work through the interfaces
described here. Some code still names the built-in providers:

- account and quota handling, which differ by design (Claude Code
  multi-account profiles, Antigravity's single native login);
- the Provider Router's default `priority` order;
- `--agent` / `/provider` argument validation in the CLI and REPL.

A new adapter therefore runs through `RO run --agent <id>` routing and the model and
session subsystems, but needs those places extended before it gets accounts, quota
or interactive shortcuts.

## Required interface

```go
type Provider interface {
    Name() string                                    // stable ID, e.g. "claude"
    DisplayName() string                             // product name
    Detect(ctx) (Installation, error)                // locate the CLI, read --version / --help
    AuthStatus(ctx) (AuthStatus, error)              // ask the CLI whether it is signed in
    Execute(ctx, TaskRequest) (<-chan Event, error)  // run a task headless; exactly one terminal event
}
```

Rules:

- `Detect` must derive capabilities only from the CLI's own help and version output.
  Do not assume a flag exists. If the help does not document it, it is unsupported.
- `AuthStatus` must use the CLI's documented status command. Never read, copy or
  move credentials, tokens or keyring entries. Never start a sign-in flow the user
  did not ask for.
- `Execute` must run the CLI with an argv array (`internal/procexec`, no shell). It
  must honor `ctx` cancellation and close the channel after one `EventResult` or
  `EventError`.

## Optional interfaces

An adapter implements only what its CLI supports. A missing interface is reported,
not treated as an error.

| Interface | Purpose | Built-in adapters |
|---|---|---|
| `EnvBinder` — `WithEnv(env) Provider` | Run under one account's authentication context (e.g. `CLAUDE_CONFIG_DIR`) | claude, antigravity |
| `CapabilityAssessor` — `AssessCapabilities(caps) CapabilityProfile` | Map detected flags to the provider-neutral profile the Provider Router checks | claude, antigravity |
| `ModelSelectionDescriber` — `DescribeModelSelection(caps) ModelSelection` | How the CLI selects models and effort (`--model`, `--effort`, levels, per model or per invocation, documented example models) | claude, antigravity |
| `ModelLister` — `ListModels(ctx)`, `ModelListSource()` | The CLI's official model-list command for the signed-in account | antigravity (`agy models`) |
| `Initializer` — `Init(ctx) error` | One-time preparation when an engine is created. A failure makes the adapter unusable (reported by `RO providers`) | none |
| `Closer` — `Close() error` | Release resources when the command or interactive session ends | none |

`RO providers --adapters` prints which optional interfaces each registered adapter
implements.

`ListModels` returns `[]provider.ModelInfo`. Fill a field only when the CLI reported
it. Capability fields are `*bool` and limits are `*int64`, so `nil` means unknown.
Never derive them from the model name.

## Lifecycle

1. **Registration**: `builtin.Registry()` registers a `provider.Factory{ID,
   DisplayName, New}`. IDs must match `^[a-z][a-z0-9-]{1,31}$`, the constructor
   must not be nil, and `Name()` must equal the ID. A duplicate ID is rejected
   (`ErrDuplicateAdapter`).
2. **Instantiation**: one instance per engine, with the executable path from
   `[providers.<id>] path` (empty: look it up on `PATH`).
3. **Initialization**: `Init`, if implemented.
4. **Detection**: `Detect` (capabilities are cached per executable path, size and
   modification time, so an upgraded CLI is detected again, as is any entry from an
   older cache schema).
5. **Authentication**: `AuthStatus`, through the account's environment
   (`EnvBinder`) when accounts are used.
6. **Capabilities**: `AssessCapabilities`, or a conservative profile when not
   implemented.
7. **Models**: `DescribeModelSelection` / `ListModels`, cached by the model
   capability registry ([models.md](models.md)).
8. **Execution**: `Execute`.
9. **Usage**: token usage comes only from the CLI's own result events.
10. **Shutdown**: `Close`, if implemented, when the command or interactive session
    ends.

`provider.RunLifecycle` runs stages 3–7 for one adapter and returns a
`LifecycleReport`. It is the conformance check used in tests.

## Adding an adapter

1. Create `internal/provider/<id>/` implementing `provider.Provider` and any
   optional interfaces the CLI really supports.
2. Add a fake executable for it to `internal/provider/providertest` so tests never
   need the real CLI, a sign-in or subscription quota.
3. Register it in `internal/provider/builtin/builtin.go`:
   ```go
   r.MustRegister(provider.Factory{ID: mycli.Name, DisplayName: "My CLI",
       New: func(path string) provider.Provider { return mycli.New(path) }})
   ```
4. Configuration is optional: a provider without a `[providers.<id>]` section is
   enabled and looked up on `PATH`. Add defaults in `internal/config` only for
   settings beyond `enabled` and `path`.
5. Test parsing against recorded real output, `RunLifecycle` with the fake CLI,
   cancellation, and capability detection with and without each flag.

What an adapter must not do: call undocumented commands, flags or endpoints; read
or share credentials between providers; bypass the CLI's own authentication;
install binaries; escalate privileges; or upload project content anywhere other
than the CLI the user invoked.
