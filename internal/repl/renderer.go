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
	Routing      string
	// Accounts maps a provider to the account label shown for it, such
	// as "work (Max)"; empty means the provider's own login.
	Accounts map[string]string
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

// StartupScreen draws the startup banner: a rounded box titled with the
// version, the project, one line of provider identities and a dim line of
// cache and routing state.
func (r *Renderer) StartupScreen(info StartupInfo) {
	width := 64
	if w := r.widthFn() - 1; w < width {
		width = w
	}
	if width < 30 {
		width = 30
	}
	inner := width - 4

	ident := func(name, label string) string {
		state := formatProviderStartupState(info.Providers, name)
		text := state
		if state == "Connected" {
			if a := info.Accounts[name]; a != "" {
				text = a
			}
		}
		head := r.out.ProviderMark(name) + " " + r.out.ProviderColor(name, label)
		if state != "Connected" {
			return head + " " + r.out.Dim(text)
		}
		return head + "  " + text
	}
	cacheState := "cache off"
	if info.CacheEnabled {
		cacheState = "cache on"
		if info.CacheEntries > 0 {
			cacheState = fmt.Sprintf("cache on (%s entries)", ui.Num(int64(info.CacheEntries)))
		}
	}
	meta := []string{cacheState}
	if info.Routing != "" {
		meta = append(meta, "routing "+info.Routing)
	}
	if info.ProviderMode != "" && info.ProviderMode != "auto" {
		meta = append(meta, "provider "+displayProvider(info.ProviderMode))
	}

	lines := []string{
		truncateText(shortenHome(info.ProjectRoot), inner),
		ident("claude", "claude") + "   " + ident("antigravity", "agy"),
		r.out.Dim(strings.Join(meta, " · ")),
	}
	for _, l := range r.out.Box("RO "+info.Version, lines, width) {
		r.out.Println(l)
	}
	r.out.Println(r.out.Dim(truncateText("  Type a task, /help for commands, Ctrl+D or /exit to quit.", width)))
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

// TaskReporter implements orchestrator.Reporter for interactive runs. Each
// response gets a header marked and colored per provider (with account,
// model and effort), tool calls show as "⏺ Tool(detail)" ("● Tool(detail)" on Windows), and responses are
// formatted as Markdown. While the activity indicator runs, preparation
// stages only update its label; otherwise they print as dim "◦ Stage ·
// detail" lines. Milestones (verification, fixes, reviews, failover) always
// print.
type TaskReporter struct {
	mu      sync.Mutex
	out     *ui.Printer
	verbose bool
	quiet   bool
	// live is set while the activity indicator owns the bottom line.
	live bool
	// onStage, when set, receives the current activity ("Gathering
	// context") for an indicator drawn elsewhere (the dock).
	onStage func(string)
	// printed is set once anything was printed: a new response header is
	// then set apart by a blank line.
	printed bool

	// Per provider (Arena runs two at once): Markdown state, partial line
	// of streamed text, whether its response header is printed for the
	// current invocation, and who runs that invocation.
	md      map[string]*mdRenderer
	pending map[string]*strings.Builder
	header  map[string]bool
	seen    map[string]bool
	info    map[string]orchestrator.InvocationInfo

	// activity indicator
	spinning bool
	drawn    bool
	stop     chan struct{}
	done     chan struct{}
	lastOut  time.Time
	start    time.Time
	stage    string
}

// NewTaskReporter returns a reporter for one interactive task run.
func NewTaskReporter(out *ui.Printer, quiet, verbose bool) *TaskReporter {
	return &TaskReporter{out: out, quiet: quiet, verbose: verbose,
		md: map[string]*mdRenderer{}, pending: map[string]*strings.Builder{}, header: map[string]bool{},
		seen: map[string]bool{}, info: map[string]orchestrator.InvocationInfo{}}
}

// SetActivity sends the current activity to f instead of drawing an
// indicator: preparation stages then collapse into it.
func (t *TaskReporter) SetActivity(f func(string)) {
	t.mu.Lock()
	defer t.mu.Unlock()
	t.onStage, t.live = f, f != nil
}

// println prints a line of the response.
func (t *TaskReporter) println(s string) {
	t.printed = true
	t.out.Println(s)
}

// SetLive tells the reporter whether a live activity indicator is shown
// (StartActivity sets it). Without one, preparation stages print as lines.
func (t *TaskReporter) SetLive(v bool) {
	t.mu.Lock()
	defer t.mu.Unlock()
	t.live = v
}

// StartActivity shows an activity indicator (current stage and elapsed time)
// whenever nothing has been printed for a moment. Only for terminals.
func (t *TaskReporter) StartActivity() {
	t.mu.Lock()
	defer t.mu.Unlock()
	if t.quiet || t.spinning {
		return
	}
	t.spinning, t.live, t.start, t.lastOut = true, true, time.Now(), time.Now()
	t.stop, t.done = make(chan struct{}), make(chan struct{})
	go t.spin(t.stop, t.done)
}

// StopActivity removes the indicator and ends any partial response line.
func (t *TaskReporter) StopActivity() {
	t.mu.Lock()
	if t.spinning {
		t.spinning = false
		close(t.stop)
		done := t.done
		t.mu.Unlock()
		<-done
		t.mu.Lock()
	}
	t.live = false
	t.clearLocked()
	t.flushLocked()
	t.mu.Unlock()
}

func (t *TaskReporter) spin(stop, done chan struct{}) {
	defer close(done)
	g := t.out.G()
	tick := time.NewTicker(120 * time.Millisecond)
	defer tick.Stop()
	i := 0
	for {
		select {
		case <-stop:
			return
		case <-tick.C:
		}
		t.mu.Lock()
		if t.pendingLen() == 0 && time.Since(t.lastOut) > 700*time.Millisecond {
			label := "Working"
			if t.stage != "" {
				label = t.stage
			}
			el := time.Since(t.start).Round(time.Second)
			frame := g.Spinner[i%len(g.Spinner)]
			if i%len(g.Spinner) < len(g.Spinner)/2 {
				frame = g.Spark
			}
			line := t.out.Orange(frame) + " " + label + "… " + t.out.Dim(fmt.Sprintf("· %s · Ctrl+C to stop", el))
			_, _ = io.WriteString(t.out.Writer(), "\r\x1b[2K"+line)
			t.drawn = true
			i++
		}
		t.mu.Unlock()
	}
}

// clearLocked erases the indicator line before other output.
func (t *TaskReporter) clearLocked() {
	if t.drawn {
		_, _ = io.WriteString(t.out.Writer(), "\r\x1b[2K")
		t.drawn = false
	}
	t.lastOut = time.Now()
}

func (t *TaskReporter) pendingLen() int {
	n := 0
	for _, b := range t.pending {
		n += b.Len()
	}
	return n
}

// flushLocked prints partial response lines.
func (t *TaskReporter) flushLocked() {
	for name, b := range t.pending {
		if b.Len() > 0 {
			t.println(t.prefix(name) + t.mdFor(name).Line(b.String()))
			b.Reset()
		}
	}
}

func (t *TaskReporter) mdFor(name string) *mdRenderer {
	m := t.md[name]
	if m == nil {
		m = &mdRenderer{out: t.out}
		t.md[name] = m
	}
	return m
}

// prefix indents response lines; with several providers streaming at once
// each line names its provider.
func (t *TaskReporter) prefix(name string) string {
	if len(t.seen) > 1 {
		return "  " + t.out.ProviderColor(name, name) + " "
	}
	return "  "
}

// headerLocked prints the response header of a provider's current
// invocation once: "● claude · account · model · effort".
func (t *TaskReporter) headerLocked(name string) {
	if t.header[name] {
		return
	}
	t.header[name], t.seen[name] = true, true
	if t.printed {
		t.println("")
	}
	parts := []string{t.out.Bold(t.out.ProviderColor(name, displayProvider(name)))}
	in := t.info[name]
	for _, v := range []string{in.Account, in.Model, in.Effort} {
		if v != "" {
			parts = append(parts, v)
		}
	}
	t.println(t.out.ProviderMark(name) + " " + strings.Join(parts, t.out.Dim(" · ")))
}

func displayProvider(name string) string {
	if name == "antigravity" {
		return "agy"
	}
	return name
}

// Invocation implements orchestrator.InvocationReporter: the next output
// of this provider starts a new response with a header naming it.
func (t *TaskReporter) Invocation(in orchestrator.InvocationInfo) {
	t.mu.Lock()
	defer t.mu.Unlock()
	t.info[in.Provider] = in
	t.header[in.Provider] = false
}

// Flush ends any partial response line.
func (t *TaskReporter) Flush() {
	t.mu.Lock()
	defer t.mu.Unlock()
	t.clearLocked()
	t.flushLocked()
}

// stageLabels are the preparation stages and their activity labels. These
// only update the indicator while it runs; other stages are milestones.
var stageLabels = map[string]string{
	"index":           "Indexing project",
	"cache":           "Checking cache",
	"providers":       "Detecting providers",
	"context":         "Gathering context",
	"provider router": "Choosing provider",
	"router":          "Choosing model",
	"route":           "Routing",
	"account":         "Selecting account",
	"execute":         "Working",
	"session":         "Sending session context",
}

// Stage implements orchestrator.Reporter.
func (t *TaskReporter) Stage(name, detail string) {
	if t.quiet {
		return
	}
	t.mu.Lock()
	defer t.mu.Unlock()
	key := strings.ToLower(name)
	label, prep := stageLabels[key]
	if !prep {
		label = name
	}
	t.stage = label
	if t.onStage != nil {
		t.onStage(label)
	}
	if prep && t.live && !t.verbose {
		return
	}
	t.clearLocked()
	t.flushLocked()
	line := t.out.Dim(t.out.G().Stage+" ") + name + t.out.Dim(" · "+detail)
	switch {
	case key == "failover":
		line = t.out.Yellow(t.out.G().Warn + " " + name + " · " + detail)
	case prep:
		line = t.out.Dim(t.out.G().Stage + " " + name + " · " + detail)
	}
	t.println(line)
}

// Info implements orchestrator.Reporter.
func (t *TaskReporter) Info(msg string) {
	if t.quiet {
		return
	}
	t.mu.Lock()
	defer t.mu.Unlock()
	if t.verbose || strings.HasPrefix(msg, "resuming session") || strings.HasPrefix(msg, "passed") || strings.HasPrefix(msg, "failed") ||
		strings.HasPrefix(msg, "skipped") || strings.HasPrefix(msg, "router: ") {
		t.clearLocked()
		t.flushLocked()
		t.println("  " + t.out.Dim(msg))
	}
}

// Warn implements orchestrator.Reporter.
func (t *TaskReporter) Warn(msg string) {
	t.mu.Lock()
	defer t.mu.Unlock()
	t.clearLocked()
	t.flushLocked()
	t.printed = true
	t.out.Warn(msg)
}

// AgentEvent implements orchestrator.Reporter.
func (t *TaskReporter) AgentEvent(providerName string, ev provider.Event) {
	if t.quiet {
		return
	}
	t.mu.Lock()
	defer t.mu.Unlock()
	g := t.out.G()
	switch ev.Type {
	case provider.EventText:
	case provider.EventToolUse:
		t.clearLocked()
		t.flushLocked()
		t.headerLocked(providerName)
		call := t.out.Bold(ev.Tool)
		if ev.Detail != "" {
			call += t.out.Dim("(" + ev.Detail + ")")
		}
		t.println(t.prefix(providerName) + t.out.ProviderColor(providerName, g.Tool) + " " + call)
		return
	case provider.EventToolResult:
		if !ev.IsError {
			return
		}
		t.clearLocked()
		t.flushLocked()
		msg := firstLine(ev.Detail)
		if msg == "" {
			msg = "failed"
		}
		t.println(t.prefix(providerName) + "  " + t.out.Dim(g.ToolResult+" ") + t.out.Red(truncateText(msg, 200)))
		return
	default:
		if ev.Type == provider.EventWarning || t.verbose {
			t.clearLocked()
			t.flushLocked()
		}
		t.out.AgentEvent(providerName, ev)
		return
	}
	t.clearLocked()
	t.headerLocked(providerName)
	b := t.pending[providerName]
	if b == nil {
		b = &strings.Builder{}
		t.pending[providerName] = b
	}
	b.WriteString(ev.Text)
	for {
		buf := b.String()
		i := strings.IndexByte(buf, '\n')
		if i < 0 {
			break
		}
		t.println(t.prefix(providerName) + t.mdFor(providerName).Line(strings.TrimRight(buf[:i], "\r")))
		b.Reset()
		b.WriteString(buf[i+1:])
	}
}

func firstLine(s string) string {
	s = strings.TrimSpace(s)
	if i := strings.IndexByte(s, '\n'); i >= 0 {
		s = s[:i]
	}
	return strings.TrimSpace(s)
}

// RunSummary prints a concise post-task summary before returning to the prompt.
func (r *Renderer) RunSummary(rep *orchestrator.RunReport) {
	if rep == nil {
		return
	}
	r.out.Flush()
	r.out.Println()

	parts := []string{r.statusMark(rep.Status)}
	if p := rep.Decision.Primary; p != "" {
		parts = append(parts, fmt.Sprintf("%s (%s)", r.out.ProviderColor(p, displayProvider(p)), rep.Decision.Role))
	}
	parts = append(parts, rep.Duration.Round(100*time.Millisecond).String())
	if u := rep.Reported; u.Reported && u.CostReported {
		parts = append(parts, fmt.Sprintf("$%.4f", u.CostUSD))
	}
	if rep.Session != "" {
		parts = append(parts, "session "+shortID(rep.Session))
	}
	r.out.Println(strings.Join(parts, " · "))

	if rep.FailoverFrom != "" {
		msg := fmt.Sprintf("Failover: %s → %s", rep.FailoverFrom, rep.Decision.Primary)
		if rep.FailoverReason != "" {
			msg += " (" + rep.FailoverReason + ")"
		}
		r.out.Println("  " + r.out.Yellow(msg))
	}
	if line := rep.Collaboration.Line(rep.Decision.Primary); line != "" {
		r.out.Println("  " + r.out.Dim("Collaboration: "+line))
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
	if line := orchestrator.VerificationLine(rep); line != "" {
		r.out.Println("  " + r.out.Dim("Verification: "+line))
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
	r.out.Println("  " + r.out.Dim("Time: "+rep.Timings.String()))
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

// statusMark is the run summary's leading glyph and word, colored by how
// the run ended: "✓ Done", "✗ Failed", "! No changes".
func (r *Renderer) statusMark(status string) string {
	g := r.out.G()
	word := orchestrator.StatusLabel(status)
	if word == "" {
		word = "Stopped"
	} else {
		word = word[:1] + strings.ToLower(word[1:])
	}
	switch status {
	case orchestrator.StatusSuccess, orchestrator.StatusUnverified:
		return r.out.Green(g.OK + " " + word)
	case orchestrator.StatusVerificationFailed, orchestrator.StatusProviderError:
		return r.out.Red(g.Fail + " " + word)
	default:
		return r.out.Yellow(g.Warn + " " + word)
	}
}

func shortID(s string) string {
	if len(s) > 13 {
		return s[:13] + "…"
	}
	return s
}
