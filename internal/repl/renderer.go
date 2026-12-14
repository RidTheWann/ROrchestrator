package repl

import (
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/orchestrator"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/ui"
)

// StartupInfo holds the state shown on the interactive startup banner.
type StartupInfo struct {
	Version      string
	Providers    []orchestrator.ProviderStatus
	CacheEnabled bool
	CacheEntries int
	ProjectRoot  string
	ProviderMode string
	SessionLabel string
}

// Renderer formats the interactive startup banner, stage indicators, streaming
// agent responses, and concise post-task summaries.
type Renderer struct {
	w           io.Writer
	out         *ui.Printer
	interactive bool
	widthFn     func() int
}

// NewRenderer builds a renderer using an existing ui.Printer.
func NewRenderer(w io.Writer, out *ui.Printer, interactive bool, widthFn func() int) *Renderer {
	if widthFn == nil {
		widthFn = func() int { return 80 }
	}
	return &Renderer{w: w, out: out, interactive: interactive, widthFn: widthFn}
}

// Prompt returns the styled primary interactive prompt string.
func (r *Renderer) Prompt() string {
	return r.PromptFor("auto")
}

// PromptFor returns the prompt string with an active provider badge when pinned.
func (r *Renderer) PromptFor(providerMode string) string {
	tag := ""
	switch providerMode {
	case "claude":
		tag = " (claude)"
	case "antigravity":
		tag = " (agy)"
	}
	if r.interactive {
		if tag != "" {
			return r.out.Cyan("/RO") + r.out.Dim(tag) + " " + r.out.Bold(">") + " "
		}
		return r.out.Cyan("/RO") + " " + r.out.Bold(">") + " "
	}
	return "/RO" + tag + " > "
}

// ContinuationPrompt returns the prompt shown for multiline continuations.
func (r *Renderer) ContinuationPrompt() string {
	if r.interactive {
		return r.out.Dim("... > ")
	}
	return "... > "
}

// ClearScreen clears the terminal when interactive, otherwise prints a newline.
func (r *Renderer) ClearScreen() {
	if r.interactive && os.Getenv("TERM") != "dumb" {
		_, _ = io.WriteString(r.w, "\x1b[2J\x1b[H")
		return
	}
	_, _ = io.WriteString(r.w, "\n")
}

// StartupScreen draws the minimal boxed startup banner.
func (r *Renderer) StartupScreen(info StartupInfo) {
	inner := 52
	if w := r.widthFn(); w > 36 && w-4 < inner {
		inner = w - 4
	}
	if inner < 36 {
		inner = 36
	}
	rule := "+" + strings.Repeat("-", inner) + "+"
	center := func(s string) string {
		n := visibleLen(s)
		if n >= inner {
			return "|" + truncateText(s, inner) + "|"
		}
		left := (inner - n) / 2
		right := inner - n - left
		return "|" + strings.Repeat(" ", left) + s + strings.Repeat(" ", right) + "|"
	}
	kv := func(label, val string) string {
		prefix := fmt.Sprintf(" %-12s : ", label)
		avail := inner - len(prefix) - 1
		if avail < 6 {
			avail = 6
		}
		v := truncateText(val, avail)
		pad := inner - len(prefix) - visibleLen(v)
		if pad < 0 {
			pad = 0
		}
		return "|" + prefix + v + strings.Repeat(" ", pad) + "|"
	}

	claudeState := formatProviderStartupState(info.Providers, "claude")
	agyState := formatProviderStartupState(info.Providers, "antigravity")
	cacheState := "Disabled"
	if info.CacheEnabled {
		cacheState = "Active"
		if info.CacheEntries > 0 {
			cacheState = fmt.Sprintf("Active (%s entries)", ui.Num(int64(info.CacheEntries)))
		}
	}
	sessionLabel := info.SessionLabel
	if sessionLabel == "" {
		sessionLabel = "Ready"
	}

	r.out.Println(rule)
	r.out.Println(center(r.out.Bold("RORCHESTRATOR")))
	r.out.Println(center(r.out.Dim("AI Coding Assistant")))
	r.out.Println(rule)
	r.out.Println(kv("Version", info.Version))
	r.out.Println(kv("Claude Code", claudeState))
	r.out.Println(kv("Antigravity", agyState))
	r.out.Println(kv("Cache Engine", cacheState))
	r.out.Println(rule)
	r.out.Println(kv("Project", shortenHome(info.ProjectRoot)))
	r.out.Println(kv("Provider", strings.ToUpper(info.ProviderMode)))
	r.out.Println(kv("Session", sessionLabel))
	r.out.Println(rule)
	r.out.Println(r.out.Dim("Type a coding task, or /help for commands. Ctrl+D or /exit to quit."))
	r.out.Println()
}

func formatProviderStartupState(statuses []orchestrator.ProviderStatus, name string) string {
	for _, s := range statuses {
		if s.Name != name {
			continue
		}
		switch {
		case !s.Enabled:
			return "Disabled"
		case !s.Installed:
			return "Not installed"
		case s.Auth.State == provider.AuthOK:
			return "Connected"
		case s.Auth.State == provider.AuthMissing:
			return "Not signed in"
		default:
			return "Installed (auth unknown)"
		}
	}
	return "Not installed"
}

func shortenHome(p string) string {
	home, err := os.UserHomeDir()
	if err != nil || home == "" {
		return p
	}
	cleanHome := filepath.Clean(home)
	cleanP := filepath.Clean(p)
	if cleanP == cleanHome {
		return "~"
	}
	sep := string(filepath.Separator)
	if strings.HasPrefix(cleanP, cleanHome+sep) {
		return "~" + cleanP[len(cleanHome):]
	}
	return p
}

func truncateText(s string, maxCols int) string {
	if maxCols <= 0 || visibleLen(s) <= maxCols {
		return s
	}
	// Strip-safe truncation for plain text.
	rs := []rune(s)
	if len(rs) <= maxCols {
		return s
	}
	if maxCols <= 1 {
		return "…"
	}
	return string(rs[:maxCols-1]) + "…"
}

// TaskReporter implements orchestrator.Reporter for interactive runs, showing
// concise bracketed stage indicators ([INDEX], [CACHE], [ROUTE], [CONTEXT],
// [EXECUTE], [VERIFY]) and streaming provider output cleanly.
type TaskReporter struct {
	mu      sync.Mutex
	out     *ui.Printer
	verbose bool
	quiet   bool
}

// NewTaskReporter returns a reporter for one interactive task run.
func NewTaskReporter(out *ui.Printer, quiet, verbose bool) *TaskReporter {
	return &TaskReporter{out: out, quiet: quiet, verbose: verbose}
}

// Stage implements orchestrator.Reporter.
func (t *TaskReporter) Stage(name, detail string) {
	if t.quiet {
		return
	}
	t.mu.Lock()
	defer t.mu.Unlock()
	tag := "[" + strings.ToUpper(name) + "]"
	t.out.Println(t.out.Cyan(tag) + " " + detail)
}

// Info implements orchestrator.Reporter.
func (t *TaskReporter) Info(msg string) {
	if t.quiet {
		return
	}
	t.mu.Lock()
	defer t.mu.Unlock()
	if t.verbose || strings.HasPrefix(msg, "resuming session") || strings.HasPrefix(msg, "passed") || strings.HasPrefix(msg, "failed") || strings.HasPrefix(msg, "skipped") {
		t.out.Println("  " + t.out.Dim(msg))
	}
}

// Warn implements orchestrator.Reporter.
func (t *TaskReporter) Warn(msg string) {
	t.mu.Lock()
	defer t.mu.Unlock()
	t.out.Warn(msg)
}

// AgentEvent implements orchestrator.Reporter.
func (t *TaskReporter) AgentEvent(providerName string, ev provider.Event) {
	t.out.AgentEvent(providerName, ev)
}

// RunSummary prints a concise post-task summary before returning to the prompt.
func (r *Renderer) RunSummary(rep *orchestrator.RunReport) {
	if rep == nil {
		return
	}
	r.out.Flush()
	r.out.Println()

	statusWord := map[string]string{
		orchestrator.StatusSuccess:            "SUCCESS",
		orchestrator.StatusVerificationFailed: "VERIFICATION FAILED",
		orchestrator.StatusUnverified:         "UNVERIFIED",
		orchestrator.StatusNoChanges:          "NO CHANGES",
		orchestrator.StatusProviderError:      "ERROR",
		orchestrator.StatusCanceled:           "CANCELED",
	}[rep.Status]
	if statusWord == "" {
		statusWord = strings.ToUpper(rep.Status)
	}

	parts := []string{
		r.out.Badge(statusWord),
		fmt.Sprintf("%s (%s)", rep.Decision.Primary, rep.Decision.Role),
		rep.Duration.Round(100 * time.Millisecond).String(),
	}
	if rep.Session != "" {
		parts = append(parts, "session "+shortID(rep.Session))
	}
	r.out.Println(strings.Join(parts, " · "))

	if rep.FailoverFrom != "" {
		r.out.Println("  " + r.out.Yellow(fmt.Sprintf("Failover: %s → %s", rep.FailoverFrom, rep.Decision.Primary)))
	}
	if len(rep.ChangedFiles) > 0 {
		files := rep.ChangedFiles
		suffix := ""
		if len(files) > 8 {
			files = files[:8]
			suffix = fmt.Sprintf(" (+%d more)", len(rep.ChangedFiles)-8)
		}
		r.out.Println("  " + r.out.Dim("Changed: "+strings.Join(files, ", ")+suffix))
		r.out.Println("  " + r.out.Dim("Actions: /diff · /review --cross · /undo"))
	}
	if v := rep.Verification; v != nil {
		r.out.Println("  " + r.out.Dim(fmt.Sprintf("Verification: %d ran, %d failed, %d skipped", v.Ran, v.Failed, v.Skipped)))
	} else if rep.VerifyNote != "" {
		r.out.Println("  " + r.out.Dim("Verification: "+rep.VerifyNote))
	}
	if u := rep.Reported; u.Reported {
		cr := "not reported"
		if u.CacheReadReported {
			cr = ui.Num(u.CacheReadTokens)
		}
		cw := "not reported"
		if u.CacheWriteReported {
			cw = ui.Num(u.CacheWriteTokens)
		}
		line := fmt.Sprintf("Usage (provider): input %s · output %s · cache read %s · cache write %s",
			ui.Num(u.InputTokens), ui.Num(u.OutputTokens), cr, cw)
		if u.CostReported {
			line += fmt.Sprintf(" · cost $%.4f", u.CostUSD)
		}
		r.out.Println("  " + r.out.Dim(line))
	}
	if rep.LocalCache.Hits > 0 || rep.IndexStats.Reused > 0 {
		r.out.Println("  " + r.out.Dim(fmt.Sprintf("Local cache: %d index reused · %d cache hits · %d cache misses",
			rep.IndexStats.Reused, rep.LocalCache.Hits, rep.LocalCache.Misses)))
	}
	if len(rep.Warnings) > 0 {
		for _, w := range rep.Warnings {
			r.out.Warn(w)
		}
	}
	r.out.Println()
}

func shortID(s string) string {
	if len(s) > 13 {
		return s[:13] + "…"
	}
	return s
}
