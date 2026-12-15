package repl

import (
	"io"
	"strings"
	"sync"
	"unicode/utf8"
)

// screen is the writer behind the interactive printer. In a terminal it
// word-wraps every complete line to the terminal width, continuing wrapped
// lines under their text (never at column 0), and it keeps the dock (the
// activity line and the input box shown while a task runs) below the
// output: before output it erases the dock and afterwards it draws it again.
// Piped output passes through unchanged.
type screen struct {
	mu      sync.Mutex
	w       io.Writer
	width   func() int
	enabled bool
	// midLine is set while the last write did not end a line: wrapping and
	// the dock wait for the line to end.
	midLine bool
	// blank is set while the last complete line was empty, so the dock needs
	// no blank line of its own above it.
	blank bool
	dock  *dock
}

func newScreen(w io.Writer) *screen { return &screen{w: w} }

// enable turns on wrapping with the given terminal width source.
func (s *screen) enable(width func() int) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.enabled, s.width = true, width
}

func (s *screen) cols() int {
	w := 80
	if s.width != nil {
		w = s.width()
	}
	if w < 20 {
		w = 80
	}
	return w
}

// Write implements io.Writer.
func (s *screen) Write(p []byte) (int, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if !s.enabled {
		return s.w.Write(p)
	}
	var b strings.Builder
	if s.dock != nil {
		b.WriteString(s.dock.erase())
	}
	s.format(&b, string(p))
	if s.dock != nil && !s.midLine {
		b.WriteString(s.dock.draw(s.cols(), !s.blank))
	}
	if _, err := io.WriteString(s.w, b.String()); err != nil {
		return 0, err
	}
	return len(p), nil
}

// format appends text to b, wrapping each complete line.
func (s *screen) format(b *strings.Builder, text string) {
	limit := s.cols() - 1
	for text != "" {
		i := strings.IndexByte(text, '\n')
		if i < 0 {
			// A partial line goes out as it is.
			b.WriteString(text)
			s.midLine = true
			return
		}
		line := text[:i]
		text = text[i+1:]
		if s.midLine || !plainLine(line) {
			b.WriteString(line)
		} else {
			b.WriteString(strings.Join(wrapLine(line, limit), "\n"))
		}
		b.WriteByte('\n')
		s.blank = !s.midLine && strings.TrimSpace(stripANSI(line)) == ""
		s.midLine = false
	}
}

// markBlank records that a blank line was written around the screen (the
// editor echoes a sent prompt followed by one).
func (s *screen) markBlank() {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.blank, s.midLine = true, false
}

// redraw draws the dock again (the activity line changed).
func (s *screen) redraw() {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.dock == nil || s.midLine {
		return
	}
	_, _ = io.WriteString(s.w, s.dock.erase()+s.dock.draw(s.cols(), !s.blank))
}

// attach shows d below the output until detach.
func (s *screen) attach(d *dock) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.dock = d
	prefix := ""
	if s.midLine {
		prefix, s.midLine = "\n", false
	}
	_, _ = io.WriteString(s.w, prefix+d.draw(s.cols(), !s.blank))
}

// detach erases the dock and stops drawing it.
func (s *screen) detach() {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.dock == nil {
		return
	}
	_, _ = io.WriteString(s.w, s.dock.erase())
	s.dock = nil
}

// plainLine reports whether line holds only text and color (SGR) codes:
// lines that move the cursor or erase are left alone.
func plainLine(line string) bool {
	if strings.ContainsRune(line, '\r') {
		return false
	}
	for i := 0; i < len(line); i++ {
		if line[i] != 0x1b {
			continue
		}
		if i+1 >= len(line) || line[i+1] != '[' {
			return false
		}
		j := i + 2
		for j < len(line) && (line[j] >= '0' && line[j] <= '9' || line[j] == ';') {
			j++
		}
		if j >= len(line) || line[j] != 'm' {
			return false
		}
		i = j
	}
	return true
}

// hangingIndent is the column where wrapped rows of line continue: under
// the text after the leading spaces and a list, quote, status or tool mark.
func hangingIndent(line string) int {
	vis := stripANSI(line)
	n := 0
	for n < len(vis) && vis[n] == ' ' {
		n++
	}
	rest := vis[n:]
	for _, m := range []string{"• ", "- ", "* ", "+ ", "> ", "! ", "│ ", "| ", "⎿ ", "↳ ", "◦ ", "✓ ", "✗ ", "⏺ ", "● ", "◆ ", "✻ "} {
		if strings.HasPrefix(rest, m) {
			return n + visibleLen(m)
		}
	}
	// "1. " and "12) " numbered items.
	d := 0
	for d < len(rest) && rest[d] >= '0' && rest[d] <= '9' {
		d++
	}
	if d > 0 && d < 4 && d+1 < len(rest) && (rest[d] == '.' || rest[d] == ')') && rest[d+1] == ' ' {
		return n + d + 2
	}
	return n
}

func stripANSI(s string) string {
	if !strings.Contains(s, "\x1b") {
		return s
	}
	var b strings.Builder
	inEsc := false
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
		b.WriteRune(r)
	}
	return b.String()
}

// wrapLine word-wraps line (which may hold color codes) to rows of at most
// limit columns. Rows after the first start at the line's hanging indent;
// a word longer than a row is split.
func wrapLine(line string, limit int) []string {
	line = strings.ReplaceAll(line, "\t", "    ")
	if limit < 8 || visibleLen(line) <= limit {
		return []string{line}
	}
	indent := hangingIndent(line)
	if indent > limit/2 {
		indent = 0
	}
	pad := strings.Repeat(" ", indent)

	type token struct {
		text  string
		width int
		space bool
	}
	var toks []token
	var cur strings.Builder
	curW, curSpace := 0, false
	flush := func() {
		if cur.Len() > 0 {
			toks = append(toks, token{cur.String(), curW, curSpace})
			cur.Reset()
			curW = 0
		}
	}
	for i := 0; i < len(line); {
		if line[i] == 0x1b { // a color code sticks to the token it is in
			j := i + 1
			for j < len(line) && !((line[j] >= 'A' && line[j] <= 'Z') || (line[j] >= 'a' && line[j] <= 'z')) {
				j++
			}
			if j < len(line) {
				j++
			}
			cur.WriteString(line[i:j])
			i = j
			continue
		}
		r, size := utf8.DecodeRuneInString(line[i:])
		sp := r == ' '
		if curW > 0 && sp != curSpace {
			flush()
		}
		if curW == 0 {
			curSpace = sp
		}
		cur.WriteString(line[i : i+size])
		curW += runeWidth(r)
		i += size
	}
	flush()

	var rows []string
	var row strings.Builder
	col := 0
	startCol := 0
	newRow := func() {
		rows = append(rows, strings.TrimRight(row.String(), " "))
		row.Reset()
		row.WriteString(pad)
		col, startCol = indent, indent
	}
	for _, t := range toks {
		if t.space {
			if col == startCol && len(rows) > 0 {
				// Spaces at a wrap point are dropped (keep their color codes).
				row.WriteString(strings.TrimLeft(stripVisible(t.text), " "))
				continue
			}
			if col+t.width > limit {
				row.WriteString(stripVisible(t.text))
				newRow()
				continue
			}
			row.WriteString(t.text)
			col += t.width
			continue
		}
		if col+t.width > limit && col > startCol {
			newRow()
		}
		if col+t.width <= limit {
			row.WriteString(t.text)
			col += t.width
			continue
		}
		// A word longer than a row: split it.
		for _, piece := range splitWidth(t.text, limit-col, limit-indent) {
			if col > startCol && col+visibleLen(piece) > limit {
				newRow()
			}
			row.WriteString(piece)
			col += visibleLen(piece)
		}
	}
	rows = append(rows, strings.TrimRight(row.String(), " "))
	return rows
}

// stripVisible keeps only the color codes of s.
func stripVisible(s string) string {
	var b strings.Builder
	for i := 0; i < len(s); {
		if s[i] == 0x1b {
			j := i + 1
			for j < len(s) && !((s[j] >= 'A' && s[j] <= 'Z') || (s[j] >= 'a' && s[j] <= 'z')) {
				j++
			}
			if j < len(s) {
				j++
			}
			b.WriteString(s[i:j])
			i = j
			continue
		}
		i++
	}
	return b.String()
}

// splitWidth cuts s into pieces: the first at most first columns wide, the
// rest at most rest columns. Color codes stay with the text they precede.
func splitWidth(s string, first, rest int) []string {
	if first < 1 {
		first = rest
	}
	var out []string
	var b strings.Builder
	w, max := 0, first
	for i := 0; i < len(s); {
		if s[i] == 0x1b {
			j := i + 1
			for j < len(s) && !((s[j] >= 'A' && s[j] <= 'Z') || (s[j] >= 'a' && s[j] <= 'z')) {
				j++
			}
			if j < len(s) {
				j++
			}
			b.WriteString(s[i:j])
			i = j
			continue
		}
		r, size := utf8.DecodeRuneInString(s[i:])
		rw := runeWidth(r)
		if w+rw > max && w > 0 {
			out = append(out, b.String())
			b.Reset()
			w, max = 0, rest
		}
		b.WriteString(s[i : i+size])
		w += rw
		i += size
	}
	if b.Len() > 0 {
		out = append(out, b.String())
	}
	return out
}
