package cache

import (
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"runtime"
	"sync"
	"testing"
	"time"
)

type sampleArtifact struct {
	Name   string   `json:"name"`
	Values []string `json:"values"`
	Count  int      `json:"count"`
}

func TestComputeKeyDeterminismAndUniqueness(t *testing.T) {
	base := KeySpec{
		ArtifactType:     ArtifactFileAnalysis,
		SchemaVersion:    1,
		GeneratorVersion: "2",
		Namespace:        "pkg/foo.go",
		InputHash:        HashString("package foo"),
		ConfigHash:       HashString("Go"),
		Dependencies:     map[string]string{"a.go": "hashA", "b.go": "hashB"},
	}

	k1, err := ComputeKey(base)
	if err != nil {
		t.Fatalf("ComputeKey: %v", err)
	}
	if !IsValidKey(k1) {
		t.Fatalf("key %q is not a valid 64-hex sha256", k1)
	}

	// Reordered map construction yields identical key.
	reordered := base
	reordered.Dependencies = map[string]string{"b.go": "hashB", "a.go": "hashA"}
	k2, err := ComputeKey(reordered)
	if err != nil || k1 != k2 {
		t.Fatalf("non-deterministic key: %q vs %q (%v)", k1, k2, err)
	}

	// Changing any meaningful field must produce a distinct key.
	mutations := []struct {
		name string
		mod  func(*KeySpec)
	}{
		{"artifact_type", func(s *KeySpec) { s.ArtifactType = ArtifactProjectMap }},
		{"schema_version", func(s *KeySpec) { s.SchemaVersion = 2 }},
		{"generator_version", func(s *KeySpec) { s.GeneratorVersion = "3" }},
		{"namespace", func(s *KeySpec) { s.Namespace = "pkg/bar.go" }},
		{"input_hash", func(s *KeySpec) { s.InputHash = HashString("package bar") }},
		{"config_hash", func(s *KeySpec) { s.ConfigHash = HashString("Python") }},
		{"dependency_value", func(s *KeySpec) { s.Dependencies = map[string]string{"a.go": "hashA2", "b.go": "hashB"} }},
		{"dependency_added", func(s *KeySpec) {
			s.Dependencies = map[string]string{"a.go": "hashA", "b.go": "hashB", "c.go": "hashC"}
		}},
	}
	for _, m := range mutations {
		spec := base
		m.mod(&spec)
		km, err := ComputeKey(spec)
		if err != nil {
			t.Fatalf("%s: %v", m.name, err)
		}
		if km == k1 {
			t.Errorf("mutation %s produced colliding key %q", m.name, km)
		}
	}

	// Invalid specs fail cleanly.
	if _, err := ComputeKey(KeySpec{}); err == nil {
		t.Fatal("empty spec should error")
	}
}

func TestStoragePutGetAndAtomicPersistence(t *testing.T) {
	dir := t.TempDir()
	c, err := OpenDir(dir, DefaultPolicy())
	if err != nil {
		t.Fatal(err)
	}
	spec := KeySpec{
		ArtifactType:     ArtifactFileAnalysis,
		SchemaVersion:    1,
		GeneratorVersion: "2",
		Namespace:        "calc/calc.go",
		InputHash:        HashString("func Add(a, b int) int { return a + b }"),
	}
	want := sampleArtifact{Name: "calc", Values: []string{"Add"}, Count: 1}
	key, err := c.Put(spec, want, PutOptions{})
	if err != nil {
		t.Fatalf("Put: %v", err)
	}

	// Verify file exists with 0600 permissions and no leftover temp files.
	entryFile := filepath.Join(dir, "objects", key[:2], key+".json")
	st, err := os.Stat(entryFile)
	if err != nil {
		t.Fatalf("entry file missing: %v", err)
	}
	// Windows has no Unix permission bits (files report 0666).
	if runtime.GOOS != "windows" && st.Mode().Perm() != 0o600 {
		t.Errorf("perm = %o, want 0600", st.Mode().Perm())
	}

	// Re-open cache from disk (persistence across instances).
	c2, err := OpenDir(dir, DefaultPolicy())
	if err != nil {
		t.Fatal(err)
	}
	var got sampleArtifact
	hit, meta, err := c2.Get(key, ArtifactFileAnalysis, &got)
	if err != nil || !hit {
		t.Fatalf("Get hit=%v err=%v", hit, err)
	}
	if got.Name != want.Name || len(got.Values) != 1 || got.Values[0] != "Add" || meta.Key != key {
		t.Fatalf("got=%+v meta=%+v", got, meta)
	}

	// Wrong artifact type must not report a hit.
	var wrong sampleArtifact
	hit, _, err = c2.Get(key, ArtifactProjectMap, &wrong)
	if err != nil || hit {
		t.Fatalf("wrong artifact type hit=%v err=%v", hit, err)
	}
}

func TestExpiration(t *testing.T) {
	c, err := OpenDir(t.TempDir(), Policy{Enabled: true, MaxBytes: 1 << 20, MaxEntries: 100, TTL: time.Hour})
	if err != nil {
		t.Fatal(err)
	}
	now := time.Date(2026, 12, 14, 12, 0, 0, 0, time.UTC)
	c.nowFn = func() time.Time { return now }

	spec := KeySpec{
		ArtifactType:     ArtifactRetrieval,
		SchemaVersion:    1,
		GeneratorVersion: "2",
		InputHash:        HashString("task-1"),
	}
	key, err := c.Put(spec, sampleArtifact{Name: "sel"}, PutOptions{})
	if err != nil {
		t.Fatal(err)
	}

	var got sampleArtifact
	if hit, _, err := c.Get(key, ArtifactRetrieval, &got); err != nil || !hit {
		t.Fatalf("expected hit before expiry: hit=%v err=%v", hit, err)
	}

	// Advance past TTL.
	now = now.Add(2 * time.Hour)
	if hit, _, err := c.Get(key, ArtifactRetrieval, &got); err != nil || hit {
		t.Fatalf("expected miss after expiry: hit=%v err=%v", hit, err)
	}
	// Expired entry should have been removed.
	items, _ := c.Inspect(InspectOptions{})
	if len(items) != 0 {
		t.Fatalf("expired entry not cleaned up: %+v", items)
	}
}

func TestLRUEvictionByEntriesAndSize(t *testing.T) {
	dir := t.TempDir()
	c, err := OpenDir(dir, Policy{Enabled: true, MaxBytes: 10 << 20, MaxEntries: 3, TTL: time.Hour})
	if err != nil {
		t.Fatal(err)
	}
	now := time.Date(2026, 12, 14, 12, 0, 0, 0, time.UTC)
	c.nowFn = func() time.Time { return now }

	keys := make([]string, 4)
	for i := 0; i < 3; i++ {
		now = now.Add(5 * time.Second)
		k, err := c.Put(KeySpec{
			ArtifactType:     ArtifactFileAnalysis,
			SchemaVersion:    1,
			GeneratorVersion: "2",
			InputHash:        HashString(fmt.Sprintf("input-%d", i)),
		}, sampleArtifact{Name: fmt.Sprintf("f%d", i)}, PutOptions{})
		if err != nil {
			t.Fatal(err)
		}
		keys[i] = k
		// Align file mtime with virtual clock so LRU scan reflects virtual order.
		p, _ := c.store.entryPath(k)
		_ = os.Chtimes(p, now, now)
	}

	// Access entry 0 so entry 1 becomes least-recently-used.
	now = now.Add(10 * time.Second)
	var out sampleArtifact
	if hit, _, _ := c.Get(keys[0], ArtifactFileAnalysis, &out); !hit {
		t.Fatal("expected hit on keys[0]")
	}
	p0, _ := c.store.entryPath(keys[0])
	_ = os.Chtimes(p0, now, now)

	// Insert 4th entry; MaxEntries=3 triggers LRU eviction of keys[1].
	now = now.Add(5 * time.Second)
	k3, err := c.Put(KeySpec{
		ArtifactType:     ArtifactFileAnalysis,
		SchemaVersion:    1,
		GeneratorVersion: "2",
		InputHash:        HashString("input-3"),
	}, sampleArtifact{Name: "f3"}, PutOptions{})
	if err != nil {
		t.Fatal(err)
	}
	keys[3] = k3

	if hit, _, _ := c.Get(keys[1], ArtifactFileAnalysis, &out); hit {
		t.Fatal("keys[1] should have been evicted as LRU")
	}
	if hit, _, _ := c.Get(keys[0], ArtifactFileAnalysis, &out); !hit {
		t.Fatal("keys[0] was recently accessed and should remain")
	}
	if hit, _, _ := c.Get(keys[3], ArtifactFileAnalysis, &out); !hit {
		t.Fatal("keys[3] was just added and should remain")
	}

	// Size-based prune.
	res, err := c.Prune(PruneOptions{MaxBytes: 1})
	if err != nil {
		t.Fatal(err)
	}
	if res.EvictedRemoved < 1 || res.RemainingCount != 0 {
		t.Fatalf("size prune failed: %+v", res)
	}
}

func TestCorruptionRecovery(t *testing.T) {
	dir := t.TempDir()
	c, err := OpenDir(dir, DefaultPolicy())
	if err != nil {
		t.Fatal(err)
	}
	spec := KeySpec{
		ArtifactType:     ArtifactFileAnalysis,
		SchemaVersion:    1,
		GeneratorVersion: "2",
		InputHash:        HashString("corrupt-me"),
	}
	key, err := c.Put(spec, sampleArtifact{Name: "good", Count: 42}, PutOptions{})
	if err != nil {
		t.Fatal(err)
	}
	p, err := c.store.entryPath(key)
	if err != nil {
		t.Fatal(err)
	}

	// Case 1: Truncated / invalid JSON.
	if err := os.WriteFile(p, []byte("{corrupt json"), 0o600); err != nil {
		t.Fatal(err)
	}
	var got sampleArtifact
	hit, _, err := c.Get(key, ArtifactFileAnalysis, &got)
	if err != nil || hit {
		t.Fatalf("corrupt JSON must return miss without error: hit=%v err=%v", hit, err)
	}
	if _, statErr := os.Stat(p); !errors.Is(statErr, os.ErrNotExist) {
		t.Fatal("corrupt entry was not removed during recovery")
	}

	// Case 2: Tampered payload (valid JSON, broken SHA-256 checksum).
	key, _ = c.Put(spec, sampleArtifact{Name: "good", Count: 42}, PutOptions{})
	raw, _ := os.ReadFile(p)
	tampered := []byte(string(raw))
	// Replace "good" with "evil" (same length -> length matches, SHA-256 fails).
	for i := 0; i+4 <= len(tampered); i++ {
		if string(tampered[i:i+4]) == "good" {
			copy(tampered[i:i+4], "evil")
			break
		}
	}
	if err := os.WriteFile(p, tampered, 0o600); err != nil {
		t.Fatal(err)
	}
	hit, _, err = c.Get(key, ArtifactFileAnalysis, &got)
	if err != nil || hit {
		t.Fatalf("tampered payload must be rejected: hit=%v err=%v got=%+v", hit, err, got)
	}
	snap := c.Stats()
	if snap.CorruptionRecoveries < 2 {
		t.Fatalf("expected >= 2 corruption recoveries, got %d", snap.CorruptionRecoveries)
	}
}

func TestSecretExclusionAndPathTraversalProtection(t *testing.T) {
	c, err := OpenDir(t.TempDir(), DefaultPolicy())
	if err != nil {
		t.Fatal(err)
	}

	// Secret path in namespace is rejected.
	_, err = c.Put(KeySpec{
		ArtifactType:     ArtifactFileAnalysis,
		SchemaVersion:    1,
		GeneratorVersion: "2",
		Namespace:        ".env",
		InputHash:        HashString("x"),
	}, sampleArtifact{Name: "env"}, PutOptions{})
	if !errors.Is(err, ErrSecretExcluded) {
		t.Fatalf("expected ErrSecretExcluded for .env namespace, got %v", err)
	}

	// Secret content inside payload is rejected.
	_, err = c.Put(KeySpec{
		ArtifactType:     ArtifactRetrieval,
		SchemaVersion:    1,
		GeneratorVersion: "2",
		InputHash:        HashString("secret-payload"),
	}, map[string]string{"body": "sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789"}, PutOptions{})
	if !errors.Is(err, ErrSecretExcluded) {
		t.Fatalf("expected ErrSecretExcluded for API key payload, got %v", err)
	}

	// Secret key name with credential value is rejected.
	_, err = c.Put(KeySpec{
		ArtifactType:     ArtifactConfigMeta,
		SchemaVersion:    1,
		GeneratorVersion: "2",
		InputHash:        HashString("oauth"),
	}, map[string]string{"oauth_token": "secret-value"}, PutOptions{})
	if !errors.Is(err, ErrSecretExcluded) {
		t.Fatalf("expected ErrSecretExcluded for oauth_token field, got %v", err)
	}

	// Legitimate non-secret numeric field named "tokens" is allowed.
	_, err = c.Put(KeySpec{
		ArtifactType:     ArtifactFileAnalysis,
		SchemaVersion:    1,
		GeneratorVersion: "2",
		Namespace:        "internal/auth/auth.go",
		InputHash:        HashString("legit"),
	}, map[string]any{"tokens": 123456, "path": "internal/auth/auth.go"}, PutOptions{})
	if err != nil {
		t.Fatalf("legitimate artifact rejected: %v", err)
	}

	// Path traversal keys are rejected.
	for _, bad := range []string{"../etc/passwd", "../../secret", "abc", "UPPERCASE" + HashString("x")[9:]} {
		if hit, _, err := c.Get(bad, ArtifactFileAnalysis, nil); hit || !errors.Is(err, ErrInvalidKey) {
			t.Errorf("key %q: hit=%v err=%v, want ErrInvalidKey", bad, hit, err)
		}
	}
}

func TestConcurrentAccess(t *testing.T) {
	c, err := OpenDir(t.TempDir(), Policy{Enabled: true, MaxBytes: 8 << 20, MaxEntries: 200, TTL: time.Hour})
	if err != nil {
		t.Fatal(err)
	}
	var wg sync.WaitGroup
	for g := 0; g < 8; g++ {
		wg.Add(1)
		go func(id int) {
			defer wg.Done()
			for i := 0; i < 25; i++ {
				spec := KeySpec{
					ArtifactType:     ArtifactFileAnalysis,
					SchemaVersion:    1,
					GeneratorVersion: "2",
					Namespace:        fmt.Sprintf("pkg/f%d.go", i%10),
					InputHash:        HashString(fmt.Sprintf("content-%d-%d", id%3, i%10)),
				}
				key, err := c.Put(spec, sampleArtifact{Name: spec.Namespace, Count: i}, PutOptions{})
				if err != nil {
					t.Errorf("Put: %v", err)
					return
				}
				var got sampleArtifact
				_, _, err = c.Get(key, ArtifactFileAnalysis, &got)
				if err != nil {
					t.Errorf("Get: %v", err)
					return
				}
				if i%10 == 0 {
					_, _ = c.Inspect(InspectOptions{Limit: 10})
				}
				if i%12 == 0 {
					_, _ = c.Prune(PruneOptions{ExpiredOnly: true})
				}
			}
		}(g)
	}
	wg.Wait()
	if err := c.FlushStats(); err != nil {
		t.Fatalf("FlushStats: %v", err)
	}
}
