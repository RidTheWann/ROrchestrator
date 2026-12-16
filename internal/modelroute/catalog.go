package modelroute

import (
	"context"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/config"
	"github.com/RidTheWann/ROrchestrator/internal/modelcap"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/provider/antigravity"
)

// Model is a model available to an execution identity.
type Model struct {
	ID   string `json:"id"`
	Name string `json:"name,omitempty"`
	// Tier is fast, balanced or reasoning (configured, or inferred from the
	// official identifier and display name).
	Tier string `json:"tier"`
	// TierSource is "pinned" or "heuristic".
	TierSource string `json:"tier_source,omitempty"`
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

// Store caches discovered model lists. Since v0.9.5 it is a view over the
// Model Capability Registry (package modelcap), which persists capability
// snapshots under the user state directory; Store keeps the v0.8 API for the
// model router.
type Store struct {
	reg *modelcap.Registry
	// Lister overrides the Antigravity discovery command used by the legacy
	// DiscoverAntigravity entry point (tests inject fakes).
	Lister func(ctx context.Context, agyPath string, env []string) ([]antigravity.Model, error)
	Now    func() time.Time
}

// OpenStore loads the cache at path ("" = memory only).
func OpenStore(path string) *Store { return &Store{reg: modelcap.Open(path)} }

// Registry returns the capability registry behind the store.
func (s *Store) Registry() *modelcap.Registry {
	s.syncClock()
	return s.reg
}

// syncClock passes the store's clock to the registry under the
// registry's lock (the registry may be in use by other goroutines).
func (s *Store) syncClock() {
	if s.Now != nil {
		s.reg.SetNow(s.Now)
	}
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

// CatalogFrom converts a capability snapshot to the model router's catalog.
func CatalogFrom(snap *modelcap.Snapshot) *Catalog {
	if snap == nil {
		return nil
	}
	c := &Catalog{Key: snap.Key, CheckedAt: snap.CheckedAt, Source: snap.Source, Error: snap.Error,
		Added: snap.Added, Removed: snap.Removed, Stale: snap.Stale}
	for _, m := range snap.Models {
		c.Models = append(c.Models, Model{ID: m.ID, Name: m.DisplayName, Tier: m.Tier, TierSource: m.TierSource, Efforts: m.SupportedEfforts, Default: m.Default})
	}
	return c
}

// Cached returns the cached catalog of key (nil when never discovered),
// marking it stale when older than ttl.
func (s *Store) Cached(key string, ttl time.Duration) *Catalog {
	s.syncClock()
	return CatalogFrom(s.reg.Snapshot(key, ttl))
}

// TierAssigner returns the tier function used at discovery: the user's tier
// pins first, then the identifier heuristic (labelled as such).
func TierAssigner(pins map[string]string) func(id, name string) (string, string) {
	return func(id, name string) (string, string) {
		for _, pinned := range pins {
			if strings.EqualFold(pinned, id) {
				return TierOf(id, name, pins), modelcap.TierPinned
			}
		}
		return TierOf(id, name, nil), modelcap.TierHeuristic
	}
}

// Discover runs an adapter's official model discovery through the
// capability registry and returns the router's catalog. On failure the
// previous list is kept and returned with Error set; no model is invented.
func (s *Store) Discover(ctx context.Context, key string, list modelcap.ListFunc, o modelcap.DiscoverOptions, tiers map[string]string) (*Catalog, error) {
	s.syncClock()
	if o.TierOf == nil {
		o.TierOf = TierAssigner(tiers)
	}
	snap, err := s.reg.Discover(ctx, key, list, o)
	return CatalogFrom(snap), err
}

// DiscoverAntigravity is the v0.8 entry point, kept for compatibility: it
// runs `agy models` at agyPath with env.
func (s *Store) DiscoverAntigravity(ctx context.Context, key, agyPath string, env []string, ttl time.Duration, force bool, tiers map[string]string) (*Catalog, error) {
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
	list := func(ctx context.Context) ([]provider.ModelInfo, error) {
		ms, err := lister(ctx, agyPath, env)
		if err != nil {
			return nil, err
		}
		out := make([]provider.ModelInfo, 0, len(ms))
		for _, m := range ms {
			out = append(out, m.Info())
		}
		return out, nil
	}
	return s.Discover(ctx, key, list, modelcap.DiscoverOptions{Provider: antigravity.Name, Source: "agy models", TTL: ttl, Force: force}, tiers)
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
	// The model family decides first; a variant suffix (thinking, high,
	// low) only moves a model within what its family allows: a flash model
	// stays fast however hard it thinks, a sonnet model stays balanced, and
	// the low-effort variant of a top model is balanced.
	switch {
	case has("flash", "lite", "mini", "nano", "haiku", "fast", "small", "instant"):
		return config.TierFast
	case has("opus", "ultra", "pro"):
		if has("low", "minimal") {
			return config.TierBalanced
		}
		return config.TierReasoning
	case has("sonnet"):
		return config.TierBalanced
	case has("thinking", "reasoning", "reason", "deep", "high", "xhigh", "max"):
		return config.TierReasoning
	}
	return config.TierBalanced
}

// variantEffort returns the effort level a model identifier names as its
// variant ("gemini-3-pro-high" → high, "...-thinking" → high), or "" when
// it names none.
func variantEffort(id string) string {
	level := ""
	for _, t := range strings.FieldsFunc(strings.ToLower(id), func(r rune) bool {
		return !(r >= 'a' && r <= 'z' || r >= '0' && r <= '9')
	}) {
		switch t {
		case "minimal":
			level = "low"
		case "low", "medium", "high", "xhigh", "max":
			level = t
		case "thinking":
			if level == "" {
				level = "high"
			}
		}
	}
	return level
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
