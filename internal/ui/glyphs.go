package ui

import (
	"math"
	"os"
	"runtime"
	"strings"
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
	return localeIsUTF8(os.Getenv("LC_ALL"), os.Getenv("LC_CTYPE"), os.Getenv("LANG"))
}

// localeIsUTF8 applies POSIX precedence: the first non-empty of LC_ALL,
// LC_CTYPE and LANG names the character set. No locale at all counts as
// UTF-8 (modern terminals default to it).
func localeIsUTF8(lcAll, lcCtype, lang string) bool {
	loc := lcAll
	if loc == "" {
		loc = lcCtype
	}
	if loc == "" {
		loc = lang
	}
	loc = strings.ToUpper(loc)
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

// Bar renders a usage bar of width cells filled to pct (0-100, clamped for
// drawing only). Used and remaining cells use different glyphs, so the bar
// reads correctly without color.
func (p *Printer) Bar(pct float64, width int) string {
	if width < 4 {
		width = 4
	}
	if math.IsNaN(pct) || pct < 0 {
		// NaN (e.g. 0/0 usage) would make the cell count undefined.
		pct = 0
	}
	draw := pct
	if draw > 100 {
		draw = 100
	}
	filled := int(draw/100*float64(width) + 0.5)
	if filled < 0 {
		filled = 0
	} else if filled > width {
		filled = width
	}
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
