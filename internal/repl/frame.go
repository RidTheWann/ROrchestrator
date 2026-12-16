package repl

import (
	"fmt"
	"strings"

	"github.com/RidTheWann/ROrchestrator/internal/ui"
)

// Frame draws the interactive input inside a rounded box with a footer
// below it, the way Claude Code and agy do. The editor uses it only in
// interactive TTY mode; piped input keeps the plain prompt.
type Frame struct {
	// G supplies the box-drawing glyphs (Unicode or ASCII).
	G ui.Glyphs
	// Dim styles the borders and the footer; nil means no styling.
	Dim func(string) string
	// Footer returns the lines shown under the box while typing (the
	// status line); it is consulted on every redraw.
	Footer func() []string
	// Echo returns what stays on screen once a line is submitted, in place
	// of the box. first is false for the continuation lines of a
	// multiline prompt. nil echoes prompt and text.
	Echo func(text string, first bool) string
}

func (f *Frame) dim(s string) string {
	if f.Dim == nil {
		return s
	}
	return f.Dim(s)
}

// frameContentWidth is the number of columns inside "│ " and " │" for a
// terminal of the given width. The box ends one column short of the right
// edge so a full row never makes the terminal wrap.
func frameContentWidth(width int) int {
	cw := width - 5
	if cw < 4 {
		cw = 4
	}
	return cw
}

// frameContent wraps prompt+buf into rows of cw columns. Continuation rows
// are indented under the text when the prompt is short. It returns the
// rows (each padded to exactly cw columns) and the cursor position inside
// them.
func frameContent(prompt string, buf []rune, cursor, cw int) (rows []string, curRow, curCol int) {
	pl := visibleLen(prompt)
	indent := pl
	if indent > cw/2 {
		indent = 0
	}
	var row strings.Builder
	row.WriteString(prompt)
	col := pl
	if col >= cw { // a prompt wider than the box (search mode on a narrow terminal)
		rows = append(rows, ui.TruncateVisible(prompt, cw, "…"))
		row.Reset()
		row.WriteString(strings.Repeat(" ", indent))
		col = indent
	}
	flush := func() {
		rows = append(rows, row.String()+strings.Repeat(" ", max0(cw-col)))
		row.Reset()
		row.WriteString(strings.Repeat(" ", indent))
		col = indent
	}
	for i := 0; i <= len(buf); i++ {
		if i == len(buf) {
			if i == cursor {
				if col >= cw {
					flush()
				}
				curRow, curCol = len(rows), col
			}
			break
		}
		r, w := buf[i], runeWidth(buf[i])
		if r == '\t' {
			r, w = ' ', 1
		}
		if col+w > cw {
			flush()
		}
		if i == cursor {
			curRow, curCol = len(rows), col
		}
		row.WriteRune(r)
		col += w
	}
	flush()
	return rows, curRow, curCol
}

// frameView renders the frame into terminal byte sequences and remembers
// how far the cursor sits below the top border, so the next render or the
// final echo can start from there.
type frameView struct {
	f         *Frame
	cursorRow int // rows between the top border and the cursor
	// drawn describes the rows above the cursor, so home finds the top
	// border again after the terminal was resized.
	drawn drawing
	// width, when set, returns the terminal width now (it may differ from
	// the width of the last render after a resize).
	width func() int
}

// drawing remembers the visible widths of the lines drawn above the cursor
// and the cursor's column, so the cursor can go back to the first line even
// after the terminal changed width: a terminal that reflows turns a line of
// w columns into ceil(w/cols) rows when it gets narrower. Every line is
// drawn narrower than the terminal, so at the drawing width each takes one
// row.
type drawing struct {
	above  []int
	curCol int
}

// rowsUp returns how many rows the cursor is below the first line of the
// drawing on a terminal cols wide.
func (d drawing) rowsUp(cols int) int {
	if cols <= 0 {
		return len(d.above)
	}
	n := 0
	for _, w := range d.above {
		if w <= cols {
			n++
		} else {
			n += (w + cols - 1) / cols
		}
	}
	return n + d.curCol/cols
}

func max0(n int) int {
	if n < 0 {
		return 0
	}
	return n
}

// home moves from the cursor back to the start of the top border.
func (v *frameView) home() string {
	up := v.cursorRow
	if v.width != nil && up > 0 {
		up = v.drawn.rowsUp(v.width())
	}
	s := "\r"
	if up > 0 {
		s = fmt.Sprintf("\x1b[%dA\r", up)
	}
	v.cursorRow, v.drawn = 0, drawing{}
	return s
}

// render redraws the box for the given input. below holds the lines shown
// under the box (notes, then the slash menu or the footer).
func (v *frameView) render(prompt string, buf []rune, cursor, width int, notes, menu []string) string {
	if width < 10 {
		width = 80
	}
	g := v.f.G
	cw := frameContentWidth(width)
	content, curRow, curCol := frameContent(prompt, buf, cursor, cw)
	horiz := strings.Repeat(g.H, cw+2)

	var sb strings.Builder
	sb.WriteString(v.home())
	sb.WriteString("\x1b[J")
	sb.WriteString(v.f.dim(g.TL + horiz + g.TR))
	for _, l := range content {
		sb.WriteString("\r\n" + v.f.dim(g.V) + " " + l + " " + v.f.dim(g.V))
	}
	sb.WriteString("\r\n" + v.f.dim(g.BL+horiz+g.BR))
	lines := 2 + len(content)

	below := append([]string{}, notes...)
	if len(menu) > 0 {
		for _, l := range menu {
			below = append(below, "  "+l)
		}
	} else if v.f.Footer != nil {
		below = append(below, v.f.Footer()...)
	}
	for _, l := range below {
		sb.WriteString("\r\n" + v.f.dim(truncateText(l, width-1)))
		lines++
	}

	target := 1 + curRow
	if up := lines - 1 - target; up > 0 {
		fmt.Fprintf(&sb, "\x1b[%dA", up)
	}
	sb.WriteByte('\r')
	if col := 2 + curCol; col > 0 {
		fmt.Fprintf(&sb, "\x1b[%dC", col)
	}
	v.cursorRow = target
	above := make([]int, target)
	for i := range above {
		above[i] = cw + 4
	}
	v.drawn = drawing{above: above, curCol: 2 + curCol}
	return sb.String()
}

// clear erases the box and everything below it, leaving the cursor where
// the top border was.
func (v *frameView) clear() string {
	return v.home() + "\x1b[J"
}

// echo replaces the box with the submitted text.
func (v *frameView) echo(prompt, text string, first bool, width int) string {
	var shown string
	if v.f.Echo != nil {
		shown = v.f.Echo(text, first)
	} else {
		shown = prompt + text
	}
	if width < 10 {
		width = 80
	}
	var rows []string
	for _, l := range strings.Split(strings.ReplaceAll(shown, "\r\n", "\n"), "\n") {
		rows = append(rows, wrapLine(l, width-1)...)
	}
	return v.clear() + strings.Join(rows, "\r\n") + "\r\n"
}
