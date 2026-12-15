# Interactive mode restyle: Claude Code + agy feel

Status: approved 2026-12-15 (short design).

## Intent

`RO` interactive mode should feel like the two CLIs it drives, so moving
between `claude`, `agy` and `RO` feels like one tool. Borrow layout and
conventions, not branding: no logos, names or signature text of either CLI;
the product stays RO.

## What the user sees

```
╭─ RO 1.1.0 ──────────────────────────────────────╮
│ D:\jualanoutfit                                 │
│ ● claude  nama-akun-2 (Max)   ◆ agy  default    │
╰─────────────────────────────────────────────────╯

> buat PF001 di Blender

✻ Gathering context… · 2s · Ctrl+C to stop
● claude · nama-akun-2 · claude-opus-5-5 · high
  I'll create PF001…
  ⏺ Edit(tools/blender/build_accessory.py)
✓ Done · claude (implement) · 1m0s · $0.07

╭─────────────────────────────────────────────────╮
│ > _                                             │
╰─────────────────────────────────────────────────╯
  AUTO · claude:nama-akun-2(Max) · Model auto · … · /help
```

- Claude Code conventions: input in a rounded frame; the submitted prompt is
  echoed as `> text`; tool calls as `⏺ Tool(detail)`, tool errors as `⎿ …`;
  preparation stages collapse into one live spinner line.
- agy-style identity: every response gets a header colored and marked per
  provider (claude orange `●`, agy blue `◆`) with account, model and effort.
- Kept: terminal scrollback (no full-screen mode), ASCII fallback
  (`RO_ASCII`, non-UTF-8, `TERM=dumb`), NO_COLOR, slash commands and menu,
  history, multiline input, Ctrl+C behaviour, piped/non-TTY use.

## Goals / non-goals

- Goal: the look above in a real terminal (Windows Terminal, CMD, Unix).
- Goal: piped / non-TTY sessions stay plain and line-based (no frames, no
  cursor movement); stage information still appears there as plain lines.
- Non-goal: a full-screen TUI, mouse support, new dependencies.
- Anti-goal: losing information. `--verbose` still prints every stage;
  warnings, failover, verification and review milestones always print.

## Approaches

1. **Restyle the existing line-based renderer and editor (chosen).** Builds
   on `internal/repl` (renderer, editor raw-mode redraw, TaskReporter) and
   `internal/ui` glyphs. No new dependencies; keeps scrollback and the
   Windows console support that already works.
2. Full-screen TUI framework (e.g. Bubble Tea). Rejected: new dependency
   tree, loses native scrollback/copy, large rewrite of input handling that
   already supports paste, history search and Windows VT.
3. Glyph/color tweaks only. Rejected: no framed input or response headers,
   so it would not look like either CLI.

## Design (builder's notes)

- Editor gets an optional frame (TTY only): it lays out wrapped rows itself
  inside `│ … │` with width-5 content so the cursor never reaches the last
  column, draws top/bottom borders, then the slash menu (when typing a
  command) or the footer (status line) below. On submit it erases the frame
  and prints the echo `> text`; on Ctrl+C/EOF it erases the frame.
- Status line moves from above the prompt into the footer.
- New optional orchestrator reporter hook: before each provider invocation
  the reporter learns provider, account, model, effort and role, used for the
  response header. Reporters that do not implement it are unaffected.
- TaskReporter: preparation stages (Index, Cache, Providers, Context,
  Provider Router, Router, Route, Account, Execute, Session) update the
  spinner label when the spinner runs; otherwise (non-TTY) and in verbose
  mode they print as dim lines `◦ Stage · detail`. Milestones (Verify, Fix,
  Review, Failover, Plan, Critique, Arena, Compete) always print.
- Run summary first line: status glyph + word, provider (role), duration,
  cost when reported; detail lines stay dim below.
- Startup banner: rounded box titled `RO <version>`, project path, one line
  of provider identities, one dim line for cache/routing.
- English UI text as today (the mockup's Indonesian was illustrative).
- Left to the builder: exact colors (256-color orange 208 / blue 75 with
  basic-color fallback is fine), exact spinner verbs.
