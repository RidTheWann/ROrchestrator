// Package repl implements ROrchestrator's interactive terminal interface (`RO`).
//
// It wraps the existing orchestrator, session store, cache engine, metrics, and
// provider adapters without duplicating business logic.
package repl

import (
	"bufio"
	"errors"
	"os"
	"strings"

	"github.com/RidTheWann/ROrchestrator/internal/fsutil"
	"github.com/RidTheWann/ROrchestrator/internal/security"
)

// History stores prompt history in memory and, when explicitly configured,
// optionally persists non-sensitive entries to a user-level file outside the
// project directory with 0600 permissions.
type History struct {
	entries []string
	max     int
	path    string // empty when persistence is disabled (default)
	cursor  int    // len(entries) when at fresh input line
	draft   string // preserves in-progress input while navigating up/down
}

// NewHistory initializes prompt history. When persistPath is empty, history
// stays strictly in memory.
func NewHistory(max int, persistPath string) *History {
	if max <= 0 {
		max = 500
	}
	h := &History{max: max, path: persistPath}
	if persistPath != "" {
		_ = h.load()
	}
	h.cursor = len(h.entries)
	return h
}

// Add appends a prompt entry (skipping blanks and consecutive duplicates).
// Entries containing secret material are kept out of persistent history.
func (h *History) Add(entry string) {
	entry = strings.TrimSpace(entry)
	if entry == "" {
		return
	}
	if len(h.entries) > 0 && h.entries[len(h.entries)-1] == entry {
		h.ResetNav()
		return
	}
	h.entries = append(h.entries, entry)
	if len(h.entries) > h.max {
		h.entries = h.entries[len(h.entries)-h.max:]
	}
	h.ResetNav()
	if h.path != "" && !security.ContainsSecret(entry) {
		_ = h.save()
	}
}

// ResetNav resets history navigation back to the newest (empty) slot.
func (h *History) ResetNav() {
	h.cursor = len(h.entries)
	h.draft = ""
}

// Prev moves one step older in history, saving current as the draft on first
// upward navigation. Returns (entry, changed).
func (h *History) Prev(current string) (string, bool) {
	if len(h.entries) == 0 || h.cursor <= 0 {
		return current, false
	}
	if h.cursor == len(h.entries) {
		h.draft = current
	}
	h.cursor--
	return h.entries[h.cursor], true
}

// Next moves one step newer in history, restoring the saved draft at the bottom.
func (h *History) Next() (string, bool) {
	if h.cursor >= len(h.entries) {
		return "", false
	}
	h.cursor++
	if h.cursor == len(h.entries) {
		return h.draft, true
	}
	return h.entries[h.cursor], true
}

// Search returns the newest entry older than index before that contains
// query (case-insensitive), with its index. before <= 0 or > Len() searches
// from the newest entry.
func (h *History) Search(query string, before int) (string, int, bool) {
	if before <= 0 || before > len(h.entries) {
		before = len(h.entries)
	}
	q := strings.ToLower(query)
	for i := before - 1; i >= 0; i-- {
		if strings.Contains(strings.ToLower(h.entries[i]), q) {
			return h.entries[i], i, true
		}
	}
	return "", -1, false
}

// Len returns the number of entries currently in history.
func (h *History) Len() int { return len(h.entries) }

// Persistent reports whether history persistence is enabled.
func (h *History) Persistent() bool { return h.path != "" }

// Path returns the configured history file path, or "" if in-memory only.
func (h *History) Path() string { return h.path }

// Clear removes all in-memory history entries and deletes the optional
// persisted history file if present.
func (h *History) Clear() error {
	h.entries = nil
	h.ResetNav()
	if h.path == "" {
		return nil
	}
	err := os.Remove(h.path)
	if errors.Is(err, os.ErrNotExist) {
		return nil
	}
	return err
}

func (h *History) load() error {
	f, err := os.Open(h.path)
	if err != nil {
		return err
	}
	defer f.Close()
	sc := bufio.NewScanner(f)
	sc.Buffer(make([]byte, 8<<10), 256<<10)
	for sc.Scan() {
		line := strings.TrimSpace(unescapeHistoryLine(sc.Text()))
		if line == "" || security.ContainsSecret(line) {
			continue
		}
		h.entries = append(h.entries, line)
	}
	if len(h.entries) > h.max {
		h.entries = h.entries[len(h.entries)-h.max:]
	}
	return sc.Err()
}

func (h *History) save() error {
	if h.path == "" {
		return nil
	}
	var b strings.Builder
	for _, e := range h.entries {
		if security.ContainsSecret(e) {
			continue
		}
		b.WriteString(escapeHistoryLine(e))
		b.WriteByte('\n')
	}
	return fsutil.AtomicWrite(h.path, []byte(b.String()), 0o600)
}

func escapeHistoryLine(s string) string {
	s = strings.ReplaceAll(s, `\`, `\\`)
	s = strings.ReplaceAll(s, "\n", `\n`)
	return s
}

func unescapeHistoryLine(s string) string {
	var b strings.Builder
	b.Grow(len(s))
	esc := false
	for _, r := range s {
		if esc {
			if r == 'n' {
				b.WriteByte('\n')
			} else {
				b.WriteRune(r)
			}
			esc = false
			continue
		}
		if r == '\\' {
			esc = true
			continue
		}
		b.WriteRune(r)
	}
	if esc {
		b.WriteByte('\\')
	}
	return b.String()
}
