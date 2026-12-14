// Package memory stores durable project knowledge: architecture decisions,
// notes and summaries of completed tasks. Items are retrieved by term overlap
// with the current task, so only relevant memory is added to prompts.
// Machine-generated summaries are always flagged and keep a source reference.
package memory

import (
	"errors"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/fsutil"
	"github.com/RidTheWann/ROrchestrator/internal/index"
	"github.com/RidTheWann/ROrchestrator/internal/security"
	"github.com/RidTheWann/ROrchestrator/internal/store"
)

const (
	schemaName    = "rorch.memory"
	schemaVersion = 1
	maxItems      = 500
)

// Kinds of memory items.
const (
	KindDecision = "decision"
	KindNote     = "note"
	KindSummary  = "task-summary"
)

// Item is one memory entry.
type Item struct {
	ID        string    `json:"id"`
	Kind      string    `json:"kind"`
	Text      string    `json:"text"`
	Source    string    `json:"source,omitempty"`
	Summary   bool      `json:"summary,omitempty"`
	CreatedAt time.Time `json:"created_at"`
}

// Memory is the project memory file.
type Memory struct {
	root  string
	Items []Item `json:"items"`
}

func path(root string) string { return filepath.Join(store.Dir(root), "memory.json") }

// Load reads project memory (empty when absent).
func Load(root string) (*Memory, error) {
	m := &Memory{root: root}
	if _, err := fsutil.ReadVersionedJSON(path(root), schemaName, schemaVersion, m); err != nil && !errors.Is(err, os.ErrNotExist) {
		return nil, err
	}
	m.root = root
	return m, nil
}

// Save writes memory atomically.
func (m *Memory) Save() error {
	return fsutil.WriteVersionedJSON(path(m.root), schemaName, schemaVersion, m)
}

// Add appends an item (secrets are redacted) and returns it.
func (m *Memory) Add(kind, text, source string, summary bool) Item {
	it := Item{ID: store.NewID("m"), Kind: kind, Text: security.Redact(strings.TrimSpace(text)), Source: source, Summary: summary, CreatedAt: time.Now().UTC()}
	m.Items = append(m.Items, it)
	if len(m.Items) > maxItems {
		// Drop oldest task summaries first; decisions and notes are kept.
		var kept []Item
		drop := len(m.Items) - maxItems
		for _, x := range m.Items {
			if drop > 0 && x.Kind == KindSummary {
				drop--
				continue
			}
			kept = append(kept, x)
		}
		m.Items = kept
	}
	return it
}

// Remove deletes an item by ID.
func (m *Memory) Remove(id string) bool {
	for i, x := range m.Items {
		if x.ID == id {
			m.Items = append(m.Items[:i], m.Items[i+1:]...)
			return true
		}
	}
	return false
}

// Relevant returns up to max items related to task. Decisions always score a
// bonus because they constrain implementation choices.
func (m *Memory) Relevant(task string, max int) []Item {
	q := index.Terms(task)
	type scored struct {
		it    Item
		score float64
	}
	var all []scored
	for _, it := range m.Items {
		terms := index.Terms(it.Text)
		overlap := 0
		for t := range terms {
			if q[t] > 0 {
				overlap++
			}
		}
		if overlap == 0 {
			continue
		}
		s := float64(overlap) / float64(len(terms)+1)
		if it.Kind == KindDecision {
			s += 0.5
		}
		all = append(all, scored{it, s})
	}
	sort.SliceStable(all, func(i, j int) bool {
		if all[i].score != all[j].score {
			return all[i].score > all[j].score
		}
		return all[i].it.CreatedAt.After(all[j].it.CreatedAt)
	})
	var out []Item
	for i := 0; i < len(all) && i < max; i++ {
		out = append(out, all[i].it)
	}
	return out
}
