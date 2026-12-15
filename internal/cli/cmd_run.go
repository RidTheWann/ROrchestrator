package cli

import (
	"context"

	"fmt"
	"strings"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/account"
	"github.com/RidTheWann/ROrchestrator/internal/config"
	"github.com/RidTheWann/ROrchestrator/internal/orchestrator"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/session"
	"github.com/RidTheWann/ROrchestrator/internal/ui"
)

func (a *App) cmdRun(ctx context.Context, args []string) error {
	fs := a.newFlags("run", `run "task description" [options]`)
	agent := fs.String("agent", a.agent, "provider to use: claude | antigravity (default: automatic routing)")
	acct := fs.String("account", a.account, "registered account to use (implies its provider); see `accounts`")
	model := fs.String("model", "", "model to use (overrides automatic model selection; see `models`)")
	effort := fs.String("effort", "", "reasoning effort: low | medium | high | xhigh | max (overrides automatic effort)")
	routing := fs.String("routing", "", "model routing mode: manual | auto | model-auto | effort-auto (default: [router] mode)")
	mode := fs.String("mode", "", "routing mode: auto | claude | antigravity | manual | cross-review")
	dry := fs.Bool("dry-run", false, "show routing, selected context and the prompt without calling a provider")
	noVerify := fs.Bool("no-verify", false, "skip build/test/lint verification")
	noReview := fs.Bool("no-review", false, "skip independent review even if routing suggests it")
	cont := fs.Bool("continue", false, "resume the most recent compatible session for the routed provider")
	sess := fs.String("session", "", "resume a specific ROrchestrator session id (or prefix)")
	newSess := fs.Bool("new-session", false, "never reuse a session (overrides session.auto_reuse)")
	perm := fs.String("permission", "", "override permission policy: read-only | edit | full")
	isolate := fs.Bool("isolate", false, "run in a new git worktree on a separate branch")
	yes := fs.Bool("yes", false, "confirm potentially dangerous settings (required for --permission full in non-interactive use)")
	showPrompt := fs.Bool("show-prompt", false, "with --dry-run, print the full prompt")
	pos, err := parse(fs, args)
	if err != nil {
		return err
	}
	task := strings.TrimSpace(strings.Join(pos, " "))
	if task == "" {
		return usagef("missing task description: rorch run \"<task>\"")
	}
	if *agent != "" && *agent != "claude" && *agent != "antigravity" {
		return usagef("--agent must be claude or antigravity")
	}
	if *effort != "" && !config.ValidEffort(*effort) {
		return usagef("--effort must be low, medium, high, xhigh or max")
	}
	if *routing != "" && !orchestrator.ValidRoutingMode(*routing) {
		return usagef("--routing must be manual, auto, model-auto or effort-auto")
	}
	if *model != "" && *agent == "" && *acct == "" {
		return usagef("--model needs --agent (or --account): model names differ between providers")
	}
	if *perm != "" && *perm != config.PolicyReadOnly && *perm != config.PolicyEdit && *perm != config.PolicyFull {
		return usagef("--permission must be read-only, edit or full")
	}
	if *mode == "cross-agent" {
		*mode = config.ModeCrossReview
	}
	root, cfg, err := a.load(ctx)
	if err != nil {
		return err
	}
	opts := orchestrator.RunOptions{Task: task, Agent: *agent, Mode: *mode, DryRun: *dry, NoVerify: *noVerify,
		NoReview: *noReview, Continue: *cont, SessionID: *sess, NewSession: *newSess, Permission: *perm,
		Isolate: *isolate, ConfirmFull: *yes, Account: *acct, EffortOverride: *effort, Routing: *routing}
	if *model != "" {
		prov := *agent
		if prov == "" {
			if reg, _, err := account.OpenDefault(); err == nil {
				if ac, err := reg.Get(*acct); err == nil {
					prov = ac.Provider
				}
			}
		}
		if prov == "" {
			return fmt.Errorf("unknown account %q", *acct)
		}
		opts.ModelOverrides = map[string]string{prov: *model}
	}
	return a.execRun(ctx, root, cfg, opts, *showPrompt)
}

func (a *App) execRun(ctx context.Context, root string, cfg *config.Loaded, opts orchestrator.RunOptions, showPrompt bool) error {
	if (opts.Permission == config.PolicyFull || cfg.Permissions.Policy == config.PolicyFull) && !opts.ConfirmFull && !opts.DryRun {
		if confirmInteractive(a, a.out.Yellow("Permission policy \"full\" lets the agent run any command without approval.")) {
			opts.ConfirmFull = true
		}
	}
	eng := a.engine(ctx, root, cfg)
	if !a.jsonOut && !a.quiet {
		a.out.Title("ROrchestrator")
	}
	rep, err := eng.Run(ctx, opts)
	if a.jsonOut {
		if jerr := a.printJSON(rep); jerr != nil {
			return jerr
		}
		if err != nil {
			a.errOut.Error(err.Error())
			return fmt.Errorf("%w: %w", err, errReported)
		}
		return nil
	}
	if rep != nil {
		a.printRunReport(rep, showPrompt)
	}
	return err
}

func (a *App) printRunReport(rep *orchestrator.RunReport, showPrompt bool) {
	p := a.out
	p.Flush()
	p.Println()
	if rep.Status == orchestrator.StatusDryRun {
		a.printDryRun(rep, showPrompt)
		return
	}
	p.Section("Summary")
	statusWord := orchestrator.StatusLabel(rep.Status)
	d := rep.Decision
	rows := [][]string{
		{"Status", p.Badge(statusWord)},
		{"Task type", fmt.Sprintf("%s (%s complexity, %s risk)", d.Type, d.Complexity, d.Risk)},
		{"Agent", fmt.Sprintf("%s — %s, %s", d.Primary, d.Role, d.Permission)},
	}
	if rep.Decision.ProviderReport != nil {
		rows = append(rows, []string{"Provider strategy", rep.Decision.ProviderReport.Strategy})
	}
	if rep.FailoverFrom != "" {
		fo := fmt.Sprintf("%s → %s", rep.FailoverFrom, d.Primary)
		if rep.FailoverReason != "" {
			fo += " (" + rep.FailoverReason + ")"
		}
		rows = append(rows, []string{"Failover", fo})
	}
	if rep.Account != "" {
		acc := rep.Account
		if rep.AccountReason != "" {
			acc += " (" + rep.AccountReason + ")"
		}
		rows = append(rows, []string{"Account", acc})
	}
	if r := rep.Route; r != nil {
		model, effort := r.Model, r.Effort
		if model == "" {
			model = "CLI default"
		}
		if effort == "" {
			effort = "not set"
		}
		rows = append(rows, []string{"Model", model + " (" + r.ModelSource + ")"}, []string{"Effort", effort + " (" + r.EffortSource + ", routing " + r.Mode + ")"})
	}
	if rep.Session != "" {
		rows = append(rows, []string{"Session", fmt.Sprintf("%s (provider %s)", rep.Session, shortID(rep.ProviderSession))})
	}
	if rep.WorktreeBranch != "" {
		rows = append(rows, []string{"Worktree", fmt.Sprintf("%s on branch %s", rep.WorkDir, rep.WorktreeBranch)})
	}
	if len(rep.ChangedFiles) > 0 {
		rows = append(rows, []string{"Changed files", strings.Join(limit(rep.ChangedFiles, 12), ", ")})
	}
	if line := orchestrator.VerificationLine(rep); line != "" {
		rows = append(rows, []string{"Verification", line})
	}
	if rep.FixAttempts > 0 {
		rows = append(rows, []string{"Fix attempts", fmt.Sprint(rep.FixAttempts)})
	}
	rows = append(rows, []string{"Invocations", fmt.Sprint(len(rep.Invocations))}, []string{"Duration", rep.Duration.Round(100 * time.Millisecond).String()})
	p.Rows(rows)
	if a.verbose {
		a.printProviderRouterBlock(rep)
		a.printRouterBlock(rep)
	}
	p.Println()
	a.printUsageBlock(rep)
	if v := rep.Verification; v != nil && v.Failed > 0 {
		p.Println()
		p.Section("Failing checks")
		p.Println(indent(v.FailureContext(), "  "))
		for _, r := range v.Results {
			if r.LogPath != "" && (r.Status == "failed" || r.Status == "error") {
				p.Println(p.Dim("  full log: " + r.LogPath))
			}
		}
	}
	// In normal mode agent text was already streamed live; repeat it only in
	// quiet mode, where streaming is suppressed but results must still show.
	if a.quiet && rep.Result != "" {
		p.Println()
		p.Section("Result")
		p.Println(indent(strings.TrimSpace(rep.Result), "  "))
	}
	if a.quiet && rep.ReviewText != "" {
		p.Println()
		p.Section("Independent review (" + rep.ReviewProvider + ")")
		p.Println(indent(strings.TrimSpace(rep.ReviewText), "  "))
	}
	if len(rep.Warnings) > 0 {
		p.Println()
		p.Section("Warnings")
		for _, w := range rep.Warnings {
			p.Println("  ! " + w)
		}
	}
	if rep.LogDir != "" {
		p.Println()
		p.Println(p.Dim("Run logs: " + rep.LogDir))
	}
}

func (a *App) printUsageBlock(rep *orchestrator.RunReport) {
	p := a.out
	p.Section("Tokens")
	u := rep.Reported
	if u.Reported {
		cr := "not reported"
		if u.CacheReadReported {
			cr = ui.Num(u.CacheReadTokens)
		}
		cw := "not reported"
		if u.CacheWriteReported {
			cw = ui.Num(u.CacheWriteTokens)
		}
		line := fmt.Sprintf("input %s · output %s · cache read %s · cache write %s", ui.Num(u.InputTokens), ui.Num(u.OutputTokens), cr, cw)
		if u.ThinkingReported && u.ThinkingTokens > 0 {
			line += " · thinking " + ui.Num(u.ThinkingTokens)
		}
		if u.CostReported {
			line += fmt.Sprintf(" · cost $%.4f (as reported by CLI)", u.CostUSD)
		}
		p.Rows([][]string{{"Reported by provider", line}})
	} else {
		p.Rows([][]string{{"Reported by provider", "not reported"}})
	}
	e := rep.Estimated
	p.Rows([][]string{{"Estimated (local)", fmt.Sprintf("prompt ≈%s · context ≈%s of ≈%s relevant · dedup −%s · compression −%s",
		ui.Num(int64(e.PromptTokens)), ui.Num(int64(e.ContextTokens)), ui.Num(int64(e.CandidateTokens)),
		ui.Num(int64(e.DedupRemovedTokens)), ui.Num(int64(e.CompressionSavedTokens)))}})
}

func (a *App) printDryRun(rep *orchestrator.RunReport, showPrompt bool) {
	p := a.out
	d := rep.Decision
	p.Section("Routing (dry run, no provider called)")
	rows := [][]string{
		{"Task type", fmt.Sprintf("%s (%s complexity, %s risk)", d.Type, d.Complexity, d.Risk)},
		{"Agent", fmt.Sprintf("%s — %s, %s", d.Primary, d.Role, d.Permission)},
		{"Review", yesNo(d.Review) + reviewer(d.Reviewer)},
	}
	p.Rows(rows)
	for _, r := range append(d.Signals, d.Reasons...) {
		p.Println(p.Dim("  · " + r))
	}
	a.printProviderRouterBlock(rep)
	a.printRouterBlock(rep)
	p.Println()
	a.printSelection(rep)
	p.Println()
	p.Rows([][]string{{"Prompt size", fmt.Sprintf("≈%s tokens (estimate)", ui.Num(int64(rep.Estimated.PromptTokens)))}})
	if showPrompt {
		p.Println()
		p.Section("Prompt")
		p.Println(rep.Prompt)
	} else {
		p.Println(p.Dim("  add --show-prompt to print the full prompt"))
	}
}

func reviewer(r string) string {
	if r == "" {
		return ""
	}
	return " (" + r + ")"
}

func (a *App) printSelection(rep *orchestrator.RunReport) {
	p := a.out
	sel := rep.Selection
	p.Section(fmt.Sprintf("Context (%d of %d files considered relevant)", len(sel.Files), sel.FilesConsidered))
	if len(sel.Files) == 0 {
		p.Println("  no relevant files found; the agent will explore the repository itself")
	}
	var rows [][]string
	for _, f := range sel.Files {
		rows = append(rows, []string{f.Path, f.Mode, fmt.Sprintf("≈%d tok", f.Tokens), strings.Join(f.Reasons, "; ")})
	}
	p.Rows(rows)
	p.Println(p.Dim(fmt.Sprintf("  included ≈%s tokens of ≈%s for the relevant files in full (≈%s for the whole project); estimates",
		ui.Num(int64(sel.SelectedTokens)), ui.Num(int64(sel.CandidateTokens)), ui.Num(int64(sel.ProjectTokens)))))
	for _, f := range sel.InjectionFindings {
		p.Warn(fmt.Sprintf("suspicious text in %s:%d: %q", f.Source, f.Line, f.Match))
	}
}

func (a *App) cmdReview(ctx context.Context, args []string) error {
	fs := a.newFlags("review", "review [paths...] [options]")
	mode := fs.String("mode", "", "cross-agent: review with a different provider than the one that made the changes")
	agent := fs.String("agent", a.agent, "reviewer provider: claude | antigravity")
	base := fs.String("base", "", "git ref to diff against (default: HEAD)")
	pos, err := parse(fs, args)
	if err != nil {
		return err
	}
	if *mode != "" && *mode != "cross-agent" && *mode != "single" {
		return usagef("--mode must be cross-agent or single")
	}
	root, cfg, err := a.load(ctx)
	if err != nil {
		return err
	}
	eng := a.engine(ctx, root, cfg)
	if !a.jsonOut && !a.quiet {
		a.out.Title("ROrchestrator review")
	}
	rep, err := eng.Review(ctx, orchestrator.ReviewOptions{Agent: *agent, CrossMode: *mode == "cross-agent", Base: *base, Paths: pos})
	if a.jsonOut {
		if jerr := a.printJSON(rep); jerr != nil {
			return jerr
		}
		return err
	}
	if err != nil {
		return err
	}
	a.out.Flush()
	a.out.Println()
	if a.quiet {
		a.out.Section("Findings (" + rep.ReviewProvider + ", read-only)")
		a.out.Println(indent(strings.TrimSpace(rep.ReviewText), "  "))
		a.out.Println()
	}
	a.printUsageBlock(rep)
	return nil
}

func (a *App) cmdSession(ctx context.Context, args []string) error {
	if len(args) == 0 {
		args = []string{"list"}
	}
	sub, rest := args[0], args[1:]
	root, cfg, err := a.load(ctx)
	if err != nil {
		return err
	}
	st := session.Open(root)
	switch sub {
	case "list":
		fs := a.newFlags("session list", "session list")
		if _, err := parse(fs, rest); err != nil {
			return err
		}
		all, err := st.List()
		if err != nil {
			return err
		}
		if a.jsonOut {
			return a.printJSON(all)
		}
		if len(all) == 0 {
			a.out.Println("No sessions yet.")
			return nil
		}
		rows := [][]string{{a.out.Bold("ID"), a.out.Bold("PROVIDER"), a.out.Bold("TURNS"), a.out.Bold("UPDATED"), a.out.Bold("TASK")}}
		for _, s := range all {
			task := ""
			if len(s.Turns) > 0 {
				task = provider.Truncate(s.Turns[0].Task, 60)
			}
			rows = append(rows, []string{s.ID, s.Provider, fmt.Sprint(len(s.Turns)), s.UpdatedAt.Local().Format("2006-01-02 15:04"), task})
		}
		a.out.Rows(rows)
		return nil
	case "show":
		if len(rest) != 1 {
			return usagef("usage: rorch session show <id>")
		}
		s, err := st.Get(rest[0])
		if err != nil {
			return err
		}
		if a.jsonOut {
			return a.printJSON(s)
		}
		a.out.Rows([][]string{{"ID", s.ID}, {"Provider", s.Provider}, {"Provider session", s.ProviderSessionID},
			{"Branch", s.Branch}, {"Work dir", s.WorkDir}, {"Created", s.CreatedAt.Local().Format(time.RFC1123)},
			{"Context chunks sent", fmt.Sprint(len(s.SentChunks))}, {"Files touched", strings.Join(limit(s.State.FilesTouched, 10), ", ")}})
		for _, t := range s.Turns {
			a.out.Println(fmt.Sprintf("  %s  %-9s %-7s %s", t.At.Local().Format("01-02 15:04"), t.Role, orchestrator.StatusLabel(t.Status), provider.Truncate(t.Task, 70)))
		}
		return nil
	case "resume":
		fs := a.newFlags("session resume", `session resume <id> ["follow-up task"]`)
		noVerify := fs.Bool("no-verify", false, "skip verification")
		yes := fs.Bool("yes", false, "confirm dangerous settings")
		pos, err := parse(fs, rest)
		if err != nil {
			return err
		}
		if len(pos) < 1 {
			return usagef("usage: rorch session resume <id> [\"follow-up task\"]")
		}
		s, err := st.Get(pos[0])
		if err != nil {
			return err
		}
		task := strings.TrimSpace(strings.Join(pos[1:], " "))
		if task == "" {
			task = "Continue the previous task: " + s.State.Task
		}
		opts := orchestrator.RunOptions{Task: task, Agent: s.Provider, SessionID: s.ID, NoVerify: *noVerify, ConfirmFull: *yes}
		return a.execRun(ctx, root, cfg, opts, false)
	}
	return usagef("unknown session subcommand %q (list | show | resume)", sub)
}

func indent(s, prefix string) string {
	return prefix + strings.ReplaceAll(s, "\n", "\n"+prefix)
}

func limit(s []string, n int) []string {
	if len(s) <= n {
		return s
	}
	return append(append([]string{}, s[:n]...), fmt.Sprintf("… (+%d)", len(s)-n))
}

// printProviderRouterBlock prints the [RO PROVIDER ROUTER] decision report.
func (a *App) printProviderRouterBlock(rep *orchestrator.RunReport) {
	if rep.Decision.ProviderReport == nil {
		return
	}
	p := a.out
	p.Println()
	p.Println(p.Bold("[RO PROVIDER ROUTER]"))
	for _, l := range rep.Decision.ProviderReport.Summary() {
		p.Println("  " + l)
	}
}

// printRouterBlock prints the [RO ROUTER] model and thinking-effort decision.
func (a *App) printRouterBlock(rep *orchestrator.RunReport) {
	if rep.Route == nil {
		return
	}
	p := a.out
	p.Println()
	p.Println(p.Bold("[RO ROUTER]"))
	for _, l := range rep.Route.Summary() {
		p.Println("  " + l)
	}
}
