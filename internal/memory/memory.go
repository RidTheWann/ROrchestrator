// Package memory stores durable project knowledge: architecture decisions,
// notes and summaries of completed tasks. Items are retrieved by term overlap
// with the current task, so only relevant memory is added to prompts.
// Machine-generated summaries are always flagged and keep a source reference.
package memory

import (
	"context"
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
//
// A Memory records the changes made through Add and Remove since it was
// loaded; Save applies them to the latest copy on disk under a cross-process
// lock, so concurrent ROrchestrator processes never drop each other's items.
type Memory struct {
	root  string
	Items []Item `json:"items"`

	added   []Item          // items added since the last Load or Save
	removed map[string]bool // IDs removed since the last Load or Save
}

const (
	lockWait  = 5 * time.Second
	lockStale = 30 * time.Second
)

func path(root string) string { return filepath.Join(store.Dir(root), "memory.json") }

// Load reads project memory (empty when absent).
func Load(root string) (*Memory, error) {
	items, err := read(root)
	if err != nil {
		return nil, err
	}
	return &Memory{root: root, Items: items}, nil
}

// read returns the stored items (none when the file is absent).
func read(root string) ([]Item, error) {
	var disk struct {
		Items []Item `json:"items"`
	}
	if _, err := fsutil.ReadVersionedJSON(path(root), schemaName, schemaVersion, &disk); err != nil && !errors.Is(err, os.ErrNotExist) {
		return nil, err
	}
	return disk.Items, nil
}

// Save applies the items added and removed since Load (or the previous
// Save) to the stored memory and writes it atomically. The read-modify-write
// runs under a lock shared by all processes, and Items is refreshed with the
// merged result.
func (m *Memory) Save() error {
	if _, err := store.Ensure(m.root); err != nil {
		return err
	}
	unlock, err := fsutil.Lock(context.Background(), path(m.root)+".lock", lockWait, lockStale)
	if err != nil {
		return err
	}
	defer unlock()
	cur, err := read(m.root)
	if err != nil {
		return err
	}
	merged := make([]Item, 0, len(cur)+len(m.added))
	have := map[string]bool{}
	for _, x := range cur {
		if !m.removed[x.ID] {
			merged = append(merged, x)
			have[x.ID] = true
		}
	}
	for _, x := range m.added {
		if !have[x.ID] && !m.removed[x.ID] {
			merged = append(merged, x)
		}
	}
	merged = trim(merged)
	out := struct {
		Items []Item `json:"items"`
	}{merged}
	if err := fsutil.WriteVersionedJSON(path(m.root), schemaName, schemaVersion, out); err != nil {
		return err
	}
	m.Items, m.added, m.removed = merged, nil, nil
	return nil
}

// Add appends an item (secrets are redacted) and returns it.
func (m *Memory) Add(kind, text, source string, summary bool) Item {
	it := Item{ID: store.NewID("m"), Kind: kind, Text: security.Redact(strings.TrimSpace(text)), Source: source, Summary: summary, CreatedAt: time.Now().UTC()}
	m.Items = trim(append(m.Items, it))
	m.added = append(m.added, it)
	return it
}

// trim keeps at most maxItems, dropping the oldest task summaries first;
// decisions and notes are kept.
func trim(items []Item) []Item {
	if len(items) <= maxItems {
		return items
	}
	var kept []Item
	drop := len(items) - maxItems
	for _, x := range items {
		if drop > 0 && x.Kind == KindSummary {
			drop--
			continue
		}
		kept = append(kept, x)
	}
	return kept
}

// Remove deletes an item by ID.
func (m *Memory) Remove(id string) bool {
	for i, x := range m.Items {
		if x.ID == id {
			m.Items = append(m.Items[:i], m.Items[i+1:]...)
			if m.removed == nil {
				m.removed = map[string]bool{}
			}
			m.removed[id] = true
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
