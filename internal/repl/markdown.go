package repl

import (
	"regexp"
	"strings"

	"github.com/RidTheWann/ROrchestrator/internal/ui"
)

// mdRenderer formats streamed agent text line by line: fenced code blocks
// get a gutter and a language label, diff lines keep their +/- markers
// (color is never the only indicator), headings are bold and bullets are
// normalized. Without color the text stays readable as plain Markdown.
type mdRenderer struct {
	out     *ui.Printer
	inFence bool
	lang    string
}

var (
	fenceRe      = regexp.MustCompile("^\\s*(```|~~~)\\s*([A-Za-z0-9_+.-]*)\\s*$")
	headingRe    = regexp.MustCompile(`^(#{1,6})\s+(.*)$`)
	bulletRe     = regexp.MustCompile(`^(\s*)[-*+]\s+(.*)$`)
	inlineCodeRe = regexp.MustCompile("`([^`]+)`")
	boldRe       = regexp.MustCompile(`\*\*([^*]+)\*\*`)
)

func (m *mdRenderer) glyphs() (bar, top, bottom, bullet string) {
	if m.out.ASCII() {
		return "|", "+--", "+--", "*"
	}
	return "│", "┌─", "└─", "•"
}

// Line returns the formatted form of one complete line (without "\n").
func (m *mdRenderer) Line(line string) string {
	bar, top, bottom, bullet := m.glyphs()
	if f := fenceRe.FindStringSubmatch(line); f != nil {
		if !m.inFence {
			m.inFence, m.lang = true, strings.ToLower(f[2])
			label := "code"
			if m.lang != "" {
				label = m.lang
			}
			return m.out.Dim(top + " " + label)
		}
		m.inFence, m.lang = false, ""
		return m.out.Dim(bottom)
	}
	if m.inFence {
		body := line
		if m.lang == "diff" || m.lang == "patch" {
			body = m.diffLine(line)
		}
		return m.out.Dim(bar) + " " + body
	}
	if !m.out.Color() {
		return line
	}
	if h := headingRe.FindStringSubmatch(line); h != nil {
		return m.out.Bold(h[2])
	}
	if b := bulletRe.FindStringSubmatch(line); b != nil {
		line = b[1] + bullet + " " + b[2]
	}
	return m.inline(line)
}

// inline styles inline code spans and, outside them only, bold text: the
// text of a code span is shown as written (`**/*.go` keeps its asterisks).
func (m *mdRenderer) inline(line string) string {
	var b strings.Builder
	for {
		loc := inlineCodeRe.FindStringIndex(line)
		if loc == nil {
			b.WriteString(m.emphasis(line))
			return b.String()
		}
		b.WriteString(m.emphasis(line[:loc[0]]))
		b.WriteString(m.out.Cyan(line[loc[0]:loc[1]]))
		line = line[loc[1]:]
	}
}

func (m *mdRenderer) emphasis(s string) string {
	return boldRe.ReplaceAllStringFunc(s, func(s string) string { return m.out.Bold(s[2 : len(s)-2]) })
}

func (m *mdRenderer) diffLine(line string) string {
	switch {
	case strings.HasPrefix(line, "+++"), strings.HasPrefix(line, "---"):
		return m.out.Bold(line)
	case strings.HasPrefix(line, "+"):
		return m.out.Green(line)
	case strings.HasPrefix(line, "-"):
		return m.out.Red(line)
	case strings.HasPrefix(line, "@@"):
		return m.out.Cyan(line)
	}
	return line
}
