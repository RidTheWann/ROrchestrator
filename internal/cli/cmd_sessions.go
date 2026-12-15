package cli

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/config"
	"github.com/RidTheWann/ROrchestrator/internal/fsutil"
	"github.com/RidTheWann/ROrchestrator/internal/orchestrator"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/session"
)

// cmdSession implements `RO session|sessions <subcommand>`.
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
	case "list", "ls":
		return a.sessionList(st, rest)
	case "current":
		return a.sessionCurrent(ctx, root, cfg, st)
	case "show", "info":
		if len(rest) != 1 {
			return usagef("usage: RO sessions show <id>")
		}
		s, err := st.Get(rest[0])
		if err != nil {
			return err
		}
		return a.sessionShow(s)
	case "resume":
		fs := a.newFlags("session resume", `session resume <id> ["follow-up task"]`)
		noVerify := fs.Bool("no-verify", false, "skip verification")
		yes := fs.Bool("yes", false, "confirm dangerous settings")
		pos, err := parse(fs, rest)
		if err != nil {
			return err
		}
		if len(pos) < 1 {
			return usagef("usage: RO sessions resume <id> [\"follow-up task\"]")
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
	case "rename":
		if len(rest) < 2 {
			return usagef("usage: RO sessions rename <id> <title>")
		}
		s, err := st.Rename(rest[0], strings.Join(rest[1:], " "))
		if err != nil {
			return err
		}
		return a.sessionDone(s, fmt.Sprintf("Session %s renamed to %q.", s.ID, s.Title))
	case "note", "decision":
		if len(rest) < 2 {
			return usagef("usage: RO sessions note <id> \"decision or constraint\"")
		}
		s, err := st.AddDecision(rest[0], strings.Join(rest[1:], " "))
		if err != nil {
			return err
		}
		return a.sessionDone(s, fmt.Sprintf("Recorded on session %s (%d decisions).", s.ID, len(s.State.Decisions)))
	case "archive":
		fs := a.newFlags("session archive", "session archive [--undo] <id>")
		undo := fs.Bool("undo", false, "restore an archived session")
		pos, err := parse(fs, rest)
		if err != nil {
			return err
		}
		if len(pos) != 1 {
			return usagef("usage: RO sessions archive [--undo] <id>")
		}
		s, err := st.Archive(pos[0], !*undo)
		if err != nil {
			return err
		}
		msg := fmt.Sprintf("Session %s archived: hidden from lists and never resumed automatically (RO sessions archive --undo %s).", s.ID, s.ID)
		if *undo {
			msg = fmt.Sprintf("Session %s restored.", s.ID)
		}
		return a.sessionDone(s, msg)
	case "export":
		return a.sessionExport(st, rest)
	case "delete", "rm":
		fs := a.newFlags("session delete", "session delete <id> [--yes]")
		yes := fs.Bool("yes", false, "delete without asking")
		pos, err := parse(fs, rest)
		if err != nil {
			return err
		}
		if len(pos) != 1 {
			return usagef("usage: RO sessions delete <id> [--yes]")
		}
		s, err := st.Get(pos[0])
		if err != nil {
			return err
		}
		if !*yes && !confirmInteractive(a, fmt.Sprintf("Delete session %s (%s, %d turns)? Its history cannot be recovered.", s.ID, s.Provider, len(s.Turns))) {
			return usagef("not deleted: confirm with --yes (RO sessions delete %s --yes)", s.ID)
		}
		if err := st.Delete(s.ID); err != nil {
			return err
		}
		if a.jsonOut {
			return a.printJSON(map[string]any{"deleted": s.ID})
		}
		a.out.Println("Deleted session " + s.ID + ".")
		return nil
	case "transfer":
		fs := a.newFlags("session transfer", `session transfer <id> --to <provider> [--account ID] [--reason TEXT] ["task"]`)
		to := fs.String("to", "", "target provider")
		acct := fs.String("account", "", "target account (must belong to the target provider)")
		reason := fs.String("reason", "", "why the work moves (recorded on both sessions)")
		noVerify := fs.Bool("no-verify", false, "skip verification of the follow-up task")
		yes := fs.Bool("yes", false, "confirm dangerous settings")
		pos, err := parse(fs, rest)
		if err != nil {
			return err
		}
		if len(pos) < 1 || *to == "" {
			return usagef("usage: RO sessions transfer <id> --to <provider> [\"task\"]")
		}
		if *to == "agy" {
			*to = "antigravity"
		}
		e := a.engine(ctx, root, cfg)
		dst, err := e.TransferSession(orchestrator.TransferOptions{SessionID: pos[0], To: *to, Account: *acct, Reason: *reason})
		if err != nil {
			return err
		}
		task := strings.TrimSpace(strings.Join(pos[1:], " "))
		if task == "" {
			if a.jsonOut {
				return a.printJSON(dst)
			}
			a.out.Println(fmt.Sprintf("Created session %s on %s from %s session %s.", dst.ID, dst.Identity(), dst.Transfer.FromProvider, dst.Transfer.FromSession))
			a.out.Println(a.out.Dim("  The native " + dst.Transfer.FromProvider + " conversation stays where it is; " + *to + " starts a new native session and receives a"))
			a.out.Println(a.out.Dim("  compact session context package (task, decisions, pending work, files, verification) on the first task."))
			a.out.Println(a.out.Dim(fmt.Sprintf("  Continue with: RO sessions resume %s \"<task>\"", dst.ID)))
			return nil
		}
		opts := orchestrator.RunOptions{Task: task, Agent: dst.Provider, SessionID: dst.ID, NoVerify: *noVerify, ConfirmFull: *yes}
		return a.execRun(ctx, root, cfg, opts, false)
	case "recover":
		marked := st.RecoverInterrupted(cfg.Session.InterruptedAfterOr(cfg.Execution.Timeout.Duration))
		if a.jsonOut {
			return a.printJSON(map[string]any{"interrupted": marked})
		}
		if len(marked) == 0 {
			a.out.Println("No unfinished executions found.")
		}
		for _, s := range marked {
			a.out.Warn(fmt.Sprintf("session %s: execution %s never finished; marked interrupted", s.ID, s.LastExecution.RunID))
		}
		return nil
	}
	return usagef("unknown session subcommand %q (list | current | show | resume | rename | note | archive | export | delete | transfer | recover)", sub)
}

func (a *App) sessionDone(s *session.Session, msg string) error {
	if a.jsonOut {
		return a.printJSON(s)
	}
	a.out.Println(msg)
	return nil
}

func (a *App) sessionList(st *session.Store, rest []string) error {
	fs := a.newFlags("session list", "session list [--all] [--provider ID] [--limit N]")
	all := fs.Bool("all", false, "include archived sessions")
	prov := fs.String("provider", "", "only sessions of one provider")
	limitN := fs.Int("limit", 50, "show at most N sessions (0 = all)")
	if _, err := parse(fs, rest); err != nil {
		return err
	}
	sessions, probs, err := st.Scan()
	if err != nil {
		return err
	}
	var shown []*session.Session
	for _, s := range sessions {
		if (!*all && s.Status == session.StatusArchived) || (*prov != "" && s.Provider != *prov) {
			continue
		}
		shown = append(shown, s)
	}
	if *limitN > 0 && len(shown) > *limitN {
		shown = shown[:*limitN]
	}
	if a.jsonOut {
		if shown == nil {
			shown = []*session.Session{}
		}
		return a.printJSON(shown)
	}
	if len(shown) == 0 {
		a.out.Println("No sessions yet.")
	} else {
		rows := [][]string{{a.out.Bold("ID"), a.out.Bold("PROVIDER"), a.out.Bold("STATUS"), a.out.Bold("TURNS"), a.out.Bold("UPDATED"), a.out.Bold("TITLE / TASK")}}
		for _, s := range shown {
			rows = append(rows, []string{s.ID, s.Identity(), statusLabel(s), fmt.Sprint(len(s.Turns)), s.UpdatedAt.Local().Format("2006-01-02 15:04"), provider.Truncate(s.DisplayTitle(), 50)})
		}
		a.out.Rows(rows)
	}
	for _, p := range probs {
		kind := "unreadable"
		if p.Corrupt {
			kind = "corrupt"
		}
		a.out.Warn(fmt.Sprintf("%s session record %s skipped: %s", kind, p.File, p.Err))
	}
	return nil
}

func statusLabel(s *session.Session) string {
	switch s.Status {
	case "", session.StatusActive:
		if s.PendingTransfer() {
			return "transfer"
		}
		return "active"
	case session.StatusNativeMissing:
		return "native lost"
	}
	return string(s.Status)
}

func (a *App) sessionCurrent(ctx context.Context, root string, cfg *config.Loaded, st *session.Store) error {
	e := a.engine(ctx, root, cfg)
	s, err := st.Current(session.Fingerprint(root, e.Remote))
	if err != nil {
		return err
	}
	if s == nil {
		if a.jsonOut {
			return a.printJSON(nil)
		}
		a.out.Println("No session in this project yet.")
		return nil
	}
	return a.sessionShow(s)
}

func (a *App) sessionShow(s *session.Session) error {
	if a.jsonOut {
		return a.printJSON(s)
	}
	rows := [][]string{{"ID", s.ID}}
	if s.Title != "" {
		rows = append(rows, []string{"Title", s.Title})
	}
	rows = append(rows,
		[]string{"Status", statusLabel(s)},
		[]string{"Owner", s.Identity()},
		[]string{"Native session", orNone(s.ProviderSessionID)},
		[]string{"Model / effort", orNone(s.Model) + " / " + orNone(s.Effort)},
		[]string{"Branch", s.Branch}, []string{"Work dir", s.WorkDir},
		[]string{"Created", s.CreatedAt.Local().Format(time.RFC1123)},
		[]string{"Context version", fmt.Sprint(s.ContextVersion)},
		[]string{"Context chunks sent", fmt.Sprint(len(s.SentChunks))},
		[]string{"Files touched", strings.Join(limit(s.State.FilesTouched, 10), ", ")},
	)
	if s.State.Task != "" {
		rows = append(rows, []string{"Task", provider.Truncate(s.State.Task, 100)})
	}
	if c := s.TaskClass; c != nil {
		rows = append(rows, []string{"Classification", strings.Trim(c.Category+" · "+c.Complexity+" complexity", " ·")})
	}
	if v := s.State.Verification; v != nil {
		res := fmt.Sprintf("%d ran, %d failed (%s)", v.Ran, v.Failed, v.At.Local().Format("Jan 02 15:04"))
		rows = append(rows, []string{"Verification", res})
	}
	if e := s.LastExecution; e != nil {
		state := e.Status
		if e.Interrupted {
			state = "INTERRUPTED"
		} else if e.FinishedAt.IsZero() {
			state = "running"
		}
		rows = append(rows, []string{"Last execution", fmt.Sprintf("%s %s (%s)", e.RunID, state, e.StartedAt.Local().Format("Jan 02 15:04"))})
	}
	if s.LastCheckpoint != "" {
		rows = append(rows, []string{"Last checkpoint", s.LastCheckpoint})
	}
	if s.ParentSessionID != "" {
		rows = append(rows, []string{"Parent session", s.ParentSessionID})
	}
	if t := s.Transfer; t != nil {
		state := "context package pending (sent with the next task)"
		if t.Delivered {
			state = "context package delivered"
		}
		rows = append(rows, []string{"Transferred from", fmt.Sprintf("%s session %s — %s", t.FromProvider, t.FromSession, state)})
	}
	a.out.Rows(rows)
	for _, d := range s.State.Decisions {
		a.out.Println("  decision: " + d)
	}
	for _, p := range s.State.PendingWork {
		a.out.Println("  pending:  " + p)
	}
	for _, e := range s.State.OutstandingErrors {
		a.out.Println("  " + a.out.Yellow("unresolved: ") + e)
	}
	for _, c := range s.ProviderChanges {
		a.out.Println(fmt.Sprintf("  %s provider change %s → %s (%s)", c.At.Local().Format("01-02 15:04"), c.From, c.To, c.Reason))
	}
	for _, t := range s.Turns {
		a.out.Println(fmt.Sprintf("  %s  %-9s %-7s %s", t.At.Local().Format("01-02 15:04"), t.Role, orchestrator.StatusLabel(t.Status), provider.Truncate(t.Task, 70)))
	}
	return nil
}

func (a *App) sessionExport(st *session.Store, rest []string) error {
	fs := a.newFlags("session export", "session export <id> [--output FILE] [--force]")
	out := fs.String("output", "", "write to FILE instead of standard output")
	force := fs.Bool("force", false, "overwrite an existing FILE")
	pos, err := parse(fs, rest)
	if err != nil {
		return err
	}
	if len(pos) != 1 {
		return usagef("usage: RO sessions export <id> [--output FILE]")
	}
	s, err := st.Get(pos[0])
	if err != nil {
		return err
	}
	doc := map[string]any{"schema": "rorch.session.export", "version": 1, "exported_at": time.Now().UTC(), "session": s}
	b, err := json.MarshalIndent(doc, "", "  ")
	if err != nil {
		return err
	}
	b = append(b, '\n')
	if *out == "" {
		_, err := a.Stdout.Write(b)
		return err
	}
	path, err := filepath.Abs(*out)
	if err != nil {
		return err
	}
	if _, err := os.Lstat(path); err == nil && !*force {
		return usagef("%s exists; use --force to overwrite", *out)
	} else if err != nil && !errors.Is(err, os.ErrNotExist) {
		return err
	}
	if err := fsutil.AtomicWrite(path, b, 0o600); err != nil {
		return err
	}
	a.out.Println(fmt.Sprintf("Exported session %s to %s (local file; nothing was uploaded).", s.ID, *out))
	return nil
}

func orNone(s string) string {
	if s == "" {
		return "—"
	}
	return s
}
