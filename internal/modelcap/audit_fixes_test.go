package modelcap

import (
	"context"
	"fmt"
	"path/filepath"
	"sync"
	"testing"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/fsutil"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
)

// JSON null entries in the cache file are dropped, not dereferenced.
func TestOpenIgnoresNullEntries(t *testing.T) {
	path := filepath.Join(t.TempDir(), "models.json")
	doc := map[string]any{
		"snapshots": map[string]any{
			"claude/default": nil,
			"antigravity/default": map[string]any{"key": "antigravity/default", "provider": "antigravity",
				"models": []map[string]any{{"id": "gemini-x"}}},
		},
		"observations": map[string]any{
			"claude/default": map[string]any{"opus": nil, "sonnet": map[string]any{"successes": 1}},
			"claude/other":   nil,
		},
	}
	if err := fsutil.WriteVersionedJSON(path, schemaName, schemaVersion, doc); err != nil {
		t.Fatal(err)
	}
	r := Open(path)
	if keys := r.Keys(); len(keys) != 1 || keys[0] != "antigravity/default" {
		t.Fatalf("keys = %v", keys)
	}
	if obs := r.ObservedModels("claude/default", "claude"); len(obs) != 1 || obs[0].ID != "sonnet" {
		t.Fatalf("observed = %+v", obs)
	}
	r.Observe("claude/other", "claude", "opus", true)
	r.Observe("claude/default", "claude", "opus", false)
	_ = r.Query(Query{})
	_ = r.AvailabilityOf("claude/default", "opus")
}

// Two processes (two registries on one file) keep each other's writes.
func TestRegistryCrossProcessWritesMerge(t *testing.T) {
	path := filepath.Join(t.TempDir(), "models.json")
	a, b := Open(path), Open(path)
	list := func(context.Context) ([]provider.ModelInfo, error) { return []provider.ModelInfo{{ID: "m1"}}, nil }
	if _, err := a.Discover(context.Background(), "p/a", list, DiscoverOptions{Provider: "p"}); err != nil {
		t.Fatal(err)
	}
	if _, err := b.Discover(context.Background(), "p/b", list, DiscoverOptions{Provider: "p"}); err != nil {
		t.Fatal(err)
	}
	a.Observe("claude/default", "claude", "opus", true)
	b.Observe("claude/default", "claude", "sonnet", true)
	r := Open(path)
	if len(r.Keys()) != 2 {
		t.Fatalf("a discovery was lost: %v", r.Keys())
	}
	if obs := r.ObservedModels("claude/default", "claude"); len(obs) != 2 {
		t.Fatalf("an observation was lost: %+v", obs)
	}
}

func TestRegistryParallelProcessesAndClock(t *testing.T) {
	path := filepath.Join(t.TempDir(), "models.json")
	regs := []*Registry{Open(path), Open(path)}
	now := time.Date(2026, 12, 1, 10, 0, 0, 0, time.UTC)
	var wg sync.WaitGroup
	for i := 0; i < 8; i++ {
		wg.Add(1)
		go func(i int) {
			defer wg.Done()
			r := regs[i%2]
			r.SetNow(func() time.Time { return now })
			r.Observe("claude/default", "claude", fmt.Sprintf("m%d", i), true)
			_ = r.Snapshot("claude/default", time.Minute)
		}(i)
	}
	wg.Wait()
	if obs := Open(path).ObservedModels("claude/default", "claude"); len(obs) != 8 {
		t.Fatalf("observations = %d, want 8", len(obs))
	}
}
