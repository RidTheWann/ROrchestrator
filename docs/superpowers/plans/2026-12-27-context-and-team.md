# Context and Team Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Agent Chat uses the window of the real model up to a safe spot, and the lead of an orchestrator combo can hand out parts at any step.

**Architecture:** `chat/window.rs` is the one place that knows how much a model or combo takes in. `agent/room.rs` decides what leaves a conversation. `agent/team.rs` runs the members through the combo itself, marked by a request extension (`run::Inside`) that no HTTP client can set.

**Tech Stack:** Rust (axum, tokio), server-rendered dashboard with plain JavaScript and CSS.

**Spec:** `docs/superpowers/specs/2026-12-27-context-and-team-design.md`

## Global Constraints

- `--locked` always; no new dependency. `RORCHESTRATOR_OFFLINE=1` in tests.
- Only `esc()` or `el()` puts values into a page; new text goes to `ui/i18n/id.json`.
- Every new tool needs a rule in `tools::permit`.
- Values: 90% / 16k / 3.3 bytes / 60% / 25% and 100k tokens; 8 parts, 24 for a message, 30 steps, 10 minutes for a part.

## Review Focus

1. A combo in a combo, or one that contains itself: the window is found and nothing loops.
2. A provider that reports no or absurd usage: the measure stays between 1.5 and 6 bytes a token.
3. A part that names itself or a later part in `after`: it runs, nothing waits for ever.
4. A member that is told by a file to read `.env`, also in Ultra access: refused.
5. Stop while members work: all of them stop, and the card does not keep spinning.

### Task 1: What a model takes in (`chat/window.rs`)

**Files:** Create `src/chat/window.rs`; modify `src/chat/mod.rs`, `src/agent/run.rs` (`window`).

**Produces:** `struct Window { window: f64, input: f64, output: f64 }`, `fn of(name: &str) -> Window` (combo: the largest member), `fn room(&self) -> f64`, `fn leaves(name: &str) -> Vec<String>` (lead first, combos opened, no loop), `fn is_overflow(error: &str) -> bool`, `fn tokens(body: &Value) -> f64` (low guess), `fn fitting_first(models: Vec<String>, need: f64) -> Vec<String>`.

- [x] Tests: `room` is 180000 for 200000/64000, 900000 for 1000000/128000, 244800 for `openai/gpt-5.2` (400000/128000), 244800 for `cx/gpt-6-sol`, and 48000 for 64000/32000; `is_overflow` for the texts of Claude, OpenAI, Gemini, Kiro and Bedrock, and not for `rate limit ... tokens per minute`.
- [x] Implement, run `cargo test --locked -p rorchestrator-server --lib chat::window`, commit.

### Task 2: A conversation goes to the member that can hold it (`chat/run.rs`)

**Produces:** `sequence`, `fusion` and the lead of `orchestrator` use `window::fitting_first`.

- [x] Test `tests/context.rs`: combo `[m/gpt-3.5-small, m/claude-opus-5.5]` with 200k characters asks the second only; with a short text the first; the same for the lead of an orchestrator.
- [x] Implement, run, commit.

### Task 3: Make room late and gently (`agent/room.rs`)

**Produces:** `fn bytes(&[Value]) -> usize` (was `size`), `struct Room { tokens, rate }` with `fn most(&self) -> usize` and `fn goal(&self) -> usize` in bytes, `fn forget(messages: &mut [Value], spare: usize, goal: usize)`, `fn tail(messages: &[Value], most: usize) -> Vec<Value>`, `fn learn(model, tokens)`, `fn parts(...) -> Value`.

- [x] Unit tests: `forget` removes the oldest results first and stops at the goal; `tail` never starts with a result and holds the last request exactly once; the rate is clamped.
- [x] Test over HTTP: a model that refuses above N tokens; the turn ends with an answer, the retry is smaller, and the latest steps are still there word for word.
- [x] Implement in `compact` and `work`, run `--test agent_tools --test agent_chat --test context`, commit.

### Task 4: Show what fills the context

**Files:** `ui/js/agent.js`, `ui/js/agent-panels.js`, `ui/css/15-agent.css`, `ui/i18n/id.json`.

- [x] `tokens` in the head of a chat gets `room`, `by` and `parts: {instructions, project, tools, chat, results}`; asserted in `tests/context.rs`.
- [x] The meter is a button that opens `AgentPanels.context(tokens, summarize)`. Checked in a browser: light, dark, phone, keyboard.
- [x] Commit.

### Task 5: The plan of the gateway knows its members (`chat/orchestrate.rs`)

**Produces:** `fn about(model: &str) -> String`, `fn list(workers: &[String]) -> String`, `async fn together(after, work) -> Vec<Option<String>>`, `struct Inside { seat: Seat, served: Arc<Mutex<String>> }`, `enum Seat { Lead, Worker(String) }`; `ui::pages::ready::places(model) -> Vec<(&str, usize)>`.

- [x] Tests in `tests/orchestrator.rs`: the prompt names window and abilities; a part with `after: [1]` starts after part 1 and gets its result; `after: [2]` in part 1 is ignored; long results keep 24000 bytes.
- [x] Implement, run `--test orchestrator`, commit.

### Task 6: `delegate` (`agent/team.rs`)

**Produces:** `Team::of(model: &str) -> Option<Team>`, `Team::tool()`, `Team::run(...) -> Done`.

- [x] Tests in `tests/team.rs`: lead hands out two parts, a member reads a file, `.env` is refused in `ultra`, a failing member is replaced, a second round works, 24 parts are the limit, stop ends everything, a simple question makes one request.
- [x] Implement with the rule in `tools::permit` and the section in the system prompt, run, commit.

### Task 7: The card of the team

**Files:** `ui/js/agent-panels.js`, `ui/js/agent-score.js`, `ui/css/15-agent.css`, `ui/i18n/id.json`.

- [x] A row for each part. Checked in a browser with a mock provider while it runs and when it is done; failed and stopped only by tests over HTTP.
- [x] Commit.

### Task 8: Documents and the whole suite

- [x] `CHANGELOG.md`, `README.md`, `CLAUDE.md`, text of the strategy in `ui/pages/combos.rs`.
- [x] `cargo test --locked --workspace`, review of the whole diff with security first, push.
