package repl

import (
	"context"
	"errors"
	"fmt"
	"io"
	"os"
	"os/signal"
	"path/filepath"
	"strings"
	"syscall"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/account"
	"github.com/RidTheWann/ROrchestrator/internal/cache"
	"github.com/RidTheWann/ROrchestrator/internal/config"
	"github.com/RidTheWann/ROrchestrator/internal/orchestrator"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/ui"
	"github.com/RidTheWann/ROrchestrator/internal/version"
)

// startupDetectTimeout bounds how long interactive startup waits for native
// provider CLI detection/auth probes before showing the banner anyway.
const startupDetectTimeout = 8 * time.Second

// Options configure an interactive REPL session.
type Options struct {
	Root            string
	Cfg             *config.Config
	Stdin           io.Reader
	Stdout          io.Writer
	Stderr          io.Writer
	ColorMode       string
	Quiet           bool
	Verbose         bool
	HistoryFile     string // optional; empty keeps history strictly in memory
	DoctorFunc      func(ctx context.Context) error
	UpdateCheckFunc func(ctx context.Context) error
	// InitialProvider optionally pins the starting provider mode (e.g. `RO --agent claude`).
	InitialProvider string
	// Engine overrides the default orchestrator.New (used by tests).
	Engine *orchestrator.Engine
}

// REPL drives the interactive `RO` terminal loop with per-provider session
// continuity and full integration with ROrchestrator's execution pipeline.
type REPL struct {
	opts         Options
	root         string
	cfg          *config.Config
	out          *ui.Printer
	engine       *orchestrator.Engine
	history      *History
	editor       *Editor
	renderer     *Renderer
	providerMode string // auto | claude | antigravity | manual
	// saved totals the tokens saved in this session (the bar under the box).
	saved savings
	// permOverride is the permission mode chosen with Shift+Tab ("" uses
	// [permissions] policy).
	permOverride string
	// bypassModes are the bypass modes turned on with /mode this session.
	bypassModes map[string]bool
	statuses    []orchestrator.ProviderStatus
	// activeSessions maps an execution identity (account.IdentityKey:
	// provider, or provider/account) -> ROrchestrator session ID.
	activeSessions map[string]string
	modelOverrides map[string]string // provider -> model override
	// providerAccounts maps provider -> account ID chosen with /account use.
	providerAccounts map[string]string
	effortOverride   string    // /effort <level>
	routing          string    // /routing, /model auto|manual
	lastUndo         *turnUndo // pre-turn backup of the most recent editing task
	pendingPlan      *orchestrator.PlanReport
	lastArena        *orchestrator.CompeteReport
	// screen is the printer's writer; queued holds messages typed while a
	// task ran, sent one by one after it.
	screen *screen
	queued []string
	// idxCache holds the project index's file list for @file completion.
	idxCache indexFileCache
}

// New constructs a ready-to-run interactive REPL instance.
func New(ctx context.Context, opts Options) *REPL {
	if opts.Cfg == nil {
		opts.Cfg = config.Default()
	}
	if opts.Stdin == nil {
		opts.Stdin = os.Stdin
	}
	if opts.Stdout == nil {
		opts.Stdout = os.Stdout
	}
	if opts.Stderr == nil {
		opts.Stderr = os.Stderr
	}
	colorMode := opts.ColorMode
	if colorMode == "" {
		colorMode = opts.Cfg.General.Color
	}
	if colorMode == "" {
		colorMode = "auto"
	}
	// The printer writes through the screen, which wraps lines and keeps
	// the input box below the output while a task runs.
	scr := newScreen(opts.Stdout)
	out := ui.New(scr, ui.ColorMode(opts.Stdout, colorMode))
	out.Quiet, out.Verbose = opts.Quiet, opts.Verbose

	histPath := opts.HistoryFile
	if histPath == "" && opts.Cfg.REPL.PersistHistory {
		if d, err := config.UserStateDir(); err == nil {
			histPath = filepath.Join(d, "history")
		}
	}
	hist := NewHistory(opts.Cfg.REPL.MaxHistory, histPath)

	eng := opts.Engine
	if eng == nil {
		eng = orchestrator.New(ctx, opts.Root, opts.Cfg, NewTaskReporter(out, opts.Quiet, opts.Verbose))
	}

	mode := "auto"
	switch opts.Cfg.General.RoutingMode {
	case config.ModeClaude:
		mode = "claude"
	case config.ModeAntigravity:
		mode = "antigravity"
	case config.ModeManual:
		mode = "manual"
	}
	if opts.InitialProvider == "claude" || opts.InitialProvider == "antigravity" {
		mode = opts.InitialProvider
	}

	r := &REPL{
		opts:             opts,
		root:             opts.Root,
		cfg:              opts.Cfg,
		out:              out,
		engine:           eng,
		history:          hist,
		providerMode:     mode,
		activeSessions:   map[string]string{},
		modelOverrides:   map[string]string{},
		providerAccounts: map[string]string{},
	}
	r.editor = NewEditor(opts.Stdin, opts.Stdout, hist, r.newCompleter())
	r.editor.SetMenu(slashMenu)
	r.renderer = NewRenderer(opts.Stdout, out, r.editor.Interactive(), r.editor.Width)
	r.screen = scr
	if r.editor.Interactive() {
		scr.enable(r.editor.Width)
		r.editor.SetFrame(r.inputFrame())
		r.editor.SetShiftTab(r.cycleMode)
	}
	return r
}

// echoPrompt is how a sent prompt stays in the transcript: "> text" on a
// shaded background (plain without color), then a blank line before the
// response. Continuation lines of a multiline prompt are indented.
func (r *REPL) echoPrompt(text string, first bool) string {
	lead := r.out.G().User + " "
	if !first {
		lead = "  "
	}
	body := lead + strings.ReplaceAll(text, "\n", "\n  ")
	if r.out.Color() {
		lines := strings.Split(body, "\n")
		for i, l := range lines {
			lines[i] = "\x1b[48;5;236m" + l + " \x1b[0m"
		}
		lines[0] = strings.Replace(lines[0], lead, "\x1b[1m"+lead+"\x1b[22m", 1)
		body = strings.Join(lines, "\n")
	}
	return body + "\n"
}

// inputFrame is the boxed composer of an interactive terminal: the status
// line sits under it and a submitted prompt stays on screen as "> text".
func (r *REPL) inputFrame() *Frame {
	return &Frame{
		G:   r.out.G(),
		Dim: r.out.Dim,
		Footer: func() []string {
			if r.opts.Quiet || !r.cfg.REPL.ShowStatusBar {
				return []string{"  /help for commands"}
			}
			return []string{"  " + r.modeLabel() + " · " + r.statusLine() + " · /help", "  " + r.savingsLine()}
		},
		Echo: func(text string, first bool) string { return r.echoPrompt(text, first) },
	}
}

// savingsLine is the token-savings bar under the input box.
func (r *REPL) savingsLine() string {
	g := barGlyphs{full: "█", empty: "░", approx: "≈"}
	if r.out.ASCII() {
		g = barGlyphs{full: "#", empty: "-", approx: "~"}
	}
	return r.saved.line(g)
}

// Run displays the startup screen and enters the interactive prompt loop until
// the user runs /exit, /quit, sends Ctrl+D (EOF), or ctx is canceled.
func (r *REPL) Run(ctx context.Context) error {
	restoreVT := r.editor.EnableVT()
	defer restoreVT()
	if r.opts.Engine == nil {
		// The engine was created for this session: shut its adapters down
		// on exit (after the arena cleanup below).
		defer func() { _ = r.engine.Close() }()
	}
	defer func() {
		if r.lastArena != nil {
			r.engine.CleanupCompete(context.Background(), r.lastArena)
			r.lastArena = nil
		}
	}()

	showLoading := !r.opts.Quiet && r.editor.Interactive()
	if showLoading {
		_, _ = io.WriteString(r.opts.Stdout, r.out.Dim("Detecting providers..."))
	}
	startupCtx, stopSig := signal.NotifyContext(ctx, os.Interrupt, syscall.SIGTERM)
	detectCtx, cancelDetect := context.WithTimeout(startupCtx, startupDetectTimeout)
	r.refreshProviders(detectCtx)
	startupInterrupted := startupCtx.Err() != nil && ctx.Err() == nil
	cancelDetect()
	stopSig()
	if showLoading {
		_, _ = io.WriteString(r.opts.Stdout, "\r\x1b[2K")
	}
	if startupInterrupted {
		// User pressed Ctrl+C during provider startup detection.
		r.out.Println("Cancelled.")
		return nil
	}

	cachePol := orchestrator.CachePolicy(r.cfg)
	cacheEntries := 0
	if cachePol.Enabled {
		if c, err := cache.Open(r.root, cachePol); err == nil {
			cacheEntries = c.Stats().CurrentEntries
		}
	}

	if !r.opts.Quiet && r.cfg.REPL.ShowChatHeader {
		r.renderer.StartupScreen(StartupInfo{
			Version:      version.Version,
			Providers:    r.statuses,
			CacheEnabled: cachePol.Enabled,
			CacheEntries: cacheEntries,
			ProjectRoot:  r.root,
			ProviderMode: r.providerMode,
			SessionLabel: "Ready",
			Routing:      strings.ToUpper(r.routingMode()),
			Accounts:     r.startupAccounts(),
		})
	} else if !r.opts.Quiet {
		r.out.Println(r.out.Bold("RO") + " " + version.Version + r.out.Dim(" · /help for commands"))
	}

	for {
		if err := ctx.Err(); err != nil {
			return nil
		}
		prompt, cont := r.renderer.PromptFor(r.providerMode), r.renderer.ContinuationPrompt()
		if r.editor.frame != nil {
			// The frame's footer carries the status line and the mode.
			prompt, cont = r.out.Bold(r.out.G().User)+" ", r.out.Dim("…")+" "
		} else if r.editor.Interactive() && !r.opts.Quiet && r.cfg.REPL.ShowStatusBar {
			r.out.Println(r.out.Dim(truncateText(r.statusLine(), r.editor.Width()-1)))
		}
		var input string
		var err error
		if len(r.queued) > 0 {
			// A message typed while the last task ran.
			input, r.queued = r.queued[0], r.queued[1:]
			r.out.Println(r.echoPrompt(input, true))
		} else {
			input, err = r.editor.ReadPromptContext(ctx, prompt, cont)
			if err == nil && r.editor.frame != nil {
				// The box echoes the prompt followed by a blank line.
				r.screen.markBlank()
			}
		}
		if err != nil {
			if errors.Is(err, io.EOF) {
				if r.editor.Interactive() {
					r.out.Println("Goodbye.")
				}
				return nil
			}
			if ctx.Err() != nil {
				// Stopped (SIGTERM) while waiting at the prompt: the editor
				// has already restored the terminal.
				return nil
			}
			if errors.Is(err, ErrInterrupted) {
				r.out.Println(r.out.Dim("^C · /exit or Ctrl+D to quit"))
				continue
			}
			return err
		}

		trimmed := strings.TrimSpace(input)
		if trimmed == "" {
			continue
		}
		r.history.Add(trimmed)

		// "!command" runs a shell command in the project, like a terminal.
		if strings.HasPrefix(trimmed, "!") {
			r.runShell(ctx, strings.TrimSpace(trimmed[1:]))
			continue
		}

		// Natural-language prompts never trigger slash commands unless they
		// explicitly begin with "/".
		if strings.HasPrefix(trimmed, "/") {
			if exit := r.handleSlashCommand(ctx, trimmed); exit {
				return nil
			}
			continue
		}

		// A lone command word without its slash ("exit", "Doctor") is a
		// slip, not a task: say which command it names instead of spending
		// the provider's quota on one word. Nothing is run.
		if name := bareSlashCommand(trimmed); name != "" {
			r.out.Println(r.out.Dim(fmt.Sprintf("Did you mean %s? Commands start with \"/\". To send %q to the agent, add more words.", name, trimmed)))
			continue
		}

		r.executeTask(ctx, trimmed)
	}
}

// bareSlashCommand returns the slash command that input names when input is
// a single word equal, in any letter case, to a command without its "/".
func bareSlashCommand(input string) string {
	if input == "" || strings.ContainsAny(input, " \t\r\n/") {
		return ""
	}
	want := "/" + strings.ToLower(input)
	for _, c := range slashCommands {
		if c.cmd == want {
			return c.cmd
		}
	}
	return ""
}

// refreshProviders asks every provider CLI again (an explicit status
// check never reuses a remembered sign-in); tasks then reuse the result.
func (r *REPL) refreshProviders(ctx context.Context) {
	r.engine.ForgetAuth()
	r.statuses = r.engine.DetectProviders(ctx, true)
}

// executeTask runs a natural-language prompt through the existing orchestrator
// pipeline, preserving per-provider session continuity and isolating Ctrl+C
// cancellation to the running task so the REPL returns to its prompt cleanly.
// It returns the run's error (nil when the task ran to completion).
func (r *REPL) executeTask(parentCtx context.Context, task string) error {
	taskCtx, cancel := context.WithCancel(parentCtx)
	defer cancel()

	// Catch Ctrl+C during task execution so we cancel the running agent without
	// terminating the interactive shell.
	sigCh := make(chan os.Signal, 1)
	signal.Notify(sigCh, os.Interrupt, syscall.SIGTERM)
	stopSig := make(chan struct{})
	go func() {
		select {
		case <-sigCh:
			cancel()
		case <-stopSig:
		case <-taskCtx.Done():
		}
	}()
	defer func() {
		signal.Stop(sigCh)
		close(stopSig)
	}()

	rep0 := NewTaskReporter(r.out, r.opts.Quiet, r.opts.Verbose)
	r.engine.Out = rep0
	var dk *dock
	// finishDock stops the dock and gives the terminal its input mode back.
	// It is deferred too, so a panic in the run never leaves the terminal
	// in key-at-a-time mode with the box drawn.
	finishDock := func() (queued []string, draft string) {
		if dk == nil {
			return nil, ""
		}
		d := dk
		dk = nil
		d.finish()
		r.screen.detach()
		return d.take()
	}
	defer func() {
		rep0.StopActivity()
		finishDock()
	}()
	if r.editor.frame != nil && !r.opts.Quiet {
		// The input box stays below the output while the task runs.
		dk = newDock(r.out, r.editor.Height)
		if r.cfg.REPL.ShowStatusBar {
			dk.footer = r.savingsLine
		}
		rep0.SetActivity(dk.setLabel)
		r.screen.attach(dk)
		dk.run(r.editor.inFile, r.editor.ttyReader, r.screen.redraw, cancel)
	} else if r.editor.Interactive() {
		rep0.StartActivity()
	}
	preTurn := capturePreTurn(taskCtx, r.engine.Git)

	runOpts := orchestrator.RunOptions{
		Task:             task,
		ProviderSessions: cloneStringMap(r.activeSessions),
		ModelOverrides:   cloneStringMap(r.modelOverrides),
		ProviderAccounts: cloneStringMap(r.providerAccounts),
		EffortOverride:   r.effortOverride,
		Routing:          r.routing,
		Permission:       r.permOverride,
		// A bypass mode is either the user's own configured policy (a
		// project config cannot set it) or was chosen with /mode.
		ConfirmFull: provider.IsBypass(r.mode()),
	}
	switch r.providerMode {
	case "claude", "antigravity":
		runOpts.Agent = r.providerMode
	case "manual":
		runOpts.Mode = config.ModeManual
	case "auto":
		if r.cfg.General.RoutingMode == config.ModeCrossReview {
			runOpts.Mode = config.ModeCrossReview
		} else {
			runOpts.Mode = config.ModeAuto
		}
	}

	rep, err := r.engine.Run(taskCtx, runOpts)
	rep0.StopActivity()
	if dk != nil {
		queued, draft := finishDock()
		if taskCtx.Err() != nil {
			// Stopped: nothing is sent; what was typed comes back in the input.
			queued = append(queued, draft)
			r.editor.SetDraft(strings.TrimSpace(strings.Join(queued, "\n")))
		} else {
			r.queued = append(r.queued, queued...)
			r.editor.SetDraft(draft)
		}
	}
	if rep != nil && rep.Session != "" && rep.ProviderSession != "" && rep.Decision.Primary != "" {
		r.activeSessions[account.IdentityKey(rep.Decision.Primary, rep.Account)] = rep.Session
	}
	if rep != nil && len(rep.ChangedFiles) > 0 {
		if u := buildTurnUndo(context.Background(), r.engine.Git, preTurn, task, rep.ChangedFiles); u != nil {
			r.lastUndo = u
		}
	}
	if rep != nil {
		r.saved.add(rep.Estimated, rep.Reported)
		r.renderer.RunSummary(rep)
	}
	if err != nil {
		if errors.Is(taskCtx.Err(), context.Canceled) {
			r.out.Warn("Task canceled.")
		} else {
			r.out.Error(err.Error())
		}
		r.out.Println()
	}
	if err == nil {
		err = taskCtx.Err()
	}
	return err
}

func cloneStringMap(m map[string]string) map[string]string {
	if len(m) == 0 {
		return nil
	}
	out := make(map[string]string, len(m))
	for k, v := range m {
		out[k] = v
	}
	return out
}

// ActiveSession returns the tracked ROrchestrator session ID of a provider's
// current execution identity (exposed for diagnostics and testing).
func (r *REPL) ActiveSession(providerName string) string {
	return r.activeSessions[r.sessionKey(providerName)]
}

// ProviderMode returns the active interactive provider selection ("auto",
// "claude", or "antigravity").
func (r *REPL) ProviderMode() string {
	return r.providerMode
}
