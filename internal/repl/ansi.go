package repl

import "github.com/RidTheWann/ROrchestrator/internal/ui"

// The column-width and escape-sequence helpers live in internal/ui; these
// are the package-local names the REPL uses for them.

// visibleLen returns the printable column width of s (escape sequences are
// zero-width, wide runes take two columns).
func visibleLen(s string) int { return ui.VisibleLen(s) }

// runeWidth returns the terminal column width of r.
func runeWidth(r rune) int { return ui.RuneWidth(r) }

// stripANSI removes escape sequences from s.
func stripANSI(s string) string { return ui.StripANSI(s) }

// truncateText shortens s to at most maxCols visible columns, ending it with
// "…" when cut. Escape sequences are kept whole and a reset is added after a
// cut colored text; wide runes count as two columns. maxCols <= 0 means the
// width is unknown and s is returned unchanged.
func truncateText(s string, maxCols int) string {
	if maxCols <= 0 {
		return s
	}
	return ui.TruncateVisible(s, maxCols, "…")
}
