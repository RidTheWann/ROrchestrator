package modelcap

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"sync"
	"testing"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/fsutil"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
)

func ptrBool(b bool) *bool                     { return &b }
func ptrInt(v int64) *int64                    { return &v }
func fixedClock(t *time.Time) func() time.Time { return func() time.Time { return *t } }

func TestStatusZeroValueIsUnknown(t *testing.T) {
	var s Status
	if s.Normalize() != Unknown || s.Known() {
		t.Fatalf("zero status = %q", s.Normalize())
	}
	if FromBool(nil) != Unknown || FromBool(ptrBool(false)) != Unsupported || FromBool(ptrBool(true)) != Supported {
		t.Fatal("FromBool")
	}
}

func TestRegisterDuplicateAndValidation(t *testing.T) {
	r := NewMemory()
	m := Model{ID: "model-a", Provider: "fake", Availability: AvailListed}
	if err := r.Register("fake/default", m); err != nil {
		t.Fatal(err)
	}
	if err := r.Register("fake/default", Model{ID: "MODEL-A", Provider: "fake"}); !errors.Is(err, ErrDuplicateModel) {
		t.Fatalf("duplicate (case-insensitive) accepted: %v", err)
	}
	if err := r.Register("fake/default", Model{ID: "", Provider: "fake"}); !errors.Is(err, ErrInvalidModel) {
		t.Fatalf("empty id accepted: %v", err)
	}
	if err := r.Register("fake/default", Model{ID: "b", Provider: "fake", SupportedEfforts: []string{"extreme"}}); !errors.Is(err, ErrInvalidModel) {
		t.Fatalf("unknown effort accepted: %v", err)
	}
	got, ok := r.Find("fake/default", "model-a")
	if !ok || got.Reasoning != Unknown || got.Vision != Unknown || !got.Verified {
		t.Fatalf("registered model: %+v", got)
	}
	if err := r.Update("fake/default", "model-a", func(m *Model) { m.Vision = Supported }); err != nil {
		t.Fatal(err)
	}
	if got, _ := r.Find("fake/default", "model-a"); got.Vision != Supported {
		t.Fatal("update not applied")
	}
	if err := r.Update("fake/default", "nope", func(*Model) {}); !errors.Is(err, ErrUnknownModel) {
		t.Fatalf("update of unknown model: %v", err)
	}
}

func TestDiscoverUnknownStaysUnknown(t *testing.T) {
	r := NewMemory()
	list := func(context.Context) ([]provider.ModelInfo, error) {
		return []provider.ModelInfo{
			{ID: "plain-model"}, // nothing reported
			{ID: "rich-model", Efforts: []string{"low", "HIGH", "bogus"}, ContextWindow: ptrInt(200000), Vision: ptrBool(false)},
			{ID: "plain-model"}, // duplicate entry: first wins
		}, nil
	}
	s, err := r.Discover(context.Background(), "fake/default", list, DiscoverOptions{Provider: "fake", Source: "fake models", CLI: CLIFacts{StreamJSON: true}})
	if err != nil {
		t.Fatal(err)
	}
	if len(s.Models) != 2 {
		t.Fatalf("duplicate not collapsed: %+v", s.Models)
	}
	plain := s.Find("plain-model")
	if plain.ContextWindow != nil || plain.Reasoning != Unknown || plain.Vision != Unknown || plain.Coding != Unknown || plain.ToolCalling != Unknown {
		t.Fatalf("unreported capability not unknown: %+v", plain)
	}
	if plain.Streaming != Supported || plain.Sources["streaming"] == "" {
		t.Fatalf("CLI-wide streaming fact missing: %+v", plain)
	}
	rich := s.Find("rich-model")
	if *rich.ContextWindow != 200000 || rich.Vision != Unsupported || rich.Reasoning != Supported || rich.EffortSource != "model" {
		t.Fatalf("reported facts: %+v", rich)
	}
	if fmt.Sprint(rich.SupportedEfforts) != "[low high]" {
		t.Fatalf("efforts not normalized/filtered: %v", rich.SupportedEfforts)
	}
	if len(plain.Unknowns()) == 0 {
		t.Fatal("unknowns not reported")
	}
}

func TestDiscoverCacheExpiryRefreshAndFailures(t *testing.T) {
	path := filepath.Join(t.TempDir(), "models.json")
	r := Open(path)
	now := time.Date(2026, 12, 1, 10, 0, 0, 0, time.UTC)
	r.Now = fixedClock(&now)
	calls := 0
	ids := []string{"m1", "m2"}
	var fail error
	list := func(context.Context) ([]provider.ModelInfo, error) {
		calls++
		if fail != nil {
			return nil, fail
		}
		var out []provider.ModelInfo
		for _, id := range ids {
			out = append(out, provider.ModelInfo{ID: id})
		}
		return out, nil
	}
	o := DiscoverOptions{Provider: "fake", Source: "fake models", TTL: time.Hour}
	ctx := context.Background()
	if _, err := r.Discover(ctx, "k", list, o); err != nil || calls != 1 {
		t.Fatalf("first discovery: calls=%d err=%v", calls, err)
	}
	if _, err := r.Discover(ctx, "k", list, o); err != nil || calls != 1 {
		t.Fatalf("cache not used within TTL: calls=%d", calls)
	}
	// Persisted and reloaded.
	if s := Open(path).Snapshot("k", time.Hour); s == nil || len(s.Models) != 2 {
		t.Fatalf("not persisted: %+v", s)
	}
	// Expiry triggers a new discovery; availability changes are detected.
	now = now.Add(2 * time.Hour)
	ids = []string{"m1", "m3"}
	s, err := r.Discover(ctx, "k", list, o)
	if err != nil || calls != 2 || fmt.Sprint(s.Added) != "[m3]" || fmt.Sprint(s.Removed) != "[m2]" {
		t.Fatalf("expiry/change detection: calls=%d %+v %v", calls, s, err)
	}
	if r.AvailabilityOf("k", "m2") != AvailRemoved || r.AvailabilityOf("k", "m1") != AvailListed || r.AvailabilityOf("k", "zz") != AvailUnknown {
		t.Fatal("availability of removed/listed/unknown models")
	}
	// Forced refresh within TTL.
	if _, err := r.Discover(ctx, "k", list, DiscoverOptions{Provider: "fake", TTL: time.Hour, Force: true}); err != nil || calls != 3 {
		t.Fatalf("force refresh: calls=%d", calls)
	}
	// A discovery failure keeps the previous list, stale, and says why.
	fail = fmt.Errorf("%w: agy is not signed in", provider.ErrAuth)
	s, err = r.Discover(ctx, "k", list, DiscoverOptions{Provider: "fake", TTL: time.Hour, Force: true})
	if err == nil || !s.Stale || s.ErrorKind != ErrKindAuth || len(s.Models) != 2 {
		t.Fatalf("failed discovery: %+v %v", s, err)
	}
	// An unsupported list command is a discovery failure, not "no models".
	fail = fmt.Errorf("%w: no models command", provider.ErrUnsupported)
	s, err = r.Discover(ctx, "other", list, o)
	if err == nil || s.ErrorKind != ErrKindUnsupported || len(s.Models) != 0 {
		t.Fatalf("unsupported discovery: %+v %v", s, err)
	}
	if r.Snapshot("other", time.Hour) != nil {
		t.Fatal("a failed first discovery must not be cached as an empty model list")
	}
	// Invalidate forces the next discovery.
	r.Invalidate("k")
	if r.Snapshot("k", time.Hour) != nil {
		t.Fatal("invalidate")
	}
}

func TestDiscoverCanceled(t *testing.T) {
	r := NewMemory()
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	list := func(ctx context.Context) ([]provider.ModelInfo, error) { return nil, ctx.Err() }
	s, err := r.Discover(ctx, "k", list, DiscoverOptions{Provider: "fake"})
	if !errors.Is(err, context.Canceled) || s.ErrorKind != ErrKindCanceled {
		t.Fatalf("canceled: %+v %v", s, err)
	}
}

func TestQueryAndEffortValidation(t *testing.T) {
	r := NewMemory()
	_ = r.Register("a/default", Model{ID: "think", Provider: "a", Availability: AvailListed, Reasoning: Supported, SupportedEfforts: []string{"low", "high"}})
	_ = r.Register("a/default", Model{ID: "quick", Provider: "a", Availability: AvailListed, Reasoning: Unsupported})
	_ = r.Register("b/default", Model{ID: "doc", Provider: "b", Availability: AvailDocumented})
	if got := r.Query(Query{Capability: CapReasoning}); len(got) != 1 || got[0].ID != "think" {
		t.Fatalf("supported reasoning: %+v", got)
	}
	if got := r.Query(Query{Capability: CapReasoning, Status: Unknown}); len(got) != 1 || got[0].ID != "doc" {
		t.Fatalf("unknown reasoning: %+v", got)
	}
	if got := r.Query(Query{Effort: "high"}); len(got) != 1 {
		t.Fatalf("effort query: %+v", got)
	}
	if got := r.Query(Query{VerifiedOnly: true}); len(got) != 2 {
		t.Fatalf("verified only: %+v", got)
	}
	if got := r.Query(Query{Provider: "b"}); len(got) != 1 {
		t.Fatalf("provider query: %+v", got)
	}

	perModel := provider.ModelSelection{EffortFlag: true, EffortPerModel: true, EffortLevels: []string{"low", "medium", "high"}}
	if c := r.ValidateEffort("a/default", "think", perModel, "high"); c.Status != Supported || c.Source != "model" {
		t.Fatalf("supported effort: %+v", c)
	}
	if c := r.ValidateEffort("a/default", "think", perModel, "medium"); c.Status != Unsupported {
		t.Fatalf("unsupported effort: %+v", c)
	}
	if c := r.ValidateEffort("a/default", "quick", perModel, "high"); c.Status != Unknown {
		t.Fatalf("per-model CLI without model levels must be unknown: %+v", c)
	}
	global := provider.ModelSelection{EffortFlag: true, EffortLevels: []string{"low", "high"}}
	if c := r.ValidateEffort("a/default", "quick", global, "high"); c.Status != Supported || c.Source != "cli" {
		t.Fatalf("CLI-wide effort: %+v", c)
	}
	if c := ValidateEffort(nil, provider.ModelSelection{}, "high"); c.Status != Unsupported {
		t.Fatalf("no --effort: %+v", c)
	}
	if c := ValidateEffort(nil, global, "extreme"); c.Status != Unsupported {
		t.Fatalf("unknown level: %+v", c)
	}
	if c := ValidateEffort(nil, provider.ModelSelection{EffortFlag: true}, "high"); c.Status != Unknown {
		t.Fatalf("undocumented levels: %+v", c)
	}
}

func TestObservations(t *testing.T) {
	r := Open(filepath.Join(t.TempDir(), "models.json"))
	r.Observe("claude/default", "claude", "opus", true)
	r.Observe("claude/default", "claude", "opus", true)
	r.Observe("claude/default", "claude", "broken", false)
	r.Observe("claude/default", "claude", "", true) // CLI default: not recorded
	obs := r.ObservedModels("claude/default", "claude")
	if len(obs) != 1 || obs[0].ID != "opus" || obs[0].Observed.Successes != 2 || obs[0].Availability != AvailObserved || !obs[0].Verified {
		t.Fatalf("observed: %+v", obs)
	}
	if r.AvailabilityOf("claude/default", "opus") != AvailObserved || r.AvailabilityOf("claude/default", "broken") != AvailUnknown {
		t.Fatal("availability from observations")
	}
}

func TestMigrateV1Catalog(t *testing.T) {
	path := filepath.Join(t.TempDir(), "models.json")
	v1 := map[string]any{"entries": map[string]any{
		"antigravity/default": map[string]any{
			"key": "antigravity/default", "source": "agy models", "checked_at": "2026-11-01T10:00:00Z",
			"models": []map[string]any{{"id": "gemini-x", "tier": "fast", "efforts": []string{"low"}}, {"id": "gemini-y", "tier": "reasoning"}},
		},
	}}
	if err := fsutil.WriteVersionedJSON(path, schemaName, 1, v1); err != nil {
		t.Fatal(err)
	}
	r := Open(path)
	s := r.Snapshot("antigravity/default", 0)
	if s == nil || s.Provider != "antigravity" || len(s.Models) != 2 {
		t.Fatalf("migration: %+v", s)
	}
	x, y := s.Find("gemini-x"), s.Find("gemini-y")
	if x.Reasoning != Supported || y.Reasoning != Unknown || y.Vision != Unknown || x.Availability != AvailListed {
		t.Fatalf("migrated capabilities: %+v %+v", x, y)
	}
	// The next save writes the current schema.
	r.Observe("antigravity/default", "antigravity", "gemini-x", true)
	var env fsutil.Envelope
	b, _ := os.ReadFile(path)
	if err := jsonUnmarshal(b, &env); err != nil || env.Version != schemaVersion {
		t.Fatalf("not rewritten as v%d: %+v %v", schemaVersion, env.Version, err)
	}
	// A file from a newer binary is ignored, not misread.
	if err := fsutil.WriteVersionedJSON(path, schemaName, schemaVersion+1, v1); err != nil {
		t.Fatal(err)
	}
	if Open(path).Snapshot("antigravity/default", 0) != nil {
		t.Fatal("newer schema must not be read")
	}
}

func TestRegistryConcurrentUse(t *testing.T) {
	r := Open(filepath.Join(t.TempDir(), "models.json"))
	list := func(context.Context) ([]provider.ModelInfo, error) {
		return []provider.ModelInfo{{ID: "m1"}, {ID: "m2"}}, nil
	}
	var wg sync.WaitGroup
	for i := 0; i < 16; i++ {
		wg.Add(1)
		go func(i int) {
			defer wg.Done()
			key := fmt.Sprintf("p/%d", i%4)
			_, _ = r.Discover(context.Background(), key, list, DiscoverOptions{Provider: "p", Force: i%2 == 0})
			r.Observe(key, "p", "m1", true)
			_ = r.Query(Query{Provider: "p"})
			_ = r.Snapshot(key, time.Minute)
		}(i)
	}
	wg.Wait()
	if len(r.Keys()) != 4 {
		t.Fatalf("keys: %v", r.Keys())
	}
}

func jsonUnmarshal(b []byte, v any) error { return json.Unmarshal(b, v) }
