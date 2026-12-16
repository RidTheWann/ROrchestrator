package cli

import (
	"context"
	"errors"
	"fmt"
	"strings"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/checkpoint"
	"github.com/RidTheWann/ROrchestrator/internal/config"
	"github.com/RidTheWann/ROrchestrator/internal/orchestrator"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/rules"
	"github.com/RidTheWann/ROrchestrator/internal/ui"
)

func (a *App) cmdCompete(ctx context.Context, args []string) error {
	fs := a.newFlags("compete", `compete [options] "<task>"`)
	applyChoice := fs.String("apply", "", "Automatically apply winning or named candidate: best|claude|antigravity")
	noVerify := fs.Bool("no-verify", false, "Skip project verification checks inside arena worktrees or sandboxes")
	isolation := fs.String("isolation", "", "How each agent is isolated: auto (worktree in a git repository, otherwise a copy) | worktree | copy (default: arena.isolation)")
	copyMode := fs.Bool("copy", false, "Run the arena on copies of the project folder instead of git worktrees (no git needed; same as --isolation copy)")
	yes := fs.Bool("yes", false, "Confirm running both agents under a bypass permission policy (required for bypass/ultra in non-interactive use)")
	pos, err := parse(fs, args)
	if err != nil {
		return err
	}
	task := strings.TrimSpace(strings.Join(pos, " "))
	if task == "" {
		return usagef("missing task description (usage: %s compete \"<task>\")", a.binaryName())
	}
	if *applyChoice != "" && *applyChoice != "best" && *applyChoice != "claude" && *applyChoice != "antigravity" {
		return usagef("invalid --apply %q (use best, claude, or antigravity)", *applyChoice)
	}
	if *copyMode {
		if *isolation != "" && *isolation != config.ArenaCopy {
			return usagef("--copy cannot be combined with --isolation %s", *isolation)
		}
		*isolation = config.ArenaCopy
	}
	switch *isolation {
	case "", config.ArenaAuto, config.ArenaWorktree, config.ArenaCopy:
	default:
		return usagef("invalid --isolation %q (use auto, worktree, or copy)", *isolation)
	}

	root, cfg, err := a.load(ctx)
	if err != nil {
		return err
	}
	confirm := *yes
	if perm := cfg.Permissions.Policy; provider.IsBypass(perm) && !confirm {
		if confirmInteractive(a, a.out.Yellow(bypassWarning(perm))) {
			confirm = true
		}
	}
	eng := a.engine(ctx, root, cfg)
	rep, err := eng.Compete(ctx, orchestrator.CompeteOptions{
		Task:        task,
		NoVerify:    *noVerify,
		Apply:       *applyChoice,
		Isolation:   *isolation,
		ConfirmFull: confirm,
	})
	if a.jsonOut {
		_ = a.printJSON(rep)
		return err
	}
	if err != nil {
		// A refused auto-apply still has a scorecard worth showing.
		if errors.Is(err, orchestrator.ErrVerificationFailed) && rep != nil && len(rep.Candidates) > 0 {
			a.printCompeteReport(rep)
		}
		return err
	}
	a.printCompeteReport(rep)
	return nil
}

func (a *App) printCompeteReport(rep *orchestrator.CompeteReport) {
	a.out.Section(fmt.Sprintf("Dual-Agent Arena Scorecard (%s)", rep.Duration.Round(100*time.Millisecond)))
	if rep.Isolation != "" {
		a.out.Println(a.out.Dim("Isolation: " + orchestrator.IsolationLabel(rep.Isolation)))
	}
	rows := [][]string{{"PROVIDER", "STATUS", "SCORE", "CHECKS", "FILES", "DIFF", "DURATION"}}
	for _, c := range rep.Candidates {
		checks := "—"
		if c.Verification != nil {
			checks = fmt.Sprintf("%d/%d ok", c.Verification.Ran-c.Verification.Failed, c.Verification.Ran)
		}
		provLabel := c.Provider
		if c.Provider == rep.Winner {
			provLabel = a.out.Green("★ " + c.Provider)
		}
		rows = append(rows, []string{
			provLabel,
			orchestrator.StatusLabel(c.Status),
			fmt.Sprintf("%d", c.Score),
			checks,
			fmt.Sprintf("%d", len(c.ChangedFiles)),
			fmt.Sprintf("%d lines", c.DiffLines),
			c.Duration.Round(100 * time.Millisecond).String(),
		})
	}
	a.out.Rows(rows)
	a.out.Println()
	if rep.Winner != "" {
		a.out.Println(a.out.Bold("Winner: ") + a.out.Green(rep.Winner) + " — " + rep.WinnerReason)
	} else {
		a.out.Warn("No competitor produced a winning change set.")
	}
	if rep.Applied != "" {
		a.out.Println(a.out.Green(fmt.Sprintf("Applied %s solution into your working tree.", rep.Applied)))
		if rep.Backup != nil {
			a.out.Println(a.out.Dim("  Originals of the replaced files were saved in " + rep.Backup.Dir))
		}
	} else if rep.Winner != "" {
		a.out.Println(a.out.Dim("Tip: re-run with `--apply best` (or use `/compete` + `/apply` inside `RO`) to apply a winner directly."))
	}
}

func (a *App) cmdPlan(ctx context.Context, args []string) error {
	fs := a.newFlags("plan", `plan [--agent claude|antigravity] [--critique] "<task>"`)
	agent := fs.String("agent", a.agent, "Provider to draft the plan (claude|antigravity)")
	critique := fs.Bool("critique", false, "Ask the other signed-in provider to critique the plan read-only")
	pos, err := parse(fs, args)
	if err != nil {
		return err
	}
	task := strings.TrimSpace(strings.Join(pos, " "))
	if task == "" {
		return usagef("missing task description (usage: %s plan [--critique] \"<task>\")", a.binaryName())
	}
	if *agent != "" && *agent != "claude" && *agent != "antigravity" {
		return usagef("invalid --agent %q (use claude or antigravity)", *agent)
	}

	root, cfg, err := a.load(ctx)
	if err != nil {
		return err
	}
	eng := a.engine(ctx, root, cfg)
	rep, err := eng.Plan(ctx, orchestrator.PlanOptions{
		Task:     task,
		Agent:    *agent,
		Critique: *critique,
	})
	if a.jsonOut {
		_ = a.printJSON(rep)
		return err
	}
	if err != nil {
		return err
	}
	a.out.Section(fmt.Sprintf("Implementation Plan (%s, read-only)", rep.Planner))
	a.out.Println(rep.Plan)
	if rep.Critique != "" {
		a.out.Println()
		a.out.Section(fmt.Sprintf("Independent Critique (%s, read-only)", rep.Critic))
		a.out.Println(rep.Critique)
	}
	a.out.Println()
	a.out.Println(a.out.Dim(fmt.Sprintf("Completed in %s (zero files modified).", rep.Duration.Round(100*time.Millisecond))))
	return nil
}

func (a *App) cmdRules(ctx context.Context, args []string) error {
	fs := a.newFlags("rules", "rules [--json]")
	if _, err := parse(fs, args); err != nil {
		return err
	}
	root, _, err := a.load(ctx)
	if err != nil {
		return err
	}
	loaded := rules.Load(root)
	if a.jsonOut {
		return a.printJSON(map[string]any{
			"candidates": rules.CandidateFiles,
			"loaded":     loaded,
		})
	}
	a.out.Section("Unified Project Rules (shared across Claude Code & Antigravity)")
	if len(loaded) == 0 {
		a.out.Println("  No project rule files found.")
		a.out.Println("  " + a.out.Dim("Create any of: "+strings.Join(rules.CandidateFiles, ", ")))
		return nil
	}
	rows := [][]string{{"FILE", "SIZE", "REDACTED", "INJECTION FLAGS", "SHA-256"}}
	for _, f := range loaded {
		rows = append(rows, []string{
			f.Path,
			fmt.Sprintf("%s B", ui.Num(int64(f.Bytes))),
			yesNo(f.Redacted),
			fmt.Sprintf("%d", len(f.Findings)),
			shortID(f.SHA256),
		})
	}
	a.out.Rows(rows)
	return nil
}

func (a *App) cmdCheckpoint(ctx context.Context, args []string) error {
	if len(args) == 0 {
		args = []string{"list"}
	}
	sub := strings.ToLower(args[0])
	rest := args[1:]

	root, cfg, err := a.load(ctx)
	if err != nil {
		return err
	}
	eng := a.engine(ctx, root, cfg)
	st := checkpoint.Open(root)

	switch sub {
	case "create", "save":
		name := strings.TrimSpace(strings.Join(rest, " "))
		cp, err := eng.CreateCheckpoint(ctx, name, nil)
		if err != nil {
			return err
		}
		if a.jsonOut {
			return a.printJSON(cp)
		}
		label := cp.ID
		if cp.Name != "" {
			label += " (" + cp.Name + ")"
		}
		a.out.Println(a.out.Green("Saved checkpoint ") + label + fmt.Sprintf(" — %d dirty/untracked file(s) captured.", len(cp.Files)))
		if cp.Session != nil {
			a.out.Println("  " + a.out.Dim("Linked to "+cp.Session.Describe()))
		}
		if len(cp.Skipped) > 0 {
			a.out.Println("  Not captured (too large, symlink or unreadable; restore leaves them as they are): " + strings.Join(cp.Skipped, ", "))
		}
		return nil

	case "list", "ls":
		list, err := st.List()
		if err != nil {
			return err
		}
		if a.jsonOut {
			return a.printJSON(list)
		}
		if len(list) == 0 {
			a.out.Println("No checkpoints saved. Run `RO checkpoint create [name]` to capture one.")
			return nil
		}
		a.out.Section("Workspace Checkpoints")
		rows := [][]string{{"ID", "NAME", "FILES", "BRANCH", "CREATED", "SESSION"}}
		for _, cp := range list {
			name := cp.Name
			if name == "" {
				name = "—"
			}
			rows = append(rows, []string{
				cp.ID,
				name,
				fmt.Sprintf("%d", len(cp.Files)),
				cp.Branch,
				cp.CreatedAt.Local().Format("2006-01-02 15:04"),
				checkpointSession(cp.Session),
			})
		}
		a.out.Rows(rows)
		return nil

	case "restore":
		if len(rest) == 0 {
			return usagef("usage: %s checkpoint restore <id|name>", a.binaryName())
		}
		cp, err := st.Find(rest[0])
		if err != nil {
			return err
		}
		res, err := st.Restore(ctx, eng.Git, cp)
		if err != nil {
			return err
		}
		if a.jsonOut {
			return a.printJSON(map[string]any{"checkpoint": cp.ID, "restored": res.Restored, "removed": res.Removed, "kept": res.Kept})
		}
		a.out.Println(a.out.Green(fmt.Sprintf("Restored checkpoint %s", cp.ID)))
		if cp.Session != nil {
			a.out.Println("  Taken during " + cp.Session.Describe())
			if cp.Session.Task != "" {
				a.out.Println("  Task: " + cp.Session.Task)
			}
		}
		if len(res.Restored) > 0 {
			a.out.Println("  Restored: " + strings.Join(res.Restored, ", "))
		}
		if len(res.Removed) > 0 {
			a.out.Println("  Removed:  " + strings.Join(res.Removed, ", "))
		}
		if len(res.Kept) > 0 {
			a.out.Println("  Left as is (not captured by the checkpoint): " + strings.Join(res.Kept, ", "))
		}
		return nil

	default:
		return usagef("unknown checkpoint subcommand %q (use create, list, or restore)", sub)
	}
}

// checkpointSession is the SESSION column of checkpoint lists.
func checkpointSession(r *checkpoint.SessionRef) string {
	if r == nil {
		return "—"
	}
	out := r.SessionID + " (" + r.Provider + ")"
	if r.Interrupted {
		out += " interrupted"
	}
	return out
}
