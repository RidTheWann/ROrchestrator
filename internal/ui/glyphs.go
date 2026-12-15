package ui

import (
	"os"
	"runtime"
	"strings"
	"unicode"
)

// Glyphs is the set of symbols used for panels, bars and status markers.
// Every status glyph is paired with a word wherever it is shown, so color
// and symbols are never the only carrier of meaning.
type Glyphs struct {
	TL, TR, BL, BR, H, V, LT, RT string
	BarFull, BarEmpty            string
	OK, Fail, Warn, Run, Dot     string
	Arrow, Prompt, Branch, Sep   string
	QuoteBar                     string
	Spinner                      []string
	// Interactive-mode marks: provider identities, a tool call, its
	// result, the activity spark and the echoed user prompt.
	Claude, Agy, Tool, ToolResult, Spark, User, Stage string
}

var unicodeGlyphs = Glyphs{
	TL: "╭", TR: "╮", BL: "╰", BR: "╯", H: "─", V: "│", LT: "├", RT: "┤",
	BarFull: "█", BarEmpty: "░",
	OK: "✓", Fail: "✗", Warn: "!", Run: "◉", Dot: "●",
	Arrow: "↳", Prompt: "❯", Branch: "⎇", Sep: "·", QuoteBar: "▎",
	Spinner: []string{"⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"},
	Claude:  "●", Agy: "◆", Tool: toolMark(runtime.GOOS), ToolResult: "⎿", Spark: "✻", User: ">", Stage: "◦",
}

var asciiGlyphs = Glyphs{
	TL: "+", TR: "+", BL: "+", BR: "+", H: "-", V: "|", LT: "+", RT: "+",
	BarFull: "#", BarEmpty: "-",
	OK: "+", Fail: "x", Warn: "!", Run: "*", Dot: "*",
	Arrow: "->", Prompt: ">", Branch: "br:", Sep: "|", QuoteBar: "|",
	Spinner: []string{"|", "/", "-", `\`},
	Claude:  "*", Agy: "#", Tool: "*", ToolResult: "|", Spark: "*", User: ">", Stage: "-",
}

// toolMark is the tool-call mark. Windows consoles draw "⏺" (U+23FA) as
// a colored emoji square, so Windows gets "●", as Claude Code does there.
func toolMark(goos string) string {
	if goos == "windows" {
		return "●"
	}
	return "⏺"
}

// UnicodeSupported reports whether box-drawing glyphs should be used.
// RO_ASCII=1 forces ASCII; TERM=dumb and the Linux virtual console use
// ASCII; a non-UTF-8 locale on Unix uses ASCII.
func UnicodeSupported() bool {
	if v := os.Getenv("RO_ASCII"); v != "" && v != "0" {
		return false
	}
	switch os.Getenv("TERM") {
	case "dumb", "linux":
		return false
	}
	if os.PathSeparator == '\\' {
		return true
	}
	loc := strings.ToUpper(os.Getenv("LC_ALL") + os.Getenv("LC_CTYPE") + os.Getenv("LANG"))
	return loc == "" || strings.Contains(loc, "UTF-8") || strings.Contains(loc, "UTF8")
}

// G returns the glyph set for this printer.
func (p *Printer) G() Glyphs {
	if p.ascii {
		return asciiGlyphs
	}
	return unicodeGlyphs
}

// SetASCII forces the ASCII glyph set.
func (p *Printer) SetASCII(v bool) { p.ascii = v }

// Color reports whether ANSI styling is enabled.
func (p *Printer) Color() bool { return p.color }

// Writer returns the underlying writer.
func (p *Printer) Writer() interface{ Write([]byte) (int, error) } { return p.w }

// VisibleLen returns the printable column width of s, ignoring ANSI escape
// sequences and counting wide runes as two columns.
func VisibleLen(s string) int {
	inEsc := false
	n := 0
	for _, r := range s {
		if inEsc {
			if (r >= 'A' && r <= 'Z') || (r >= 'a' && r <= 'z') {
				inEsc = false
			}
			continue
		}
		if r == 0x1b {
			inEsc = true
			continue
		}
		n += RuneWidth(r)
	}
	return n
}

// RuneWidth returns the terminal column width of r.
func RuneWidth(r rune) int {
	if r < 0x20 || unicode.Is(unicode.Mn, r) || unicode.Is(unicode.Me, r) {
		return 0
	}
	if r >= 0x1100 && (r <= 0x115f || r == 0x2329 || r == 0x232a ||
		(r >= 0x2e80 && r <= 0xa4cf && r != 0x303f) ||
		(r >= 0xac00 && r <= 0xd7a3) ||
		(r >= 0xf900 && r <= 0xfaff) ||
		(r >= 0xfe10 && r <= 0xfe19) ||
		(r >= 0xfe30 && r <= 0xfe6f) ||
		(r >= 0xff00 && r <= 0xff60) ||
		(r >= 0xffe0 && r <= 0xffe6) ||
		(r >= 0x1f300 && r <= 0x1f9ff)) {
		return 2
	}
	return 1
}

// TruncateVisible shortens s to at most cols visible columns, preserving
// ANSI sequences and appending "…" (or "~" in ASCII mode) when cut.
func TruncateVisible(s string, cols int, ellipsis string) string {
	if cols <= 0 {
		return ""
	}
	if VisibleLen(s) <= cols {
		return s
	}
	ew := VisibleLen(ellipsis)
	var b strings.Builder
	n := 0
	inEsc := false
	for _, r := range s {
		if inEsc {
			b.WriteRune(r)
			if (r >= 'A' && r <= 'Z') || (r >= 'a' && r <= 'z') {
				inEsc = false
			}
			continue
		}
		if r == 0x1b {
			inEsc = true
			b.WriteRune(r)
			continue
		}
		w := RuneWidth(r)
		if n+w > cols-ew {
			break
		}
		b.WriteRune(r)
		n += w
	}
	b.WriteString(ellipsis)
	if strings.Contains(s, "\x1b[") {
		b.WriteString(reset)
	}
	return b.String()
}

// PadRight pads s with spaces to cols visible columns (truncating if longer).
func PadRight(s string, cols int) string {
	n := VisibleLen(s)
	if n > cols {
		return TruncateVisible(s, cols, "…")
	}
	return s + strings.Repeat(" ", cols-n)
}

// Bar renders a usage bar of width cells filled to pct (0-100, clamped for
// drawing only). Used and remaining cells use different glyphs, so the bar
// reads correctly without color.
func (p *Printer) Bar(pct float64, width int) string {
	if width < 4 {
		width = 4
	}
	if pct < 0 {
		pct = 0
	}
	draw := pct
	if draw > 100 {
		draw = 100
	}
	filled := int(draw/100*float64(width) + 0.5)
	g := p.G()
	full := strings.Repeat(g.BarFull, filled)
	empty := strings.Repeat(g.BarEmpty, width-filled)
	switch {
	case pct >= 90:
		full = p.Red(full)
	case pct >= 70:
		full = p.Yellow(full)
	default:
		full = p.Green(full)
	}
	return "[" + full + p.Dim(empty) + "]"
}

// Box renders lines inside a rounded panel of the given outer width. A line
// equal to "\x00rule" draws a separator.
func (p *Printer) Box(title string, lines []string, width int) []string {
	g := p.G()
	if width < 20 {
		width = 20
	}
	inner := width - 4
	var out []string
	if title != "" {
		t := " " + p.Bold(title) + " "
		out = append(out, p.Dim(g.TL+g.H)+t+p.Dim(strings.Repeat(g.H, max0(width-3-VisibleLen(t)))+g.TR))
	} else {
		out = append(out, p.Dim(g.TL+strings.Repeat(g.H, width-2)+g.TR))
	}
	for _, l := range lines {
		if l == BoxRule {
			out = append(out, p.Dim(g.LT+strings.Repeat(g.H, width-2)+g.RT))
			continue
		}
		out = append(out, p.Dim(g.V)+" "+PadRight(l, inner)+" "+p.Dim(g.V))
	}
	out = append(out, p.Dim(g.BL+strings.Repeat(g.H, width-2)+g.BR))
	return out
}

// BoxRule marks a separator line in Box.
const BoxRule = "\x00rule"

func max0(n int) int {
	if n < 0 {
		return 0
	}
	return n
}
