# Model capability intelligence

ROrchestrator keeps a local record of what each provider CLI reports about its
models. The Model Router (see [router.md](router.md)) reads this record to choose a
model and thinking effort. The record itself never makes a routing decision, and the
Intelligent Provider Router (provider choice) is a separate subsystem.

The rule that governs everything here: **a capability is only what a CLI reported.
Unknown stays unknown.** ROrchestrator does not infer context windows, reasoning,
vision or anything else from a model's name, and it never calls an external API or
an undocumented endpoint to fill the catalog.

## Capability records (`internal/modelcap`)

Each model has a structured record:

| Field | Meaning |
|---|---|
| `id`, `provider`, `display_name`, `family` | As reported by the CLI (`family` is `unknown` when not reported) |
| `reasoning`, `coding`, `tool_calling`, `streaming`, `vision` | Tri-state: `supported`, `unsupported` or `unknown` |
| `context_window`, `max_output_tokens` | Only when the CLI reports them; otherwise absent (shown as `unknown`) |
| `supported_efforts`, `default_effort` | Effort levels the CLI reports for this model |
| `availability` | `listed`, `observed`, `documented`, `removed` or `unknown` (see below) |
| `verified` | `true` only for `listed` or `observed` models |
| `source`, `sources` | Which command each field came from (e.g. `agy models`) |
| `tier`, `tier_source` | Routing tier (`fast` / `balanced` / `reasoning`): `pinned` from `[router.models.<provider>]`, or `heuristic`, the v0.8 routing hint derived from the official identifier. **A tier is a routing hint, never a capability.** |
| `observed` | Local run counts (successes/failures) for this identity |

`unknown` is the zero value. An `unknown` capability is never displayed or treated as
`unsupported`.

### Where values come from

| Value | Source |
|---|---|
| Model IDs, display name, family, efforts, default effort | The CLI's model list (`agy models`, whose JSON or text output is parsed) |
| Context window, max output, reasoning/tool-calling/vision flags | Only when `agy models` prints JSON that contains these fields; nothing is filled in otherwise |
| `reasoning = supported` | Set when the CLI reports effort levels for the model (thinking effort exists) |
| `streaming = supported` | The CLI's help documents `--output-format stream-json`; that is how ROrchestrator runs every model |
| `coding` | No supported CLI reports it, so it stays `unknown` |

### Availability

| State | Meaning |
|---|---|
| `listed` | The CLI's model-list command returned it for this account |
| `observed` | A local run with this model completed successfully for this identity |
| `documented` | Named as an example in the CLI's `--help` text, **not verified** for your account |
| `removed` | Listed earlier, missing from the latest list (unavailable) |
| `unknown` | Nothing is known |

A failed discovery is different from an unavailable model. If `agy models` fails
(no models command, not signed in, unrecognized output, error, canceled), the previous list is kept
and marked **stale** with the error kind (`unsupported`, `auth`, `format`,
`canceled`, `execution`). No model is marked removed because a discovery failed.

## Providers

- **Antigravity**: `agy models` (run only when `agy --help` lists the `models`
  command) lists the models of the signed-in account. Its JSON or text output is
  parsed, and only recognized fields are read. Effort levels are per model.
- **Claude Code**: has no command that lists models. `RO models` shows the
  model-flag and effort support from `claude --help`, the model names the help
  text quotes as examples (`documented`, unverified), and models that completed
  local runs (`observed`). Automatic model selection for Claude still uses only the
  tiers you pin. Without pins, Claude Code's own default model is used.

## Discovery and cache

- The cache is `<state dir>/models.json` (schema `rorch.models`, version 2). It has
  one snapshot per execution identity (`claude/<account>`, `antigravity`). The
  v0.8 file (version 1) is migrated on read. A file written by a newer version is
  ignored, not overwritten with guesses.
- A snapshot is fresh for `router.model_selection.discovery_ttl` (default `6h`).
- `RO models` uses a fresh snapshot, and runs discovery when none exists or it has
  expired. `--refresh` (or `/models refresh`) runs discovery now. `--cached` never
  runs the model-list command.
- Discovery is skipped when `providers.<name>.model_discovery = false`.
- Each discovery records added and removed models and the time it ran.
- Writes are atomic (temp file + rename). Concurrent readers and writers in one
  process are safe.
- Local observations (`observed`) are bounded to 200 per identity. They record only
  the model ID, success or failure, and a time. No prompt text is stored.

## Effort validation

`--effort` and automatic effort are checked against what the CLI documents:

- Per-model levels (Antigravity) are used when the list reports them for the
  chosen model. Otherwise automatic effort is not sent.
- Per-invocation levels (Claude Code) come from `claude --help`.
- An unsupported level is lowered to the nearest supported one, and the router
  says so in `[RO ROUTER]` (`Evidence :` lines show which facts were used).

## Commands

```sh
RO models                               # every provider: flags, efforts, models, last check
RO models --provider antigravity        # one provider
RO models --refresh                     # run discovery now
RO models --cached                      # cache only
RO models --capabilities                # R/C/T/S/V capability columns (+ supported, - unsupported, ? unknown)
RO models --details gemini-3-flash      # everything known (and what is unknown) about one model
RO models --json                        # v0.8 keys plus model_selection, capability_snapshot, observed_models
```

Interactive mode: `/models`, `/models refresh`, `/models capabilities`, `/models <model>`.
`/model list` still works.
