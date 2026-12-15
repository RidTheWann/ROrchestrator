# Model and thinking-effort routing

Model IDs in this document are illustrative: use the IDs `agy models` prints.

For each provider call, ROrchestrator chooses a **model** and a **thinking effort**
from the task, then shows the decision:

```text
[RO ROUTER]
  Task       : Complex Debugging
  Complexity : High
  Model      : gemini-3-pro (auto)
  Effort     : High (auto)
  Routing    : AUTO
  Reason     : complex debugging
```

The source in parentheses says where each value came from:

- Model: `override` (you chose it), `session` (the conversation's model), `auto`, `pinned` (configured) or `default` (the CLI's own default).
- Effort: `override`, `auto`, `default` or `none` (no effort sent).

## Classification (local, no model call)

Tasks are classified with local rules: task type, complexity, risk, scope and
keywords. Classification never calls a model. Each category maps to a task profile:

| Category | Profile | Model tier | Effort |
|---|---|---|---|
| Simple Q&A | simple | fast | low |
| Simple code edit, normal coding, docs, tests, code review | normal | balanced | medium |
| Bug investigation, complex debugging, multi-file refactoring, large changes | complex | reasoning | high |
| System architecture | critical | reasoning | xhigh |
| Extremely complex / in-depth analysis | extreme | reasoning | max |

A high-risk area (auth, credentials, payments, migrations, ...) raises the
profile one step. When the classification confidence is low, the request is
treated as **ambiguous**: the default model and `router.thinking_effort.default` are used.

## Model selection

- **Antigravity**: candidates are only the models `agy models` lists for the
  signed-in account. The list is cached per identity in
  `<state dir>/models.json` with the time of the last check
  (`router.model_selection.discovery_ttl`, default 6h). Added and removed models
  are reported. If discovery fails, the previous list is kept and marked stale.
  Output that cannot be interpreted is an error, and no model is ever invented. A
  model's tier comes from your pins (`[router.models.antigravity]`) or from
  whole words in its official ID or name (`flash`, `lite`, `mini` → fast;
  `pro`, `ultra`, `thinking`, `opus` → reasoning; otherwise balanced).
- **Claude Code** has no command that lists models. Automatic selection uses
  only a tier you pinned (`[router.models.claude] fast = "haiku"`). Otherwise
  Claude Code's default model is used. `--model` accepts aliases and full names,
  and Claude Code checks them itself.
- **Quota-aware** (`providers.<name>.quota_aware_routing`, default on): a model
  whose quota group was *reported* as exhausted by `agy usage --json` is
  skipped. The router falls back across tiers only to another model the account
  lists. If none is left, the run stops with a clear message. No account is
  switched, and nothing is inferred from token counts.
- **Conversations keep their model.** A resumed conversation continues with
  the model it used. If that model was delisted or its quota is exhausted, the
  run stops and asks you to choose instead of switching silently. When you
  explicitly choose another model for a continuing conversation, the change is
  noted in the decision.

## Effort

- Levels are `low`, `medium`, `high`, `xhigh`, `max`. ROrchestrator sends `--effort`
  only when the installed CLI documents the flag (detected from `--help`).
- An unsupported level is lowered to the nearest supported one (or raised
  to the lowest supported level when nothing lower exists), and the router notes it. An
  unsupported level is never sent.
- Antigravity effort levels can differ per model, so an automatic effort is
  sent only when `agy models` reports the chosen model's levels. An explicit
  `--effort` is checked against the CLI's documented levels.
- A CLI without `--effort` runs normally without it.

## Modes and overrides

| Mode | Model | Effort |
|---|---|---|
| `auto` (default) | automatic | automatic |
| `model-auto` | automatic | manual (CLI default unless set) |
| `effort-auto` | manual (configured model) | automatic |
| `manual` | configured model / CLI default | not sent unless set |

Explicit choices always win:

```sh
RO run --model gemini-3-pro --effort high --agent antigravity "..."
RO run --routing manual "..."
RO models [--provider antigravity] [--refresh] [--json]
```

Interactive commands: `/model auto`, `/model manual`, `/model list`,
`/model <name>`, `/model default`, `/effort auto`, `/effort <level>`,
`/routing <mode>`. The status line shows the current model, effort and routing.
A change never interrupts a turn that is already running.

To keep v0.7 behavior (no automatic `--effort`), set `[router] mode = "manual"`.

## Configuration

```toml
[router]
mode = "auto"                     # manual | auto | model-auto | effort-auto

[router.model_selection]
enabled = true
strategy = "task_complexity"
discovery_ttl = "6h"

[router.thinking_effort]
enabled = true
default = "medium"                # used for ambiguous requests

[router.task_profiles.simple]     # simple | normal | complex | critical | extreme
model_tier = "fast"               # fast | balanced | reasoning
effort = "low"

[router.models.antigravity]       # optional pins: IDs from `agy models`
fast = "gemini-3-flash"

[providers.antigravity]
model_discovery = true
quota_aware_routing = true
```

Model and effort are stored for every invocation (session turns and metrics).
