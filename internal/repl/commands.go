package repl

import (
	"context"
	"errors"
	"fmt"
	"os"
	"os/signal"
	"sort"
	"strings"
	"syscall"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/account"
	"github.com/RidTheWann/ROrchestrator/internal/cache"
	"github.com/RidTheWann/ROrchestrator/internal/checkpoint"
	"github.com/RidTheWann/ROrchestrator/internal/config"
	"github.com/RidTheWann/ROrchestrator/internal/metrics"
	"github.com/RidTheWann/ROrchestrator/internal/orchestrator"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/retrieval"
	"github.com/RidTheWann/ROrchestrator/internal/rules"
	"github.com/RidTheWann/ROrchestrator/internal/session"
	"github.com/RidTheWann/ROrchestrator/internal/ui"
)

// slashCommands lists all supported slash commands for help and Tab completion.
var slashCommands = []struct {
	cmd  string
	desc string
}{
	{"/help", "Show available interactive commands and shortcuts"},
	{"/status", "Show provider, project, cache, and active session status"},
	{"/compete", "Dual-Agent Arena: Claude Code vs Antigravity in parallel worktrees or folder copies (/compete [--copy] <task>)"},
	{"/apply", "Apply an Arena competitor's changes (/apply best|claude|antigravity)"},
	{"/plan", "Draft a read-only plan (/plan [--critique] <task>)"},
	{"/execute", "Execute the approved /plan from this session (alias: /approve)"},
	{"/diff", "Show uncommitted git changes (/diff [path...])"},
	{"/review", "Run read-only code review (/review [--cross] [path...])"},
	{"/undo", "Revert file changes made by the most recent agent turn"},
	{"/checkpoint", "Save or list named workspace checkpoints (/checkpoint [name|list|restore <id>])"},
	{"/restore", "Restore a named workspace checkpoint (/restore <id|name>)"},
	{"/rules", "Show unified project rules loaded for both providers (RO.md/AGENTS.md/CLAUDE.md)"},
	{"/context", "Inspect project index or explain retrieval (/context [query])"},
	{"/provider", "Show providers, or switch routing (/provider auto|claude|antigravity)"},
	{"/account", "Show or switch accounts (/account list|use <id>|status [<id>]|default <id>)"},
	{"/accounts", "List registered accounts and the Antigravity native profile"},
	{"/quota", "Show plan quota reported by the native CLIs (/quota refresh)"},
	{"/usage", "Alias for /quota"},
	{"/session", "Show or manage sessions (/session new|list|info|resume <id>|transfer <provider>|rename|note)"},
	{"/new", "Start a fresh conversation session"},
	{"/model", "Show or select the model (/model auto|manual|list|<name>|default)"},
	{"/models", "Show models and capabilities (/models refresh|capabilities|<model>)"},
	{"/effort", "Show or set thinking effort (/effort auto|low|medium|high|xhigh|max)"},
	{"/routing", "Show or set model routing (/routing manual|auto|model-auto|effort-auto)"},
	{"/mode", "Show or set the permission mode (/mode manual|auto|read-only|bypass|ultra)"},
	{"/computer", "Let Claude Code use your Chrome: open pages, click, type, read (/computer on|off)"},
	{"/stats", "Show usage statistics (/stats cache for Cache Intelligence)"},
	{"/doctor", "Run environment, provider CLI, and configuration diagnostics"},
	{"/config", "Show effective merged configuration"},
	{"/history", "Show prompt history count, or clear (/history clear)"},
	{"/update", "Check if a newer ROrchestrator release is available"},
	{"/clear", "Clear the terminal screen"},
	{"/exit", "Exit ROrchestrator"},
	{"/quit", "Alias for /exit"},
}

// SlashCommandCompletions returns matching slash commands (and subcommands)
// for Tab completion.
func SlashCommandCompletions(prefix string) []string {
	candidates := []string{
		"/help", "/exit", "/quit", "/clear", "/status",
		"/compete ", "/compete --copy ", "/arena ", "/apply best", "/apply claude", "/apply antigravity",
		"/plan ", "/plan --critique ", "/execute", "/approve",
		"/diff", "/review", "/review --cross", "/undo",
		"/checkpoint", "/checkpoint list", "/checkpoint restore ", "/restore ",
		"/rules", "/context",
		"/provider", "/provider auto", "/provider claude", "/provider antigravity",
		"/session", "/session new", "/session list", "/session info", "/session resume ",
		"/session transfer claude", "/session transfer antigravity", "/session rename ", "/session note ",
		"/new", "/stats", "/stats cache", "/doctor", "/config",
		"/model", "/model default", "/model auto", "/model manual", "/model list",
		"/models", "/models refresh", "/models capabilities ",
		"/effort", "/effort auto", "/effort low", "/effort medium", "/effort high", "/effort xhigh", "/effort max",
		"/computer", "/computer on", "/computer off",
		"/mode", "/mode manual", "/mode auto", "/mode read-only", "/mode bypass", "/mode ultra",
		"/routing", "/routing manual", "/routing auto", "/routing model-auto", "/routing effort-auto",
		"/account", "/account list", "/account use ", "/account status", "/account default ",
		"/accounts", "/quota", "/quota refresh", "/usage", "/history", "/history clear", "/update",
	}
	lower := strings.ToLower(prefix)
	var out []string
	for _, c := range candidates {
		if strings.HasPrefix(c, lower) {
			out = append(out, c)
		}
	}
	return out
}

// handleSlashCommand parses and executes a built-in slash command.
// Returns exit=true when the user requests /exit or /quit.
func (r *REPL) handleSlashCommand(ctx context.Context, raw string) (exit bool) {
	fields := strings.Fields(strings.TrimSpace(raw))
	if len(fields) == 0 {
		return false
	}
	cmd := strings.ToLower(fields[0])
	args := fields[1:]

	switch cmd {
	case "/help":
		r.cmdHelp()
	case "/exit", "/quit":
		r.out.Println("Goodbye.")
		return true
	case "/clear":
		r.renderer.ClearScreen()
	case "/status":
		r.cmdStatus(ctx)
	case "/compete", "/arena":
		r.cmdCompete(ctx, args)
	case "/apply":
		r.cmdApply(ctx, args)
	case "/plan":
		r.cmdPlan(ctx, args)
	case "/execute", "/approve":
		r.cmdExecutePlan(ctx)
	case "/diff":
		r.cmdDiff(ctx, args)
	case "/review":
		r.cmdReview(ctx, args)
	case "/undo":
		r.cmdUndo(ctx)
	case "/checkpoint", "/checkpoints":
		r.cmdCheckpoint(ctx, args)
	case "/restore":
		r.cmdCheckpoint(ctx, append([]string{"restore"}, args...))
	case "/rules":
		r.cmdRules()
	case "/context":
		r.cmdContext(ctx, args)
	case "/provider":
		r.cmdProvider(ctx, args)
	case "/session":
		r.cmdSession(args)
	case "/new":
		r.cmdSessionNew()
	case "/stats":
		r.cmdStats(args)
	case "/doctor":
		r.cmdDoctor(ctx)
	case "/config":
		r.cmdConfig()
	case "/model":
		if !r.modelRouting(ctx, args) {
			r.cmdModel(args)
		}
	case "/models":
		r.cmdModels(ctx, args)
	case "/effort":
		r.cmdEffort(args)
	case "/routing":
		r.cmdRouting(args)
	case "/mode", "/permission", "/permissions":
		r.cmdMode(args)
	case "/computer", "/browser":
		r.cmdComputer(args)
	case "/account":
		r.cmdAccount(ctx, args)
	case "/accounts":
		r.cmdAccount(ctx, []string{"list"})
	case "/quota", "/usage":
		r.cmdQuota(ctx, args)
	case "/history":
		r.cmdHistory(args)
	case "/update":
		r.cmdUpdate(ctx)
	default:
		r.out.Error(fmt.Sprintf("unknown command %q — type /help for available commands", fields[0]))
		if suggestion := suggestSlashCommand(cmd); suggestion != "" {
			r.out.Println("  " + r.out.Dim("Did you mean "+suggestion+"?"))
		}
	}
	return false
}

func suggestSlashCommand(cmd string) string {
	for _, c := range slashCommands {
		if strings.HasPrefix(c.cmd, cmd) || (len(cmd) >= 3 && strings.Contains(c.cmd, cmd[1:])) {
			return c.cmd
		}
	}
	return ""
}

func (r *REPL) cmdHelp() {
	r.out.Section("Interactive commands")
	rows := make([][]string, 0, len(slashCommands))
	for _, c := range slashCommands {
		rows = append(rows, []string{r.out.Cyan(c.cmd), c.desc})
	}
	r.out.Rows(rows)
	r.out.Println()
	r.out.Section("Editing & shortcuts")
	r.out.Rows([][]string{
		{"Enter", "Submit prompt"},
		{"@path + Tab", "Autocomplete project file paths inside any prompt"},
		{"/", "Typing / opens the command menu; Tab completes commands, session and account IDs"},
		{`\ + Enter`, "Continue onto the next line (or wrap with \"\"\" ... \"\"\")"},
		{"Alt+Enter / Ctrl+J", "Insert newline in interactive mode"},
		{"Up / Down", "Navigate prompt history"},
		{"Ctrl+R", "Search prompt history (Ctrl+R again for older matches, Esc cancels)"},
		{"Ctrl+G", "Compose the prompt in $VISUAL / $EDITOR"},
		{"Esc", "Discard the current input"},
		{"Ctrl+L", "Clear the screen"},
		{"Shift+Tab", "Switch the permission mode for the next tasks (manual / auto / read-only, plus bypass modes chosen with /mode)"},
		{"!command", "Run a shell command in the project (!git status); Ctrl+C stops it"},
		{"While a task runs", "Keep typing: Enter queues the message for when the task ends; Esc stops the task"},
		{"Ctrl+C", "Cancel current input line or abort running task"},
		{"Ctrl+D", "Exit when line is empty"},
		{"PgUp / PgDn", "Scroll the transcript (your terminal's scrollback)"},
	})
	r.out.Println()
}

func (r *REPL) cmdStatus(ctx context.Context) {
	r.refreshProviders(ctx)
	r.out.Section("Status")
	cacheStatus := "Disabled"
	if pol := orchestrator.CachePolicy(r.cfg); pol.Enabled {
		if c, err := cache.Open(r.root, pol); err == nil {
			s := c.Stats()
			cacheStatus = fmt.Sprintf("Active (%s entries, %s)", ui.Num(int64(s.CurrentEntries)), formatBytes(s.CurrentSizeBytes))
		} else {
			cacheStatus = "Active"
		}
	}
	rows := [][]string{
		{"Project", r.root},
		{"Provider routing", strings.ToUpper(r.providerMode)},
		{"Cache engine", cacheStatus},
		{"Permission mode", config.PolicyLabel(r.mode())},
	}
	for _, st := range r.statuses {
		rows = append(rows, []string{st.DisplayName, formatProviderDetail(st)})
	}
	for _, prov := range []string{"claude", "antigravity"} {
		if m := r.effectiveModel(prov); m != "" {
			rows = append(rows, []string{prov + " model", m})
		}
	}
	if len(r.activeSessions) == 0 {
		rows = append(rows, []string{"Active session", "none (starts on next task)"})
	} else {
		for _, prov := range sortedMapKeys(r.activeSessions) {
			sid := r.activeSessions[prov]
			detail := sid
			if s, err := session.Open(r.root).Get(sid); err == nil {
				detail = fmt.Sprintf("%s (native %s, %d turns)", s.ID, shortID(s.ProviderSessionID), len(s.Turns))
			}
			rows = append(rows, []string{"Session (" + prov + ")", detail})
		}
	}
	r.out.Rows(rows)
	r.out.Println()
}

func formatProviderDetail(st orchestrator.ProviderStatus) string {
	if !st.Enabled {
		return "disabled"
	}
	if !st.Installed {
		return "not installed"
	}
	ver := st.Installation.Version
	if ver == "" {
		ver = "unknown"
	}
	return fmt.Sprintf("v%s — auth: %s", ver, st.Auth.State)
}

func (r *REPL) cmdProvider(ctx context.Context, args []string) {
	if len(args) == 0 {
		r.refreshProviders(ctx)
		strat := r.cfg.Router.ProviderSelection.Strategy
		if strat == "" {
			strat = config.ProviderStrategyIntelligent
		}
		r.out.Section(fmt.Sprintf("Providers (active: %s, strategy: %s)", strings.ToUpper(r.providerMode), strat))
		rows := [][]string{{r.out.Bold("PROVIDER"), r.out.Bold("STATUS"), r.out.Bold("AUTH"), r.out.Bold("QUOTA"), r.out.Bold("MODEL")}}
		for _, s := range r.statuses {
			status := "not installed"
			if !s.Enabled {
				status = "disabled"
			} else if s.Installed {
				status = "installed (v" + s.Installation.Version + ")"
			}
			quotaLbl := s.QuotaLevel
			if quotaLbl == "" {
				quotaLbl = "UNKNOWN"
			}
			model := r.effectiveModel(s.Name)
			if model == "" {
				model = "(CLI default)"
			}
			rows = append(rows, []string{s.Name + " (" + s.DisplayName + ")", status, string(s.Auth.State), quotaLbl, model})
		}
		r.out.Rows(rows)
		r.out.Println(r.out.Dim("  Switch with: /provider auto | /provider claude | /provider antigravity"))
		r.out.Println()
		return
	}
	target := strings.ToLower(args[0])
	switch target {
	case "auto":
		r.providerMode = "auto"
		r.out.Println("Provider routing set to AUTO.")
	case "claude", "antigravity":
		r.providerMode = target
		r.out.Println("Active provider set to " + target + ".")
		for _, s := range r.statuses {
			if s.Name == target {
				if !s.Installed {
					r.out.Warn(s.DisplayName + " CLI is not installed on PATH.")
				} else if s.Auth.State == provider.AuthMissing {
					r.out.Warn(s.DisplayName + " CLI is not signed in. Sign in with the native CLI first.")
				} else if s.Auth.State == provider.AuthUnknown {
					r.out.Warn(s.DisplayName + " authentication status is unknown (not verified).")
				}
			}
		}
		if sid := r.activeSessions[r.sessionKey(target)]; sid != "" {
			r.out.Println("  " + r.out.Dim("Continuing existing "+target+" session "+sid+"."))
		} else {
			r.out.Println("  " + r.out.Dim("A fresh "+target+" session will start on your next task (provider histories are separate)."))
		}
	default:
		r.out.Error(fmt.Sprintf("unknown provider %q — use: /provider [auto|claude|antigravity]", args[0]))
	}
}

func (r *REPL) cmdSession(args []string) {
	if len(args) == 0 {
		r.out.Section("Active session")
		if len(r.activeSessions) == 0 {
			r.out.Println("  No active session yet. Submit a task to start one, or run `/session list` / `/session resume <id>`.")
			r.out.Println()
			return
		}
		st := session.Open(r.root)
		var rows [][]string
		for _, prov := range sortedMapKeys(r.activeSessions) {
			sid := r.activeSessions[prov]
			if s, err := st.Get(sid); err == nil {
				model := s.Model
				if model == "" {
					model = "(default)"
				}
				rows = append(rows, []string{
					prov,
					s.ID,
					"native " + shortID(s.ProviderSessionID),
					fmt.Sprintf("%d turns", len(s.Turns)),
					"model " + model,
				})
			} else {
				rows = append(rows, []string{prov, sid, "(not persisted yet)"})
			}
		}
		r.out.Rows(rows)
		r.out.Println()
		return
	}

	sub := strings.ToLower(args[0])
	switch sub {
	case "new":
		r.cmdSessionNew()
	case "list":
		all, err := session.Open(r.root).List()
		if err != nil {
			r.out.Error("list sessions: " + err.Error())
			return
		}
		if len(all) == 0 {
			r.out.Println("No saved sessions in this project yet.")
			return
		}
		r.out.Section("Sessions")
		rows := [][]string{{r.out.Bold("ID"), r.out.Bold("PROVIDER"), r.out.Bold("TURNS"), r.out.Bold("UPDATED"), r.out.Bold("TASK")}}
		limit := len(all)
		if limit > 20 {
			limit = 20
		}
		for _, s := range all[:limit] {
			task := s.State.Task
			if task == "" && len(s.Turns) > 0 {
				task = s.Turns[0].Task
			}
			rows = append(rows, []string{
				s.ID, s.Provider, fmt.Sprint(len(s.Turns)),
				s.UpdatedAt.Local().Format("2006-01-02 15:04"),
				provider.Truncate(task, 50),
			})
		}
		r.out.Rows(rows)
		r.out.Println()
	case "resume":
		if len(args) < 2 {
			r.out.Error("usage: /session resume <id>")
			return
		}
		s, err := session.Open(r.root).Get(args[1])
		if err != nil {
			r.out.Error(err.Error())
			return
		}
		fp := session.Fingerprint(r.root, r.engine.Remote)
		warn, err := session.CheckCompatible(s, fp, r.engine.Branch)
		if err != nil {
			r.out.Error(err.Error())
			return
		}
		if warn != "" {
			r.out.Warn(warn)
		}
		if aw := session.CheckAffinity(s, r.effectiveModel(s.Provider)); aw != "" {
			r.out.Warn(aw)
		}
		if s.AccountID != "" {
			// Continue on the account that started the conversation.
			r.providerAccounts[s.Provider] = s.AccountID
		}
		r.activeSessions[account.IdentityKey(s.Provider, s.AccountID)] = s.ID
		r.providerMode = s.Provider
		r.out.Println(fmt.Sprintf("Resumed session %s (%s, native %s). Active provider set to %s.",
			s.ID, s.Provider, shortID(s.ProviderSessionID), s.Provider))
	case "info", "show":
		s := r.currentSession(args[1:])
		if s == nil {
			return
		}
		r.printSessionInfo(s)
	case "transfer":
		if len(args) < 2 {
			r.out.Error("usage: /session transfer <provider> [account]")
			return
		}
		r.cmdSessionTransfer(args[1:])
	case "rename":
		s := r.currentSession(nil)
		if s == nil {
			return
		}
		if len(args) < 2 {
			r.out.Error("usage: /session rename <title>")
			return
		}
		if _, err := session.Open(r.root).Rename(s.ID, strings.Join(args[1:], " ")); err != nil {
			r.out.Error(err.Error())
			return
		}
		r.out.Println("Session " + s.ID + " renamed.")
	case "note", "decision":
		s := r.currentSession(nil)
		if s == nil {
			return
		}
		if len(args) < 2 {
			r.out.Error("usage: /session note <decision or constraint>")
			return
		}
		g, err := session.Open(r.root).AddDecision(s.ID, strings.Join(args[1:], " "))
		if err != nil {
			r.out.Error(err.Error())
			return
		}
		r.out.Println(fmt.Sprintf("Recorded on session %s (%d decisions). It is included if the work moves to another provider.", g.ID, len(g.State.Decisions)))
	default:
		r.out.Error(fmt.Sprintf("unknown /session subcommand %q — use: /session [new|list|info|resume <id>|transfer <provider>|rename <title>|note <text>]", args[0]))
	}
}

// currentSession returns the session named in args, or the active session
// of the current provider, or the project's latest session.
func (r *REPL) currentSession(args []string) *session.Session {
	st := session.Open(r.root)
	if len(args) > 0 {
		s, err := st.Get(args[0])
		if err != nil {
			r.out.Error(err.Error())
			return nil
		}
		return s
	}
	keys := sortedMapKeys(r.activeSessions)
	if r.providerMode != "" && r.providerMode != "auto" {
		if sid := r.activeSessions[r.sessionKey(r.providerMode)]; sid != "" {
			keys = []string{r.sessionKey(r.providerMode)}
		}
	}
	for _, k := range keys {
		if s, err := st.Get(r.activeSessions[k]); err == nil {
			return s
		}
	}
	s, err := st.Current(session.Fingerprint(r.root, r.engine.Remote))
	if err != nil || s == nil {
		r.out.Println("  No session yet. Submit a task to start one.")
		return nil
	}
	return s
}

func (r *REPL) printSessionInfo(s *session.Session) {
	r.out.Section("Session " + s.ID)
	status := string(s.Status)
	if s.PendingTransfer() {
		status = "transfer pending (context package goes with the next task)"
	}
	rows := [][]string{
		{"Title", orDash(s.DisplayTitle())},
		{"Status", status},
		{"Owner", s.Identity()},
		{"Native session", orDash(shortID(s.ProviderSessionID))},
		{"Model / effort", orDash(s.Model) + " / " + orDash(s.Effort)},
		{"Turns", fmt.Sprint(len(s.Turns))},
		{"Context version", fmt.Sprint(s.ContextVersion)},
		{"Files touched", fmt.Sprint(len(s.State.FilesTouched))},
	}
	if v := s.State.Verification; v != nil {
		rows = append(rows, []string{"Verification", fmt.Sprintf("%d ran, %d failed", v.Ran, v.Failed)})
	}
	if s.LastCheckpoint != "" {
		rows = append(rows, []string{"Last checkpoint", s.LastCheckpoint})
	}
	if t := s.Transfer; t != nil {
		rows = append(rows, []string{"Transferred from", t.FromProvider + " session " + t.FromSession})
	}
	r.out.Rows(rows)
	for _, d := range s.State.Decisions {
		r.out.Println("  decision: " + d)
	}
	for _, c := range s.ProviderChanges {
		r.out.Println(r.out.Dim(fmt.Sprintf("  provider change %s → %s (%s)", c.From, c.To, c.Reason)))
	}
	r.out.Println()
}

// cmdSessionTransfer moves the current work to another provider (or
// account) through a context package and makes the new session active.
func (r *REPL) cmdSessionTransfer(args []string) {
	target := strings.ToLower(args[0])
	if target == "agy" {
		target = "antigravity"
	}
	acct := ""
	if len(args) > 1 {
		acct = args[1]
	}
	src := r.currentSession(nil)
	if src == nil {
		return
	}
	dst, err := r.engine.TransferSession(orchestrator.TransferOptions{SessionID: src.ID, To: target, Account: acct, Reason: "interactive transfer"})
	if err != nil {
		r.out.Error(err.Error())
		return
	}
	if dst.AccountID != "" {
		r.providerAccounts[target] = dst.AccountID
	}
	r.activeSessions[account.IdentityKey(target, dst.AccountID)] = dst.ID
	r.providerMode = target
	r.out.Println(fmt.Sprintf("Transferred %s (%s) to new session %s on %s. Active provider set to %s.", src.ID, src.Identity(), dst.ID, dst.Identity(), target))
	r.out.Println(r.out.Dim("  The " + src.Provider + " conversation stays as it is. Your next task starts a new " + target + " session that receives"))
	r.out.Println(r.out.Dim("  a compact context package: task, decisions, pending work, files modified and verification results."))
}

func orDash(s string) string {
	if s == "" {
		return "—"
	}
	return s
}

func (r *REPL) cmdSessionNew() {
	r.activeSessions = map[string]string{}
	r.out.Println("Started a fresh conversation session. Your next task will open a new native provider session.")
}

func (r *REPL) cmdStats(args []string) {
	recs, err := metrics.Load(r.root)
	if err != nil {
		r.out.Error("load metrics: " + err.Error())
		return
	}
	if len(args) > 0 && strings.ToLower(args[0]) == "cache" {
		var localSnap cache.Snapshot
		if c, err := cache.Open(r.root, orchestrator.CachePolicy(r.cfg)); err == nil {
			localSnap = c.Stats()
		}
		rep := metrics.AggregateCache(recs, localSnap, time.Time{})
		r.out.Section("Local Cache (locally measured)")
		r.out.Rows([][]string{
			{"Hits / Misses", fmt.Sprintf("%s / %s", ui.Num(rep.LocalCache.Hits), ui.Num(rep.LocalCache.Misses))},
			{"Entries / Size", fmt.Sprintf("%s entries (%s)", ui.Num(int64(rep.LocalCache.CurrentEntries)), formatBytes(rep.LocalCache.CurrentSizeBytes))},
			{"Bytes Reused / Recomputed", fmt.Sprintf("%s / %s", formatBytes(rep.LocalCache.BytesReused), formatBytes(rep.LocalCache.BytesRecomputed))},
		})
		r.out.Println()
		r.out.Section("Provider Cache (reported by native CLIs)")
		cl := rep.ProviderCache["claude"]
		ag := rep.ProviderCache["antigravity"]
		r.out.Rows([][]string{
			{"Claude Cache Reads", formatReportedTokens(cl.CacheReadTokens, cl.CacheReadReported)},
			{"Claude Cache Writes", formatReportedTokens(cl.CacheWriteTokens, cl.CacheWriteReported)},
			{"Antigravity Cache Reads", formatReportedTokens(ag.CacheReadTokens, ag.CacheReadReported)},
			{"Antigravity Cache Writes", formatReportedTokens(ag.CacheWriteTokens, ag.CacheWriteReported)},
		})
		r.out.Println()
		return
	}

	s := metrics.Aggregate(recs, time.Time{})
	if s.Invocations == 0 {
		r.out.Println("No recorded agent invocations yet.")
		return
	}
	r.out.Section("Usage summary")
	r.out.Rows([][]string{
		{"Runs", fmt.Sprint(s.Runs)},
		{"Invocations", fmt.Sprint(s.Invocations)},
		{"Sessions reused", fmt.Sprint(s.Total.Local.SessionReused)},
		{"Chunks deduplicated", fmt.Sprint(s.ChunksDeduped)},
	})
	r.out.Println()
	r.out.Section("Reported by provider CLIs")
	rows := [][]string{{r.out.Bold("PROVIDER"), r.out.Bold("CALLS"), r.out.Bold("INPUT"), r.out.Bold("OUTPUT"), r.out.Bold("CACHE READ"), r.out.Bold("CACHE WRITE")}}
	for _, ps := range append(s.Providers, s.Total) {
		in, out, cr, cw := "-", "-", "-", "-"
		if ps.Reported.Reported {
			in, out = ui.Num(ps.Reported.InputTokens), ui.Num(ps.Reported.OutputTokens)
			cr = formatReportedShort(ps.Reported.CacheReadTokens, ps.Reported.CacheReadReported)
			cw = formatReportedShort(ps.Reported.CacheWriteTokens, ps.Reported.CacheWriteReported)
		}
		rows = append(rows, []string{ps.Provider, fmt.Sprint(ps.Invocations), in, out, cr, cw})
	}
	r.out.Rows(rows)
	r.out.Println(r.out.Dim("  Use /stats cache for full Cache Intelligence metrics."))
	r.out.Println()
}

func (r *REPL) cmdDoctor(ctx context.Context) {
	if r.opts.DoctorFunc != nil {
		if err := r.opts.DoctorFunc(ctx); err != nil {
			r.out.Warn("doctor reported issues: " + err.Error())
		}
		r.refreshProviders(ctx)
		return
	}
	r.cmdStatus(ctx)
}

func (r *REPL) cmdConfig() {
	b, err := config.Encode(r.cfg)
	if err != nil {
		r.out.Error("encode config: " + err.Error())
		return
	}
	r.out.Section("Effective configuration")
	r.out.Println(strings.TrimRight(string(b), "\n"))
	r.out.Println()
}

func (r *REPL) cmdModel(args []string) {
	if len(args) == 0 {
		r.out.Section("Model selection")
		rows := [][]string{}
		for _, prov := range []string{"claude", "antigravity"} {
			cfgModel := r.cfg.ProviderConfig(prov).Model
			ov := r.modelOverrides[prov]
			val := "(CLI default)"
			if ov != "" {
				val = ov + " (interactive override)"
			} else if cfgModel != "" {
				val = cfgModel + " (from config)"
			}
			rows = append(rows, []string{prov, val})
		}
		r.out.Rows(rows)
		r.out.Println(r.out.Dim("  Change with: /model <name> | /model <claude|antigravity> <name> | /model default"))
		r.out.Println()
		return
	}

	// With no pinned provider (auto or manual routing) the target is
	// inferred from the model name below.
	targetProv := r.pinnedProvider()
	if targetProv == "" {
		targetProv = "auto"
	}
	modelName := args[0]
	if len(args) >= 2 && (strings.EqualFold(args[0], "claude") || strings.EqualFold(args[0], "antigravity")) {
		targetProv = strings.ToLower(args[0])
		modelName = args[1]
	}

	if strings.EqualFold(modelName, "default") || strings.EqualFold(modelName, "reset") {
		if targetProv == "auto" {
			r.modelOverrides = map[string]string{}
			r.out.Println("Reset interactive model overrides for all providers.")
		} else {
			delete(r.modelOverrides, targetProv)
			r.out.Println("Reset interactive model override for " + targetProv + ".")
		}
		return
	}

	if targetProv == "auto" {
		// Prefer the provider whose discovered or observed models include
		// the name; otherwise infer from the name when unambiguous.
		lower := strings.ToLower(modelName)
		known := r.providerOfModel(modelName)
		switch {
		case known != "":
			targetProv = known
		case strings.Contains(lower, "claude") || strings.Contains(lower, "sonnet") || strings.Contains(lower, "opus") || strings.Contains(lower, "haiku"):
			targetProv = "claude"
		case strings.Contains(lower, "gemini") || strings.Contains(lower, "antigravity") || strings.Contains(lower, "agy"):
			targetProv = "antigravity"
		default:
			r.out.Error("active provider is AUTO — specify `/model claude <name>`, `/model antigravity <name>`, or select a provider first with `/provider claude|antigravity`")
			return
		}
	}

	prev := r.effectiveModel(targetProv)
	r.modelOverrides[targetProv] = modelName
	r.out.Println(fmt.Sprintf("Set %s model to %q for this interactive session.", targetProv, modelName))
	if key := r.sessionKey(targetProv); prev != "" && prev != modelName && r.activeSessions[key] != "" {
		delete(r.activeSessions, key)
		r.out.Warn("Cleared active " + targetProv + " session to preserve model cache affinity; next task will start a fresh session.")
	}
}

func (r *REPL) cmdHistory(args []string) {
	if len(args) > 0 && strings.ToLower(args[0]) == "clear" {
		if err := r.history.Clear(); err != nil {
			r.out.Error("clear history: " + err.Error())
			return
		}
		r.out.Println("Prompt history cleared.")
		return
	}
	mode := "in-memory only"
	if r.history.Persistent() {
		mode = "persisted at " + r.history.Path()
	}
	r.out.Println(fmt.Sprintf("Prompt history: %d entries (%s). Run `/history clear` to clear.", r.history.Len(), mode))
}

func (r *REPL) cmdDiff(ctx context.Context, args []string) {
	if r.engine.Git == nil {
		r.out.Error("not a git repository")
		return
	}
	diff, err := r.engine.Git.Diff(ctx, "", args)
	if err != nil {
		r.out.Error("diff: " + err.Error())
		return
	}
	if strings.TrimSpace(diff) == "" {
		r.out.Println("Working tree has no uncommitted changes.")
		return
	}
	r.out.Section("Uncommitted changes")
	lines := strings.Split(strings.TrimRight(diff, "\n"), "\n")
	const maxLines = 160
	shown := lines
	if len(shown) > maxLines {
		shown = shown[:maxLines]
	}
	for _, l := range shown {
		switch {
		case strings.HasPrefix(l, "diff --git"), strings.HasPrefix(l, "+++"), strings.HasPrefix(l, "---"):
			r.out.Println(r.out.Bold(l))
		case strings.HasPrefix(l, "@@"):
			r.out.Println(r.out.Cyan(l))
		case strings.HasPrefix(l, "+"):
			r.out.Println(r.out.Green(l))
		case strings.HasPrefix(l, "-"):
			r.out.Println(r.out.Red(l))
		default:
			r.out.Println(l)
		}
	}
	if len(lines) > maxLines {
		r.out.Println(r.out.Dim(fmt.Sprintf("… truncated (%d more lines). Narrow with `/diff <path>` or run `git diff`.", len(lines)-maxLines)))
	}
	r.out.Println()
}

func (r *REPL) cmdReview(parentCtx context.Context, args []string) {
	opts := orchestrator.ReviewOptions{}
	for i := 0; i < len(args); i++ {
		switch args[i] {
		case "--cross", "--cross-agent", "cross":
			opts.CrossMode = true
		case "--agent":
			if i+1 < len(args) {
				i++
				opts.Agent = args[i]
			} else {
				r.out.Error("usage: /review [--cross] [--agent claude|antigravity] [path...]")
				return
			}
		default:
			opts.Paths = append(opts.Paths, args[i])
		}
	}
	if opts.Agent == "" && !opts.CrossMode && (r.providerMode == "claude" || r.providerMode == "antigravity") {
		opts.Agent = r.providerMode
	}

	revCtx, cancel := context.WithCancel(parentCtx)
	defer cancel()
	sigCh := make(chan os.Signal, 1)
	signal.Notify(sigCh, os.Interrupt, syscall.SIGTERM)
	stopSig := make(chan struct{})
	go func() {
		select {
		case <-sigCh:
			cancel()
		case <-stopSig:
		case <-revCtx.Done():
		}
	}()
	defer func() {
		signal.Stop(sigCh)
		close(stopSig)
	}()

	tr := NewTaskReporter(r.out, r.opts.Quiet, r.opts.Verbose)
	r.engine.Out = tr
	rep, err := r.engine.Review(revCtx, opts)
	tr.Flush()
	if rep != nil {
		r.renderer.RunSummary(rep)
	}
	if err != nil {
		if errors.Is(revCtx.Err(), context.Canceled) {
			r.out.Warn("Review canceled.")
		} else {
			r.out.Error(err.Error())
		}
		r.out.Println()
	}
}

func (r *REPL) cmdUndo(ctx context.Context) {
	if r.lastUndo == nil {
		r.out.Println("Nothing to undo from the current interactive session.")
		return
	}
	kept := r.lastUndo.kept
	restored, removed, err := applyTurnUndo(ctx, r.engine.Git, r.lastUndo)
	if err != nil {
		r.out.Error("undo failed: " + err.Error())
		return
	}
	r.lastUndo = nil
	r.out.Section("Reverted last turn")
	if len(restored) > 0 {
		r.out.Println("  " + r.out.Green("Restored: ") + strings.Join(restored, ", "))
	}
	if len(removed) > 0 {
		r.out.Println("  " + r.out.Yellow("Removed:  ") + strings.Join(removed, ", "))
	}
	if len(kept) > 0 {
		r.out.Println("  " + r.out.Dim("Left as is (you had edited these before the turn and they are too large to back up): "+strings.Join(kept, ", ")))
	}
	r.out.Println()
}

func (r *REPL) cmdContext(ctx context.Context, args []string) {
	idx, st, err := r.engine.LoadIndex(ctx)
	if err != nil {
		r.out.Error("load index: " + err.Error())
		return
	}
	if len(args) == 0 {
		r.out.Section("Project context index")
		langs := make([]string, 0, len(idx.Map.Languages))
		for k, v := range idx.Map.Languages {
			langs = append(langs, fmt.Sprintf("%s (%d)", k, v))
		}
		sort.Strings(langs)
		langStr := "none"
		if len(langs) > 0 {
			langStr = strings.Join(langs, ", ")
		}
		r.out.Rows([][]string{
			{"Indexed files", fmt.Sprintf("%s (%d reused, %d excluded)", ui.Num(int64(st.Total)), st.Reused, st.Excluded)},
			{"Estimated tokens", ui.Num(int64(idx.Map.TotalTokens))},
			{"Languages", langStr},
		})
		r.out.Println("  " + r.out.Dim("Tip: run `/context <query>` to preview which files are retrieved for a task."))
		r.out.Println()
		return
	}
	query := strings.Join(args, " ")
	sel, _ := retrieval.RetrieveCached(idx, retrieval.Query{
		Task:              query,
		BudgetTokens:      r.cfg.Context.BudgetTokens,
		MaxFiles:          r.cfg.Context.MaxFiles,
		FullFileMaxTokens: r.cfg.Context.FullFileMaxTokens,
		DetectInjection:   r.cfg.Security.DetectInjection,
	}, r.engine.Cache)
	r.out.Section(fmt.Sprintf("Context retrieval preview (%d/%d files, ~%s tokens)", len(sel.Files), sel.FilesConsidered, ui.Num(int64(sel.SelectedTokens))))
	if len(sel.Files) == 0 {
		r.out.Println("  No files matched this query.")
		r.out.Println()
		return
	}
	rows := [][]string{{"FILE", "MODE", "TOKENS", "REASONS"}}
	for _, it := range sel.Files {
		rows = append(rows, []string{it.Path, it.Mode, ui.Num(int64(it.Tokens)), strings.Join(it.Reasons, ", ")})
	}
	r.out.Rows(rows)
	r.out.Println()
}

func (r *REPL) cmdUpdate(ctx context.Context) {
	if r.opts.UpdateCheckFunc == nil {
		r.out.Println("Run `RO update --check` or `RO update` from your shell to check for and install updates.")
		return
	}
	if err := r.opts.UpdateCheckFunc(ctx); err != nil {
		r.out.Error(err.Error())
	}
	r.out.Println()
}

func (r *REPL) cmdCompete(parentCtx context.Context, args []string) {
	isolation := ""
	for len(args) > 0 && strings.HasPrefix(args[0], "--") {
		switch args[0] {
		case "--copy":
			isolation = config.ArenaCopy
		case "--worktree":
			isolation = config.ArenaWorktree
		default:
			r.out.Error(fmt.Sprintf("unknown /compete option %q (use --copy or --worktree)", args[0]))
			return
		}
		args = args[1:]
	}
	task := strings.TrimSpace(strings.Join(args, " "))
	if task == "" {
		r.out.Error("usage: /compete [--copy|--worktree] <task description>")
		return
	}
	// Clean up any previous un-applied arena worktrees before starting a new arena.
	if r.lastArena != nil {
		r.engine.CleanupCompete(context.Background(), r.lastArena)
		r.lastArena = nil
	}

	arenaCtx, cancel := context.WithCancel(parentCtx)
	defer cancel()
	sigCh := make(chan os.Signal, 1)
	signal.Notify(sigCh, os.Interrupt, syscall.SIGTERM)
	stopSig := make(chan struct{})
	go func() {
		select {
		case <-sigCh:
			cancel()
		case <-stopSig:
		case <-arenaCtx.Done():
		}
	}()
	defer func() {
		signal.Stop(sigCh)
		close(stopSig)
	}()

	tr := NewTaskReporter(r.out, r.opts.Quiet, r.opts.Verbose)
	r.engine.Out = tr
	rep, err := r.engine.Compete(arenaCtx, orchestrator.CompeteOptions{
		Task:           task,
		KeepWorktrees:  true,
		ModelOverrides: cloneStringMap(r.modelOverrides),
		Isolation:      isolation,
		// Bypass/ultra were confirmed when the REPL entered that mode.
		ConfirmFull: provider.IsBypass(r.mode()),
	})
	tr.Flush()
	if err != nil {
		if rep != nil {
			r.engine.CleanupCompete(context.Background(), rep)
		}
		if errors.Is(arenaCtx.Err(), context.Canceled) {
			r.out.Warn("Arena canceled.")
		} else {
			r.out.Error(err.Error())
		}
		r.out.Println()
		return
	}

	r.lastArena = rep
	r.out.Println()
	r.out.Section(fmt.Sprintf("Dual-Agent Arena Scorecard (%s)", rep.Duration.Round(100*time.Millisecond)))
	if rep.Isolation != "" {
		r.out.Println(r.out.Dim("Isolation: " + orchestrator.IsolationLabel(rep.Isolation)))
	}
	rows := [][]string{{"PROVIDER", "STATUS", "SCORE", "CHECKS", "FILES", "DIFF", "DURATION"}}
	for _, c := range rep.Candidates {
		checks := "—"
		if c.Verification != nil {
			checks = fmt.Sprintf("%d/%d ok", c.Verification.Ran-c.Verification.Failed, c.Verification.Ran)
		}
		label := c.Provider
		if c.Provider == rep.Winner {
			label = r.out.Green("★ " + c.Provider)
		}
		rows = append(rows, []string{
			label,
			orchestrator.StatusLabel(c.Status),
			fmt.Sprintf("%d", c.Score),
			checks,
			fmt.Sprintf("%d", len(c.ChangedFiles)),
			fmt.Sprintf("%d lines", c.DiffLines),
			c.Duration.Round(100 * time.Millisecond).String(),
		})
	}
	r.out.Rows(rows)
	r.out.Println()
	if rep.Winner != "" {
		r.out.Println(r.out.Bold("Winner: ") + r.out.Green(rep.Winner) + " — " + rep.WinnerReason)
		r.out.Println(r.out.Dim("Apply winner with `/apply best`, or choose explicitly with `/apply claude` or `/apply antigravity`."))
	} else {
		r.out.Warn("No competitor produced changes to apply.")
		r.engine.CleanupCompete(context.Background(), rep)
		r.lastArena = nil
	}
	r.out.Println()
}

func (r *REPL) cmdApply(ctx context.Context, args []string) {
	if r.lastArena == nil {
		r.out.Println("No pending Arena result to apply. Run `/compete <task>` first.")
		return
	}
	choice := "best"
	if len(args) > 0 {
		choice = strings.ToLower(strings.TrimSpace(args[0]))
	}
	best := choice == "best"
	if best {
		choice = r.lastArena.Winner
	}
	var chosen *orchestrator.CompeteCandidate
	for i := range r.lastArena.Candidates {
		if r.lastArena.Candidates[i].Provider == choice {
			chosen = &r.lastArena.Candidates[i]
			break
		}
	}
	if chosen == nil {
		r.out.Error(fmt.Sprintf("unknown candidate %q — choose `best`, `claude`, or `antigravity`", choice))
		return
	}

	if best && !orchestrator.AutoApplicable(*chosen) {
		r.out.Error(fmt.Sprintf("winner %s did not pass its checks, so `/apply best` applies nothing; use `/apply %s` to apply it anyway",
			chosen.Provider, chosen.Provider))
		return
	}

	preTurn := capturePreTurn(ctx, r.engine.Git)
	if err := r.engine.ApplyArenaCandidate(ctx, r.lastArena, *chosen); err != nil {
		r.out.Error("apply failed: " + err.Error())
		return
	}
	if u := buildTurnUndo(context.Background(), r.engine.Git, preTurn, r.lastArena.Task, chosen.ChangedFiles); u != nil {
		r.lastUndo = u
	} else if u := undoFromArenaBackup(r.root, r.lastArena.Task, r.lastArena.Backup); u != nil {
		r.lastUndo = u
	}
	r.engine.CleanupCompete(context.Background(), r.lastArena)
	r.lastArena = nil

	r.out.Println(r.out.Green(fmt.Sprintf("Applied %s Arena solution (%d file(s)): %s",
		chosen.Provider, len(chosen.ChangedFiles), strings.Join(chosen.ChangedFiles, ", "))))
	r.out.Println(r.out.Dim("  Next: /diff · /review --cross · /undo"))
	r.out.Println()
}

func (r *REPL) cmdPlan(parentCtx context.Context, args []string) {
	critique := false
	var taskParts []string
	for _, a := range args {
		if a == "--critique" || a == "-c" {
			critique = true
			continue
		}
		taskParts = append(taskParts, a)
	}
	task := strings.TrimSpace(strings.Join(taskParts, " "))
	if task == "" {
		r.out.Error("usage: /plan [--critique] <task description>")
		return
	}

	planCtx, cancel := context.WithCancel(parentCtx)
	defer cancel()
	sigCh := make(chan os.Signal, 1)
	signal.Notify(sigCh, os.Interrupt, syscall.SIGTERM)
	stopSig := make(chan struct{})
	go func() {
		select {
		case <-sigCh:
			cancel()
		case <-stopSig:
		case <-planCtx.Done():
		}
	}()
	defer func() {
		signal.Stop(sigCh)
		close(stopSig)
	}()

	opts := orchestrator.PlanOptions{
		Task:           task,
		Critique:       critique,
		ModelOverrides: cloneStringMap(r.modelOverrides),
	}
	if r.providerMode == "claude" || r.providerMode == "antigravity" {
		opts.Agent = r.providerMode
	}

	tr := NewTaskReporter(r.out, r.opts.Quiet, r.opts.Verbose)
	r.engine.Out = tr
	rep, err := r.engine.Plan(planCtx, opts)
	tr.Flush()
	if err != nil {
		if errors.Is(planCtx.Err(), context.Canceled) {
			r.out.Warn("Planning canceled.")
		} else {
			r.out.Error(err.Error())
		}
		r.out.Println()
		return
	}
	r.pendingPlan = rep
	r.out.Println()
	r.out.Section(fmt.Sprintf("Plan ready (%s, read-only, %s)", rep.Planner, rep.Duration.Round(100*time.Millisecond)))
	if rep.Critic != "" {
		r.out.Println(r.out.Dim("  Independently critiqued by " + rep.Critic + "."))
	}
	r.out.Println(r.out.Dim("  Run `/execute` (or `/approve`) to implement this plan, or refine with another `/plan`."))
	r.out.Println()
}

func (r *REPL) cmdExecutePlan(ctx context.Context) {
	if r.pendingPlan == nil {
		r.out.Println("No pending plan. Run `/plan [--critique] <task>` first.")
		return
	}
	plan := r.pendingPlan
	// The plan stays pending until it ran: a stopped (Ctrl+C, Esc) or
	// failed run can be retried with /execute.
	if err := r.executeTask(ctx, plan.CombinedPrompt); err == nil && r.pendingPlan == plan {
		r.pendingPlan = nil
	}
}

func (r *REPL) cmdCheckpoint(ctx context.Context, args []string) {
	st := checkpoint.Open(r.root)
	if len(args) > 0 && (strings.EqualFold(args[0], "list") || strings.EqualFold(args[0], "ls")) {
		list, err := st.List()
		if err != nil {
			r.out.Error("list checkpoints: " + err.Error())
			return
		}
		if len(list) == 0 {
			r.out.Println("No checkpoints saved. Run `/checkpoint [name]` to capture the current workspace state.")
			return
		}
		r.out.Section("Workspace checkpoints")
		rows := [][]string{{"ID", "NAME", "FILES", "CREATED", "SESSION"}}
		for _, cp := range list {
			name := cp.Name
			if name == "" {
				name = "—"
			}
			rows = append(rows, []string{
				cp.ID,
				name,
				fmt.Sprintf("%d", len(cp.Files)),
				cp.CreatedAt.Local().Format("2006-01-02 15:04"),
				checkpointSession(cp.Session),
			})
		}
		r.out.Rows(rows)
		r.out.Println(r.out.Dim("  Restore any checkpoint with `/restore <id|name>`."))
		r.out.Println()
		return
	}
	if len(args) > 0 && strings.EqualFold(args[0], "restore") {
		if len(args) < 2 {
			r.out.Error("usage: /restore <checkpoint-id|name>")
			return
		}
		cp, err := st.Find(args[1])
		if err != nil {
			r.out.Error(err.Error())
			return
		}
		res, err := st.Restore(ctx, r.engine.Git, cp)
		if err != nil {
			r.out.Error("restore failed: " + err.Error())
			return
		}
		r.out.Section("Restored checkpoint " + cp.ID)
		if cp.Session != nil {
			r.out.Println("  " + r.out.Dim("Taken during "+cp.Session.Describe()))
		}
		if len(res.Restored) > 0 {
			r.out.Println("  " + r.out.Green("Restored: ") + strings.Join(res.Restored, ", "))
		}
		if len(res.Removed) > 0 {
			r.out.Println("  " + r.out.Yellow("Removed:  ") + strings.Join(res.Removed, ", "))
		}
		if len(res.Kept) > 0 {
			r.out.Println("  " + r.out.Dim("Left as is (not captured by the checkpoint): "+strings.Join(res.Kept, ", ")))
		}
		r.out.Println()
		return
	}
	name := strings.TrimSpace(strings.Join(args, " "))
	if strings.EqualFold(name, "create") || strings.EqualFold(name, "save") {
		name = ""
	} else if strings.HasPrefix(strings.ToLower(name), "create ") {
		name = strings.TrimSpace(name[len("create "):])
	}
	var active *session.Session
	if len(r.activeSessions) > 0 {
		active = r.currentSession(nil)
	}
	cp, err := r.engine.CreateCheckpoint(ctx, name, active)
	if err != nil {
		r.out.Error("checkpoint failed: " + err.Error())
		return
	}
	label := cp.ID
	if cp.Name != "" {
		label += " (" + cp.Name + ")"
	}
	r.out.Println(r.out.Green("Saved checkpoint ") + label + fmt.Sprintf(" — %d dirty/untracked file(s). Restore anytime with `/restore %s`.", len(cp.Files), cp.ID))
	if cp.Session != nil {
		r.out.Println("  " + r.out.Dim("Linked to "+cp.Session.Describe()))
	}
	if len(cp.Skipped) > 0 {
		r.out.Println("  " + r.out.Dim("Not captured (too large, symlink or unreadable; restore leaves them as they are): "+strings.Join(cp.Skipped, ", ")))
	}
}

func (r *REPL) cmdRules() {
	loaded := rules.Load(r.root)
	r.out.Section("Unified project rules (shared across Claude Code & Antigravity)")
	if len(loaded) == 0 {
		r.out.Println("  No project rule files active.")
		r.out.Println("  " + r.out.Dim("Add any of: "+strings.Join(rules.CandidateFiles, ", ")))
		r.out.Println()
		return
	}
	rows := [][]string{{"FILE", "SIZE", "REDACTED", "INJECTION FLAGS"}}
	for _, f := range loaded {
		red := "no"
		if f.Redacted {
			red = "yes"
		}
		rows = append(rows, []string{
			f.Path,
			formatBytes(int64(f.Bytes)),
			red,
			fmt.Sprintf("%d", len(f.Findings)),
		})
	}
	r.out.Rows(rows)
	r.out.Println()
}

func (r *REPL) effectiveModel(providerName string) string {
	if ov := r.modelOverrides[providerName]; ov != "" {
		return ov
	}
	return r.cfg.ProviderConfig(providerName).Model
}

func sortedMapKeys(m map[string]string) []string {
	out := make([]string, 0, len(m))
	for k := range m {
		out = append(out, k)
	}
	sort.Strings(out)
	return out
}

func formatReportedTokens(val int64, reported bool) string {
	if !reported {
		return "NOT REPORTED"
	}
	return ui.Num(val) + " tokens"
}

func formatReportedShort(val int64, reported bool) string {
	if !reported {
		return "NOT REPORTED"
	}
	return ui.Num(val)
}

func formatBytes(n int64) string {
	if n < 0 {
		n = 0
	}
	const (
		kb = 1024
		mb = 1024 * kb
		gb = 1024 * mb
	)
	switch {
	case n >= gb:
		return fmt.Sprintf("%.2f GiB", float64(n)/float64(gb))
	case n >= mb:
		return fmt.Sprintf("%.2f MiB", float64(n)/float64(mb))
	case n >= kb:
		return fmt.Sprintf("%.1f KiB", float64(n)/float64(kb))
	default:
		return fmt.Sprintf("%d B", n)
	}
}

func checkpointSession(ref *checkpoint.SessionRef) string {
	if ref == nil {
		return "—"
	}
	out := ref.SessionID + " (" + ref.Provider + ")"
	if ref.Interrupted {
		out += " interrupted"
	}
	return out
}
