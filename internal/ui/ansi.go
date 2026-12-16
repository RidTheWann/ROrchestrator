package ui

import (
	"strings"
	"unicode"
	"unicode/utf8"
)

// SkipANSI returns the index just past the escape sequence that starts at
// s[i] (s[i] must be ESC). It understands CSI ("ESC [ ... final"), OSC and
// the other string sequences (ended by BEL or "ESC \"), and two-byte
// escapes. An unterminated sequence runs to the end of s.
func SkipANSI(s string, i int) int {
	j := i + 1
	if j >= len(s) {
		return len(s)
	}
	switch s[j] {
	case '[': // CSI: parameter and intermediate bytes, then a final byte
		j++
		for j < len(s) && !(s[j] >= 0x40 && s[j] <= 0x7e) {
			j++
		}
		if j < len(s) {
			j++
		}
		return j
	case ']', 'P', '_', '^', 'X': // OSC, DCS, APC, PM, SOS
		j++
		for j < len(s) {
			if s[j] == 0x07 {
				return j + 1
			}
			if s[j] == 0x1b && j+1 < len(s) && s[j+1] == '\\' {
				return j + 2
			}
			j++
		}
		return j
	}
	// ESC, intermediate bytes (0x20-0x2f), then one final byte.
	for j < len(s) && s[j] >= 0x20 && s[j] <= 0x2f {
		j++
	}
	if j < len(s) {
		j++
	}
	return j
}

// StripANSI removes escape sequences from s.
func StripANSI(s string) string {
	if !strings.Contains(s, "\x1b") {
		return s
	}
	var b strings.Builder
	for i := 0; i < len(s); {
		if s[i] == 0x1b {
			i = SkipANSI(s, i)
			continue
		}
		j := i + 1
		for j < len(s) && s[j] != 0x1b {
			j++
		}
		b.WriteString(s[i:j])
		i = j
	}
	return b.String()
}

// VisibleLen returns the printable column width of s, ignoring ANSI escape
// sequences and counting wide runes as two columns.
func VisibleLen(s string) int {
	n := 0
	for i := 0; i < len(s); {
		if s[i] == 0x1b {
			i = SkipANSI(s, i)
			continue
		}
		r, size := utf8.DecodeRuneInString(s[i:])
		n += RuneWidth(r)
		i += size
	}
	return n
}

// RuneWidth returns the terminal column width of r.
func RuneWidth(r rune) int {
	if r < 0x20 || (r >= 0x7f && r < 0xa0) || unicode.Is(unicode.Mn, r) || unicode.Is(unicode.Me, r) ||
		r == 0x200b || r == 0x200c || r == 0x200d || r == 0xfeff {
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
		(r >= 0x1f300 && r <= 0x1f64f) ||
		(r >= 0x1f900 && r <= 0x1f9ff) ||
		(r >= 0x1f680 && r <= 0x1f6ff) ||
		(r >= 0x1fa70 && r <= 0x1faff) ||
		(r >= 0x20000 && r <= 0x3fffd)) {
		return 2
	}
	return 1
}

// TruncateVisible shortens s to at most cols visible columns and appends
// ellipsis ("…", or "~" in ASCII mode) when it cuts. Escape sequences are
// zero-width and kept whole (never cut in the middle), wide runes count as
// two columns, and a reset is appended when any escape sequence was kept,
// so a cut color never leaks into what follows.
func TruncateVisible(s string, cols int, ellipsis string) string {
	if cols <= 0 {
		return ""
	}
	if VisibleLen(s) <= cols {
		return s
	}
	ew := VisibleLen(ellipsis)
	if ew > cols {
		ellipsis, ew = "", 0
	}
	var b strings.Builder
	n := 0
	styled := false
	for i := 0; i < len(s); {
		if s[i] == 0x1b {
			j := SkipANSI(s, i)
			b.WriteString(s[i:j])
			styled = true
			i = j
			continue
		}
		r, size := utf8.DecodeRuneInString(s[i:])
		w := RuneWidth(r)
		if n+w > cols-ew {
			break
		}
		b.WriteString(s[i : i+size])
		n += w
		i += size
	}
	b.WriteString(ellipsis)
	if styled {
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

// AlignRows lays rows out in columns padded by visible width (escape
// sequences count as zero columns, wide runes as two), the way
// text/tabwriter would with plain text. Each line starts with indent;
// columns are separated by at least gap spaces and the last cell of a row
// is never padded.
func AlignRows(rows [][]string, indent string, gap int) []string {
	var widths []int
	for _, r := range rows {
		for c := 0; c < len(r)-1; c++ {
			if c >= len(widths) {
				widths = append(widths, 0)
			}
			if w := VisibleLen(r[c]); w > widths[c] {
				widths[c] = w
			}
		}
	}
	out := make([]string, 0, len(rows))
	for _, r := range rows {
		var b strings.Builder
		b.WriteString(indent)
		for c, cell := range r {
			b.WriteString(cell)
			if c < len(r)-1 {
				b.WriteString(strings.Repeat(" ", widths[c]-VisibleLen(cell)+gap))
			}
		}
		out = append(out, strings.TrimRight(b.String(), " "))
	}
	return out
}
