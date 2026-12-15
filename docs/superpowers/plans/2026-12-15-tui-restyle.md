# Interactive Mode Restyle Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Restyle `RO` interactive mode to the Claude Code + agy look in the spec.

**Architecture:** Extend the existing line-based renderer (`internal/repl`) and glyphs (`internal/ui`); add an optional framed input to the raw-mode editor and an optional invocation hook to the orchestrator Reporter.

**Tech Stack:** Go 1.22, `golang.org/x/term`, no new dependencies.

**Spec:** `docs/superpowers/specs/2026-12-15-tui-restyle-design.md`

## Global Constraints

- No new module dependencies; `go 1.22` floor stays.
- No branding of Claude Code or agy (names, logos, signature text) in RO output.
- Non-TTY / piped sessions: no frames, no cursor movement.
- ASCII fallback for every new glyph; NO_COLOR / `--no-color` output carries no escape codes.
- UI text stays English.

## Review Focus

- Narrow terminal (< 40 columns): frame and banner must not wrap or panic; pin with a width-30 frame layout test (Task 3).
- Wide runes / long input wrapping inside the frame: cursor row/column correct; pin with a CJK + 2-row wrap test (Task 3).
- Piped REPL: stage info still visible as plain lines; pin in Task 2 test (`◦ Router ·`).
- Ctrl+C at the prompt: frame erased, no echo; pin with editor test feeding `0x03` (Task 3).
- Two providers streaming (Arena): headers per provider, line prefixes kept; pin in Task 2.

---

### Task 1: Glyphs, colors and invocation hook

**Files:** Modify `internal/ui/glyphs.go`, `internal/ui/ui.go`, `internal/orchestrator/engine.go`, `internal/orchestrator/run.go`; Test `internal/ui/ui_test.go`, `internal/orchestrator/orchestrator_test.go`

**Interfaces — Produces:**
- `Glyphs` gains `Claude, Agy, Tool, ToolResult, Spark, User string` (unicode `● ◆ ⏺ ⎿ ✻ >`, ascii `* # * | * >`).
- `(*Printer) Orange(s string) string` (`\x1b[38;5;208m`), `(*Printer) Blue(s string) string` (`\x1b[38;5;75m`), `(*Printer) ProviderMark(name string) string` (colored glyph per provider, Dot otherwise).
- `orchestrator.InvocationInfo{Provider, Account, Model, Effort, Role string}`; optional `orchestrator.InvocationReporter interface{ Invocation(InvocationInfo) }`, called in `run.go` just before `p.Execute`.

- [ ] Test: `ProviderMark("claude")` with color "always" contains `38;5;208` and `●`; with "never" equals `●`/`*` per glyph set. Engine test: a reporter implementing `InvocationReporter` receives `{Provider:"claude", Role:"implement"}` for an edit run.
- [ ] Implement, run `go test ./internal/ui ./internal/orchestrator`, commit.

### Task 2: TaskReporter restyle

**Files:** Modify `internal/repl/renderer.go`; Test `internal/repl/v08_test.go`, new `internal/repl/style_test.go`

**Interfaces — Consumes:** Task 1. **Produces:** `(*TaskReporter) Invocation(orchestrator.InvocationInfo)`; `(*TaskReporter) SetLive(bool)` (true when the spinner runs).

- Header on first text or tool event per provider: `<mark> <provider> · <account> · <model> · <effort>` (empty parts dropped) instead of `RO · provider`.
- Tool use: `  ⏺ Tool(detail)`; tool error: `    ⎿ <first line>` (always, not only verbose).
- Prep stages (Index, Cache, Providers, Context, Provider Router, Router, Route, Account, Execute, Session): spinner label when live and not verbose; else dim `◦ <Name> · detail` (`[RO ROUTER]` tags go away).
- Milestones: always `◦ <Name> · detail`; Failover in yellow.
- Spinner: `✻ <label>… · 3s · Ctrl+C to stop`.

- [ ] Tests: non-live reporter prints `◦ Router · …`; live reporter prints no `Index` line; header after `Invocation{claude, acct, m, high}` is `● claude · acct · m · high`; tool use prints `⏺ Edit(a.go)`; tool error prints `⎿ boom`; two providers keep name prefixes. Update `v08_test` expectations (`[RO ROUTER]` → `◦ Router`, `RO · claude` → `● claude`).
- [ ] Implement, `go test ./internal/repl`, commit.

### Task 3: Framed input in the editor

**Files:** Modify `internal/repl/editor.go`; new `internal/repl/frame.go`; Test new `internal/repl/frame_test.go`

**Interfaces — Produces:**
- `type Frame struct { G ui.Glyphs; Dim func(string) string; Footer func() []string; Echo func(text string, first bool) string }`
- `(*Editor) SetFrame(f *Frame)`
- `layoutFrame(prompt string, buf []rune, cursor, width int) (rows []string, curRow, curCol int)` — pure: content width `width-5`, rows already include `│ ` and ` │` padding, cursor col counted from screen col 0.

- [ ] Tests on `layoutFrame`: width 30 short input → 1 row of visible width 29; 2-row wrap with CJK runes puts cursor at expected row/col; empty buffer cursor at col `2+len(prompt)`.
- [ ] Editor redraw with frame: top border, rows, bottom border, then menu lines or footer; cursor positioned via the layout. finish: move to top border, `\x1b[J`, print `Echo(text)`; Ctrl+C/EOF: erase only. Test with a pseudo-terminal is not available: cover by driving `redraw`/`finish` through a writer in a unit test that asserts the produced byte stream contains top border, `│ > hi`, bottom border, footer, and after finish contains `\x1b[J` then `> hi`.
- [ ] Commit.

### Task 4: REPL wiring and startup banner

**Files:** Modify `internal/repl/repl.go`, `internal/repl/renderer.go`; Test `internal/repl/repl_test.go`

- Interactive TTY: `SetFrame` with footer `statusLine() + " · /help"`, echo `> text` (bold `>`), prompt `> `; status line no longer printed above the prompt. Non-TTY keeps `/RO > ` and the status line behaviour.
- `TaskReporter.SetLive(true)` when the spinner is started.
- `StartupScreen`: rounded `p.Box`-style frame titled `RO <version>`: project row, provider row `● claude <account or state>   ◆ agy <account or state>`, dim row `cache … · routing …`, hint line below. Keep the word `RORCHESTRATOR`? No: tests updated to the new title.
- Run summary first line: `✓ Done · claude (implement) · 1m0s · $0.0719 · session s-…` (glyph by status: OK green, Fail red, Warn yellow).
- [ ] Update `repl_test`/`cli_test` banner expectations; `make check`; build for windows; commit; push; update PR #17 description.
