// Package ui renders ROrchestrator's terminal output. It degrades to plain
// text when stdout is not a terminal or NO_COLOR is set, so output stays
// usable in CI logs and pipes.
package ui

import (
	"fmt"
	"io"
	"os"
	"strings"
	"sync"

	"github.com/RidTheWann/ROrchestrator/internal/provider"
)

// Printer writes styled output.
type Printer struct {
	mu      sync.Mutex
	w       io.Writer
	color   bool
	Quiet   bool
	Verbose bool
	// midLine tracks whether streamed agent text left the cursor mid-line.
	midLine bool
	// ascii selects the ASCII glyph set.
	ascii bool
}

// New creates a printer. mode is auto|always|never.
func New(w io.Writer, mode string) *Printer {
	return &Printer{w: w, color: colorEnabled(w, mode), ascii: !UnicodeSupported()}
}

// ColorMode resolves mode ("auto", "always" or "never") for w to "always"
// or "never", so that a printer writing through a wrapper of w styles its
// output as if it wrote to w.
func ColorMode(w io.Writer, mode string) string {
	if colorEnabled(w, mode) {
		return "always"
	}
	return "never"
}

func colorEnabled(w io.Writer, mode string) bool {
	switch mode {
	case "always":
		return true
	case "never":
		return false
	}
	if os.Getenv("NO_COLOR") != "" || os.Getenv("TERM") == "dumb" {
		return false
	}
	return IsTerminal(w)
}

// IsTerminal reports whether w is a character device.
func IsTerminal(w any) bool {
	f, ok := w.(*os.File)
	if !ok {
		return false
	}
	st, err := f.Stat()
	return err == nil && st.Mode()&os.ModeCharDevice != 0
}

const (
	reset  = "\x1b[0m"
	bold   = "\x1b[1m"
	dim    = "\x1b[2m"
	red    = "\x1b[31m"
	green  = "\x1b[32m"
	yellow = "\x1b[33m"
	cyan   = "\x1b[36m"
	orange = "\x1b[38;5;208m"
	blue   = "\x1b[38;5;75m"
)

func (p *Printer) style(code, s string) string {
	if !p.color {
		return s
	}
	return code + s + reset
}

// Bold, Dim, Green, Red, Yellow, Cyan style text.
func (p *Printer) Bold(s string) string   { return p.style(bold, s) }
func (p *Printer) Dim(s string) string    { return p.style(dim, s) }
func (p *Printer) Green(s string) string  { return p.style(green, s) }
func (p *Printer) Red(s string) string    { return p.style(red, s) }
func (p *Printer) Yellow(s string) string { return p.style(yellow, s) }
func (p *Printer) Cyan(s string) string   { return p.style(cyan, s) }

// Orange and Blue are the provider colors of interactive mode (256-color).
func (p *Printer) Orange(s string) string { return p.style(orange, s) }
func (p *Printer) Blue(s string) string   { return p.style(blue, s) }

// ProviderColor colors s with a provider's color (claude orange, agy blue).
func (p *Printer) ProviderColor(name, s string) string {
	switch name {
	case "claude":
		return p.Orange(s)
	case "antigravity", "agy":
		return p.Blue(s)
	}
	return p.Bold(s)
}

// ProviderMark is a provider's colored identity mark (● claude, ◆ agy).
func (p *Printer) ProviderMark(name string) string {
	g := p.G()
	switch name {
	case "claude":
		return p.ProviderColor(name, g.Claude)
	case "antigravity", "agy":
		return p.ProviderColor(name, g.Agy)
	}
	return g.Dot
}

// Badge renders a status word coloured by meaning.
func (p *Printer) Badge(s string) string {
	switch strings.ToUpper(s) {
	case "CONNECTED", "ENABLED", "OK", "PASSED", "READY", "AUTHENTICATED", "SUCCESS", "DONE", "YES", "ACTIVE":
		return p.Green(s)
	case "MISSING", "FAILED", "ERROR", "NOT INSTALLED", "UNAUTHENTICATED", "NO", "EXPIRED", "UNAVAILABLE", "DISABLED", "REJECTED":
		return p.Red(s)
	default:
		return p.Yellow(s)
	}
}

func (p *Printer) endLine() {
	if p.midLine {
		fmt.Fprintln(p.w)
		p.midLine = false
	}
}

// Println prints a line.
func (p *Printer) Println(a ...any) {
	p.mu.Lock()
	defer p.mu.Unlock()
	p.endLine()
	fmt.Fprintln(p.w, a...)
}

// Printf prints formatted text.
func (p *Printer) Printf(format string, a ...any) {
	p.mu.Lock()
	defer p.mu.Unlock()
	p.endLine()
	fmt.Fprintf(p.w, format, a...)
}

// Title prints the product header.
func (p *Printer) Title(s string) {
	p.Println(p.Bold(s))
	p.Println()
}

// Section prints a section heading.
func (p *Printer) Section(s string) {
	p.Println(p.Bold(s + ":"))
}

// Rows prints aligned key/value rows.
func (p *Printer) Rows(rows [][]string) {
	p.mu.Lock()
	defer p.mu.Unlock()
	p.endLine()
	// Columns are padded by visible width: text/tabwriter counts the bytes
	// of color codes as columns and misaligns colored tables.
	for _, l := range AlignRows(rows, "  ", 2) {
		fmt.Fprintln(p.w, l)
	}
}

// Stage implements orchestrator.Reporter.
func (p *Printer) Stage(name, detail string) {
	if p.Quiet {
		return
	}
	line := p.Cyan("▸ "+name) + " " + p.Dim(detail)
	if !p.color {
		line = "> " + name + ": " + detail
	}
	p.Println(line)
}

// Info implements orchestrator.Reporter.
func (p *Printer) Info(msg string) {
	if p.Quiet {
		return
	}
	p.Println("  " + p.Dim(msg))
}

// Warn implements orchestrator.Reporter.
func (p *Printer) Warn(msg string) {
	p.mu.Lock()
	defer p.mu.Unlock()
	p.endLine()
	fmt.Fprintln(p.w, "  "+p.Yellow("! "+msg))
}

// Error prints an error line.
func (p *Printer) Error(msg string) {
	p.mu.Lock()
	defer p.mu.Unlock()
	p.endLine()
	fmt.Fprintln(p.w, p.Red("error: ")+msg)
}

// AgentEvent implements orchestrator.Reporter: tool calls are summarised
// and assistant text is streamed as it arrives.
func (p *Printer) AgentEvent(name string, ev provider.Event) {
	if p.Quiet {
		return
	}
	p.mu.Lock()
	defer p.mu.Unlock()
	switch ev.Type {
	case provider.EventInit:
		if p.Verbose {
			p.endLine()
			fmt.Fprintf(p.w, "  %s\n", p.Dim(fmt.Sprintf("%s session %s %s", name, ev.SessionID, ev.Model)))
		}
	case provider.EventToolUse:
		p.endLine()
		detail := ev.Detail
		if detail != "" {
			detail = " " + detail
		}
		fmt.Fprintf(p.w, "  %s\n", p.Dim("↳ "+ev.Tool+detail))
	case provider.EventToolResult:
		if ev.IsError && p.Verbose {
			p.endLine()
			fmt.Fprintf(p.w, "  %s\n", p.Dim("  tool error "+ev.Detail))
		}
	case provider.EventText:
		for _, part := range strings.SplitAfter(ev.Text, "\n") {
			if part == "" {
				continue
			}
			if !p.midLine {
				fmt.Fprint(p.w, "  ")
			}
			fmt.Fprint(p.w, part)
			p.midLine = !strings.HasSuffix(part, "\n")
		}
	case provider.EventWarning:
		p.endLine()
		fmt.Fprintln(p.w, "  "+p.Yellow("! "+ev.Detail))
	}
}

// Flush ends any partial line.
func (p *Printer) Flush() {
	p.mu.Lock()
	defer p.mu.Unlock()
	p.endLine()
}

// Num formats an integer with thousands separators.
func Num(n int64) string {
	neg := n < 0
	if neg {
		n = -n
	}
	s := fmt.Sprint(n)
	var b strings.Builder
	for i, c := range s {
		if i > 0 && (len(s)-i)%3 == 0 {
			b.WriteByte(',')
		}
		b.WriteRune(c)
	}
	if neg {
		return "-" + b.String()
	}
	return b.String()
}

// ASCII reports whether the printer uses the ASCII glyph set.
func (p *Printer) ASCII() bool { return p.ascii }

// Raw writes s as is (no indentation or line tracking changes beyond s).
func (p *Printer) Raw(s string) {
	p.mu.Lock()
	defer p.mu.Unlock()
	p.endLine()
	fmt.Fprint(p.w, s)
}
