# Intelligent Provider Router & Model/Effort Router

ROrchestrator uses **two strictly separate routing subsystems** for every task:

1. **Provider Router (`internal/router/`)** — decides **which provider** (`claude` or `antigravity`) should execute the task (and which provider should run independent read-only review).
2. **Model Router (`internal/modelroute/`)** — decides **which model** and **thinking effort** are used *inside* the selected provider.

Both decisions are **local, deterministic, and explainable**—no extra LLM call is ever made to pick a provider, model, or effort level.

```text
[RO PROVIDER ROUTER]
  Task          : Complex Debugging
  Profile       : Complex
  Complexity    : High
  Risk          : Medium
  Strategy      : Intelligent Auto
  Candidates:
    claude       : ELIGIBLE (score 10)
      score      : configured provider priority #1 +10
    antigravity  : ELIGIBLE (score 38)
      score      : configured provider priority #2 +8; matches configured complex profile preference +30
  Selected Provider : antigravity
  Reason:
    - configured provider priority #2 (+8)
    - matches configured complex profile preference (+30)
    - Native CLI is installed and authenticated
    - Required edit execution capabilities are verified
  Alternative:
    - claude
  Decision Source:
    - Local task classification
    - Provider capability detection
    - User configuration

[RO ROUTER]
  Task       : Complex Debugging
  Complexity : High
  Model      : gemini-3-pro (auto)
  Effort     : High (auto)
  Routing    : AUTO
  Reason     : complex debugging
```

Model IDs above are illustrative: use the IDs `agy models` prints for your signed-in account.

---

## Part 1: Intelligent Provider Router (`v0.9.0`)

### 1. Hard eligibility checks (pass/fail gate)

Before any preference or score is considered, every provider must pass hard eligibility checks:

1. **Enabled in configuration** (`providers.<name>.enabled = true`).
2. **CLI installed** on `PATH` or configured `providers.<name>.path`.
3. **Authentication verified** (`AUTHENTICATED`). Unauthenticated, expired, unavailable, non-isolated, and **`UNKNOWN`** authentication states are **never** treated as confirmed availability.
4. **Capabilities detected and sufficient**. Unknown capability states (not detected from the installed CLI's `--help`) are never treated as confirmed availability. The installed CLI must support:
   - Headless `stream-json` execution.
   - The task's required permission mode (`read-only`, `edit`, or `full`).
   - Native session resume (`--resume` / `--conversation`) when resuming a session.
   - `--model` or `--effort` when required by the task or configuration.
   - Every capability listed in `router.provider_selection.require_capabilities`.
5. **Session ownership**. Resuming an existing session (`--session <id>`) locks routing to the provider that owns that session. All other providers are ineligible.
6. **Verified quota exhaustion** (in automatic mode, when `providers.<name>.quota_aware_routing = true`). A provider whose *entire* reported quota is verified as `EXHAUSTED` is ineligible for automatic selection.

If no eligible provider remains, ROrchestrator returns an explicit error listing why each candidate was rejected.

### 2. Ranking & transparent scoring (automatic mode)

When multiple providers are eligible in automatic mode (`general.routing_mode = "auto"` or `"cross-review"`), candidates are ranked according to `router.provider_selection.strategy`:

| Strategy | Behavior |
|---|---|
| `intelligent` *(default)* | Applies configured task/profile preferences, `general.default_provider`, priority order, low-quota penalty, and bounded local historical reliability (when sufficient observations exist). |
| `priority` | Strict configured `router.provider_selection.priority` order among eligible providers (ignores task preferences and history). |
| `default` | Preserves v0.8 behavior: `general.default_provider` first, then `priority` order. |

In `intelligent` strategy, each eligible provider's score is a transparent sum of real, verifiable factors:

| Factor | Weight | Notes |
|---|---|---|
| Security task preference (`task_preferences.security`) | `+45` | Applies on security-sensitive tasks (auth, credentials, crypto, payments, migrations, ...). |
| Exact task-type preference (`task_preferences.<type>`) | `+40` | Types: `question`, `bugfix`, `feature`, `refactor`, `architecture`, `review`, `test`, `docs`. |
| Task-profile preference (`task_preferences.<profile>`) | `+30` | Profiles: `simple`, `normal`, `complex`, `critical`, `extreme`. |
| Configured `general.default_provider` | `+20` | Preserves backward-compatible precedence when set to `claude` or `antigravity`. |
| Balanced routing default (`provider_selection.balance`) | `+25` | Built-in split used only for keys you did not set in `task_preferences`: `question`, `docs` and `test` go to `antigravity`; `security`, `architecture`, `complex`, `critical` and `extreme` go to `claude`. |
| Load balance | `+6` | When one provider handled more than 60% of the last 20 local runs (at least 6 runs), the others get `+6` so work spreads out. |
| Neutral-task balance | `+8` | A task with no preference from you or from balanced routing (an ordinary feature, bugfix, small refactor or review) goes to the provider with the fewest of the last 20 local runs. Enough to beat the priority order, not a history penalty or low quota. |
| Configured `priority` order | `+10`, `+8`, ... | Deterministic fallback and tie-breaker (`["claude", "antigravity"]` by default). |
| Reported `LOW` quota | `-15` | Applied only when `providers.<name>.quota_aware_routing = true`. `AVAILABLE`, `UNKNOWN`, `STALE`, and `UNSUPPORTED` are strictly neutral (`0`). |
| Local historical reliability | `-15` to `+10` | Applied **only** when `history.enabled = true` **and** local non-canceled observations `>= history.min_observations` (default `5`). |

Ties break deterministically by configured `priority` order, then alphabetically by provider name.

Without balanced routing, the `priority` tie-breaker made `claude` win almost every task. Balanced routing (on by default) gives each provider the work it is cheap and good at, and never overrides your own `task_preferences`: a key you set wins over the built-in default for that key. Set `balance = false` under `[router.provider_selection]` to go back to plain priority order. The `[RO PROVIDER ROUTER]` report shows every balance and load-balance point it added.

### 3. Local historical performance awareness

When `analytics.enabled = true` and `router.provider_selection.history.enabled = true`, ROrchestrator aggregates strictly local logs from `.rorch/metrics.jsonl` (invocation success/error rates, recent failure streaks) and `.rorch/outcomes.jsonl` (verification pass/fail outcomes) within `history.window` (default `720h` / 30 days):

- User-canceled runs are excluded.
- No external telemetry, no fabricated benchmarks, no prompt/data upload.
- When a provider has fewer than `history.min_observations` (default `5`) local runs, historical signals are **not applied**, and the `[RO PROVIDER ROUTER]` report explicitly states that local observations are insufficient.
- History **bonuses** compare providers, so they apply only when every eligible provider has enough local runs. Otherwise the provider used first would keep winning just because the other was never observed. Penalties (low success rate, failure streaks) always apply.
- When sufficient observations exist, cumulative adjustments are clamped to `[-15, +10]` to prevent noisy flapping:
  - High execution success rate (`>= 90%`): `+5`; reduced (`< 75%`): `-5`; low (`< 50%`): `-10`.
  - High verification pass rate (`>= 85%`, requiring `>= min_observations` verified runs): `+5`; low (`< 60%`): `-5`.
  - Recent trailing failure streak (within 24h): `2` consecutive errors `-5`, `3+` consecutive errors `-10`.

### 4. Manual overrides, session affinity & compliance

- **Explicit overrides always win:**
  ```sh
  RO --agent claude "refactor the session store"
  RO --agent antigravity "explain how cache invalidation works"
  RO run --agent antigravity --dry-run "propose a plugin architecture"
  ```
- **Manual routing mode** (`general.routing_mode = "manual"` or `--mode manual`): never selects a provider silently; requires explicit `--agent` (or `/provider claude|antigravity` in interactive mode).
- **Interactive commands:** `/provider` shows provider status, auth, quota, model, and active routing strategy; `/provider auto`, `/provider claude`, and `/provider antigravity` switch active routing for subsequent turns without corrupting existing provider sessions.
- **Session affinity:** resuming an existing session (`RO run --session <id> "..."` or `/session resume <id>`) automatically locks routing to the session's owning provider and verifies native resume capability. Passing a conflicting `--agent` is rejected.
- **Account & quota compliance:**
  - Claude Code keeps isolated multi-account support via `CLAUDE_CONFIG_DIR`.
  - Antigravity keeps its single native profile `default` managed by `agy` itself.
  - Quota comes solely from native CLI reports (`agy usage --json` and Claude `rate_limit_event`). Unknown quota stays `UNKNOWN` and is never estimated from token counts.
  - For Antigravity's multi-pool quota, the provider is `EXHAUSTED` only when **all** fresh reported pools are exhausted; partial pool exhaustion is reported as `LOW` so the Model Router can still pick an available model pool.
  - ROrchestrator never switches accounts to evade usage limits.

### 5. Failure categories & safe failover

Every failure is classified into a distinct category so unrelated failures are never treated interchangeably:

| Category | Automatic failover (`auto` mode + `general.auto_failover = true`)? |
|---|---|
| `provider_unavailable` (CLI missing / unsupported before execution) | Yes, if an eligible backup exists |
| `temporary_error` (503, 529, overloaded, timeout, network outage) | Yes, if workspace is provably clean and session is not resumed |
| `rate_limit_or_quota` (429, rate limit, quota exceeded) | Yes (cross-provider only; never switches accounts within a provider) |
| `provider_crash` (the CLI program itself crashed: a Bun/Node.js crash report, a Go panic, or termination by a crash signal or `SIGKILL`) | Yes, if workspace is provably clean and session is not resumed. The error names the crash and suggests the other provider (v1.0) |
| `auth_failure` (401, expired/missing sign-in) | **No** — surfaced directly for you to re-authenticate |
| `execution_failure` (task/CLI error) | **No** — never blindly retried on another provider |
| `verification_failure` (build/test/lint failed) | **No** — handled by the targeted fix loop on the same provider session |
| `canceled` (Ctrl+C / context canceled) | **No** |

Safety guarantees:
- Failover **never** overrides an explicit `--agent`, `--account`, or pinned/manual mode.
- Failover **never** switches providers on a resumed session.
- Failover **never** runs after files have been modified (or when workspace cleanliness cannot be verified with a Git snapshot on an editing task).
- At most one failover attempt runs per task, picking the highest-ranked eligible alternative from the decision report—never retrying indefinitely.

### 6. Independent cross-provider review

When independent review runs (high-risk auto review, `--mode cross-review`, `RO review --mode cross-agent`, `/review --cross`, or `RO plan --critique`):

- Only providers with confirmed **read-only** capability and valid auth are eligible.
- The router prefers an eligible provider **different** from the implementation/planning provider.
- Implementation session continuity is never affected (reviews always run in a fresh read-only session).
- For automatic review (`RO run`), if no other eligible read-only provider exists, ROrchestrator falls back to a fresh read-only session of the same provider and explicitly explains why alternatives were ineligible.
- For explicit cross-provider requests (`RO review --mode cross-agent`, `/review --cross`, `RO plan --critique`), same-provider fallback is refused with a clear explanation.

### 7. Automatic collaboration

For complex or high-risk changes (profile `complex`, `critical` or `extreme`, or high risk), two providers work together when both are eligible:

1. **Plan** — the partner provider drafts an implementation plan in a fresh read-only session.
2. **Implement** — the selected provider makes the change, with the plan attached as a suggestion to check against the code.
3. **Review** — the partner reviews the diff read-only and ends with `VERDICT: APPROVE` or `VERDICT: CHANGES`.
4. **Fix** — if it asked for changes, the implementing provider fixes them once in its own session; checks run again when quality checks are on.

The run summary shows what happened, for example `Collaboration: antigravity planned → claude implemented → antigravity reviewed: changes requested → claude fixed them`.

Collaboration never runs for questions, with an explicit `--agent`, a resumed session or a pinned/manual mode, or when no second provider is eligible. If the run fails over to the partner, collaboration is turned off for that run. Control it with `router.collaboration`: `auto` *(default)*, `always` (every change) or `off`.

---

## Part 2: Model and Thinking-Effort Router (`internal/modelroute/`)

For each provider call, after the Provider Router selects the provider, the **Model Router** chooses the **model** and **thinking effort** from the task and prints `[RO ROUTER]`.

The source in parentheses says where each value came from:

- Model: `override` (you chose it), `session` (the conversation's model), `auto`, `pinned` (configured) or `default` (the CLI's own default).
- Effort: `override`, `auto`, `default` or `none` (no effort sent).

### Classification (local, no model call)

Tasks are classified with local rules: task type, complexity, risk, scope and keywords. Each category maps to a task profile:

| Category | Profile | Model tier | Effort |
|---|---|---|---|
| Simple Q&A | simple | fast | low |
| Simple code edit, normal coding, docs, tests, code review | normal | balanced | medium |
| Bug investigation, complex debugging, multi-file refactoring, large changes | complex | reasoning | high |
| System architecture | critical | reasoning | xhigh |
| Extremely complex / in-depth analysis | extreme | reasoning | max |

Rules understand English and Indonesian (`jelaskan`, `apa itu`, `kenapa` ask; `buatkan`, `tambahkan`, `bikin` build; `perbaiki` fixes; `rapikan` refactors; `tinjau` reviews; `rancang`, `arsitektur` design). Indonesian scope, risk and depth words count too: `seluruh`, `tulis ulang`, `rombak` widen the scope; `keamanan`, `kata sandi`, `autentikasi`, `pembayaran`, `migrasi` mark a high-risk area; `kebocoran memori`, `akar masalah` mean deep debugging; `mendalam`, `analisis menyeluruh` ask for an extreme-depth analysis. Small talk — a greeting or thanks such as `halo`, `hi`, `terima kasih` — is a simple question: read-only, the fastest model, low effort.

A high-risk area (auth, credentials, payments, migrations, ...) raises the profile one step. When classification confidence is low, the request is treated as **ambiguous**: the default model and `router.thinking_effort.default` are used.

### Model selection

- **Capability registry**: the Model Router reads model facts from the model capability registry (`internal/modelcap`, see [models.md](models.md)). The registry stores what the CLIs report, with tri-state capabilities (`supported` / `unsupported` / `unknown`). It never routes; the routing rules below decide.
- **Antigravity**: candidates are only the models `agy models` lists for the signed-in account. The list is cached per identity in `<state dir>/models.json` (`router.model_selection.discovery_ttl`, default `6h`). Added and removed models are reported. No model is ever invented. Within the chosen tier, a model that reports the recommended effort level is preferred; next, a model whose identifier names the closest effort variant (`-high` or `-thinking` for a critical task, `-low` for a light one). Tiers come from your pins, else a heuristic on the identifier where the family decides first: `flash`/`lite`/`haiku` are fast whatever their variant, `sonnet` is balanced (also `-thinking`), `pro`/`opus`/`ultra` are reasoning except their `-low` variant (balanced).
- **Claude Code**: has no command that lists models, so the router uses the aliases its `--model` help documents: `haiku` for the fast tier, `sonnet` for the balanced tier and `opus` for the reasoning tier (complex, critical and extreme tasks). Pin a tier yourself to change it (`[router.models.claude] reasoning = "claude-opus-4-5"`), or set it to `""` to keep Claude Code's default model for that tier (for a plan without Opus). Choosing a model in `providers.claude.model` or for the account turns the aliases off.
- **Quota-aware** (`providers.<name>.quota_aware_routing`, default on): a model whose quota group was *reported* as exhausted by `agy usage --json` is skipped.
- **Conversations keep their model, or move up.** A resumed conversation continues with the model it used unless you explicitly override it, or automatic model selection finds that the new task needs a higher tier than that model has: a conversation that started with `halo` on the fast model moves to the balanced or reasoning model for the hard task that follows, with a note. A conversation never moves down a tier.
- **Every call is routed.** Not only the main call: the collaboration partner's plan, reviews (`RO run` cross-review, `RO review`), `RO plan` and its critique, and each Arena competitor get the model and effort their task calls for. Fixes after verification or a review continue the implementation's conversation with its model and effort.
- **Evidence.** `[RO ROUTER]` prints `Evidence :` lines naming the facts used: which command listed the model and when, whether the tier was pinned or is a heuristic routing hint, and where support for the chosen effort is documented (the model's reported levels or the CLI's `--effort` help).

### Effort

- Levels are `low`, `medium`, `high`, `xhigh`, `max`. ROrchestrator sends `--effort` only when the installed CLI documents the flag.
- An unsupported level is lowered to the nearest supported one (or raised to the lowest supported level when nothing lower exists), and the router notes it.
- Antigravity effort levels can differ per model, so automatic effort is sent only when `agy models` reports the chosen model's levels. When it prints a plain list (no levels), the effort is carried by the model variant instead: see the variant ordering above.

### Model router modes and overrides

| Mode | Model | Effort |
|---|---|---|
| `auto` *(default)* | automatic | automatic |
| `model-auto` | automatic | manual (CLI default unless set) |
| `effort-auto` | manual (configured model) | automatic |
| `manual` | configured model / CLI default | not sent unless set |

```sh
RO run --model gemini-3-pro --effort high --agent antigravity "..."
RO run --routing manual "..."
RO models [--provider antigravity] [--refresh] [--capabilities] [--details MODEL] [--json]
```

Interactive commands: `/model auto`, `/model manual`, `/model list`, `/model <name>`, `/model default`, `/models [refresh|capabilities|<model>]`, `/effort auto`, `/effort <level>`, `/routing <mode>`.

Each routing decision (provider, account, model, effort, task class) is also recorded on the session, so `RO sessions show` explains how a session's turns were routed.

---

## Configuration

All v0.8 configuration files continue to load unchanged without migration.

```toml
[general]
default_provider = "auto"         # auto | claude | antigravity
routing_mode = "auto"             # auto | claude | antigravity | manual | cross-review
auto_failover = true

[router]
mode = "auto"                     # model/effort mode: manual | auto | model-auto | effort-auto
collaboration = "auto"            # off | auto (complex or high-risk changes) | always

[router.provider_selection]
strategy = "intelligent"          # intelligent | priority | default
priority = ["claude", "antigravity"]
balance = true                    # spread work across providers (see "Balanced routing")
# require_capabilities = ["resume"]  # optional: headless, stream_json, read_only, edit, full_access, resume, model_selection, effort, model_discovery

[router.provider_selection.task_preferences]
# Optional per-task-type (question, bugfix, feature, refactor, architecture, review, test, docs),
# per-profile (simple, normal, complex, critical, extreme), or "security" preferences:
# question = "antigravity"
# architecture = "claude"
# complex = "claude"
# security = "claude"

[router.provider_selection.history]
enabled = true                    # strictly local (.rorch/metrics.jsonl & outcomes.jsonl)
min_observations = 5              # minimum non-canceled runs before history affects ranking
window = "720h"                   # 30 days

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
# fast = "gemini-3-flash"

[providers.claude]
enabled = true
quota_aware_routing = true

[providers.antigravity]
enabled = true
model_discovery = true
quota_aware_routing = true
```

Model, effort, task type, error category, and verification outcomes are stored strictly locally in `.rorch/`.
