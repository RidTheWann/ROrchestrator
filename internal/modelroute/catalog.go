package modelroute

import (
	"context"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"sync"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/config"
	"github.com/RidTheWann/ROrchestrator/internal/fsutil"
	"github.com/RidTheWann/ROrchestrator/internal/provider/antigravity"
)

// Model is a model available to an execution identity.
type Model struct {
	ID   string `json:"id"`
	Name string `json:"name,omitempty"`
	// Tier is fast, balanced or reasoning (configured, or inferred from the
	// official identifier and display name).
	Tier string `json:"tier"`
	// Efforts reported by the CLI for this model; nil = not reported.
	Efforts []string `json:"efforts,omitempty"`
	Default bool     `json:"default,omitempty"`
}

// Catalog is the model list of one identity (provider/account).
type Catalog struct {
	Key       string    `json:"key"`
	Models    []Model   `json:"models"`
	CheckedAt time.Time `json:"checked_at"`
	Source    string    `json:"source"`
	// Error explains why the last discovery failed (the previous list, if
	// any, is kept and marked stale).
	Error string `json:"error,omitempty"`
	// Added / Removed are the changes found by the last discovery.
	Added   []string `json:"added,omitempty"`
	Removed []string `json:"removed,omitempty"`
	Stale   bool     `json:"stale,omitempty"`
}

// Has reports whether the catalog lists id (case-insensitive).
func (c *Catalog) Has(id string) bool { return c.Find(id) != nil }

// Find returns the catalog entry of id.
func (c *Catalog) Find(id string) *Model {
	if c == nil {
		return nil
	}
	for i := range c.Models {
		if strings.EqualFold(c.Models[i].ID, id) {
			return &c.Models[i]
		}
	}
	return nil
}

const (
	catalogSchema  = "rorch.models"
	catalogVersion = 1
)

type catalogDoc struct {
	Entries map[string]*Catalog `json:"entries"`
}

// Store caches discovered model lists under the user state directory.
type Store struct {
	mu   sync.Mutex
	path string
	doc  catalogDoc
	// Lister runs the discovery command (antigravity.Adapter.Models by
	// default); tests inject fakes.
	Lister func(ctx context.Context, agyPath string, env []string) ([]antigravity.Model, error)
	Now    func() time.Time
}

// OpenStore loads the cache at path ("" = memory only).
func OpenStore(path string) *Store {
	s := &Store{path: path, doc: catalogDoc{Entries: map[string]*Catalog{}}}
	if path != "" {
		var d catalogDoc
		if _, err := fsutil.ReadVersionedJSON(path, catalogSchema, catalogVersion, &d); err == nil && d.Entries != nil {
			s.doc = d
		}
	}
	return s
}

// DefaultStorePath returns <state dir>/models.json.
func DefaultStorePath() string {
	d, err := config.UserStateDir()
	if err != nil {
		return ""
	}
	if err := os.MkdirAll(d, 0o700); err != nil {
		return ""
	}
	return filepath.Join(d, "models.json")
}

func (s *Store) now() time.Time {
	if s.Now != nil {
		return s.Now()
	}
	return time.Now()
}

func (s *Store) save() {
	if s.path == "" {
		return
	}
	if fi, err := os.Lstat(s.path); err == nil && fi.Mode()&os.ModeSymlink != 0 {
		return
	}
	_ = fsutil.WriteVersionedJSON(s.path, catalogSchema, catalogVersion, s.doc)
}

// Cached returns the cached catalog of key (nil when never discovered),
// marking it stale when older than ttl.
func (s *Store) Cached(key string, ttl time.Duration) *Catalog {
	s.mu.Lock()
	defer s.mu.Unlock()
	c := s.doc.Entries[key]
	if c == nil {
		return nil
	}
	cp := *c
	cp.Models = append([]Model(nil), c.Models...)
	cp.Stale = cp.Stale || (ttl > 0 && s.now().Sub(cp.CheckedAt) > ttl)
	return &cp
}

// DiscoverAntigravity returns the Antigravity model list of key, running
// `agy models` when the cache is missing, stale or force is set. tiers are
// the user's configured tier pins. On failure the previous list is kept and
// returned with Error set; no model is invented.
func (s *Store) DiscoverAntigravity(ctx context.Context, key, agyPath string, env []string, ttl time.Duration, force bool, tiers map[string]string) (*Catalog, error) {
	if c := s.Cached(key, ttl); c != nil && !c.Stale && !force && c.Error == "" {
		return c, nil
	}
	lister := s.Lister
	if lister == nil {
		lister = func(ctx context.Context, path string, env []string) ([]antigravity.Model, error) {
			ad := antigravity.New(path)
			if env != nil {
				ad.Env = env
			}
			return ad.Models(ctx)
		}
	}
	ms, err := lister(ctx, agyPath, env)
	s.mu.Lock()
	defer s.mu.Unlock()
	prev := s.doc.Entries[key]
	if err != nil {
		if prev == nil {
			c := &Catalog{Key: key, CheckedAt: s.now().UTC(), Source: "agy models", Error: err.Error()}
			return c, err
		}
		cp := *prev
		cp.Error, cp.Stale = err.Error(), true
		return &cp, err
	}
	c := &Catalog{Key: key, CheckedAt: s.now().UTC(), Source: "agy models"}
	for _, m := range ms {
		c.Models = append(c.Models, Model{ID: m.ID, Name: m.Name, Efforts: m.Efforts, Default: m.Default, Tier: TierOf(m.ID, m.Name, tiers)})
	}
	if prev != nil {
		old, cur := map[string]bool{}, map[string]bool{}
		for _, m := range prev.Models {
			old[m.ID] = true
		}
		for _, m := range c.Models {
			cur[m.ID] = true
			if !old[m.ID] {
				c.Added = append(c.Added, m.ID)
			}
		}
		for id := range old {
			if !cur[id] {
				c.Removed = append(c.Removed, id)
			}
		}
		sort.Strings(c.Removed)
	}
	s.doc.Entries[key] = c
	s.save()
	cp := *c
	return &cp, nil
}

// TierOf returns the tier of a model: the user's pin when the model is
// pinned to a tier, otherwise a heuristic on the official identifier and
// display name. The heuristic only classifies listed models; it never adds
// one.
func TierOf(id, name string, pins map[string]string) string {
	for tier, pinned := range pins {
		if strings.EqualFold(pinned, id) {
			return tier
		}
	}
	// Match whole tokens: "gemini" must not match "mini".
	tokens := strings.FieldsFunc(strings.ToLower(id+" "+name), func(r rune) bool {
		return !(r >= 'a' && r <= 'z' || r >= '0' && r <= '9')
	})
	has := func(words ...string) bool {
		for _, t := range tokens {
			for _, w := range words {
				if t == w {
					return true
				}
			}
		}
		return false
	}
	if has("flash", "lite", "mini", "nano", "haiku", "fast", "small", "instant") {
		return config.TierFast
	}
	if has("opus", "ultra", "thinking", "reasoning", "reason", "deep", "pro", "high", "max") {
		return config.TierReasoning
	}
	return config.TierBalanced
}

// ErrNoModels is returned when discovery found no usable model list.
var ErrNoModels = errors.New("no model list available")

// Describe summarizes a catalog for display.
func (c *Catalog) Describe() string {
	if c == nil {
		return "not discovered"
	}
	when := c.CheckedAt.Local().Format("Jan 02 15:04")
	if c.Error != "" && len(c.Models) == 0 {
		return fmt.Sprintf("discovery failed (%s) at %s", c.Error, when)
	}
	out := fmt.Sprintf("%d models from %s at %s", len(c.Models), c.Source, when)
	if c.Stale {
		out += " (stale)"
	}
	return out
}
