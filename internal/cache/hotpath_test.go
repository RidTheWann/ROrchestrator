package cache

import (
	"context"
	"errors"
	"fmt"
	"os"
	"strings"
	"testing"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/fsutil"
)

func specN(i int) KeySpec {
	return KeySpec{
		ArtifactType:     ArtifactFileAnalysis,
		SchemaVersion:    1,
		GeneratorVersion: "1",
		Namespace:        fmt.Sprintf("f%d.go", i),
		InputHash:        HashString(fmt.Sprintf("in-%d", i)),
	}
}

func fill(t testing.TB, c *Cache, n int) []string {
	t.Helper()
	keys := make([]string, n)
	for i := 0; i < n; i++ {
		k, err := c.Put(specN(i), sampleArtifact{Name: fmt.Sprint(i)}, PutOptions{})
		if err != nil {
			t.Fatal(err)
		}
		keys[i] = k
	}
	return keys
}

func reads(c *Cache) (full, meta int64) { return c.store.fullReads.Load(), c.store.metaReads.Load() }

// TestHotPathsDoNotReadEveryEntry proves that startup (Stats), Clear and the
// per-file-change invalidation do not read, parse and hash every entry.
func TestHotPathsDoNotReadEveryEntry(t *testing.T) {
	dir := t.TempDir()
	c1, err := OpenDir(dir, DefaultPolicy())
	if err != nil {
		t.Fatal(err)
	}
	const n = 25
	fill(t, c1, n)
	if err := c1.FlushStats(); err != nil {
		t.Fatal(err)
	}

	// Writes keep the manifest current, so a new process needs no reads.
	if _, err := os.Stat(c1.manifestPath()); err != nil {
		t.Fatalf("manifest not written: %v", err)
	}
	// Simulate a cache written by an older version (no manifest).
	if err := os.Remove(c1.manifestPath()); err != nil {
		t.Fatal(err)
	}

	// A new process: Stats reads no entry.
	c2, _ := OpenDir(dir, DefaultPolicy())
	if s := c2.Stats(); s.CurrentEntries != n {
		t.Fatalf("CurrentEntries = %d, want %d", s.CurrentEntries, n)
	}
	if f, m := reads(c2); f != 0 || m != 0 {
		t.Fatalf("Stats read entries: full=%d meta=%d", f, m)
	}
	// The first invalidation in a cache without a manifest reads each
	// entry's metadata once, never the payload hash.
	if _, err := c2.InvalidateWhere(func(Metadata) bool { return false }); err != nil {
		t.Fatal(err)
	}
	if f, m := reads(c2); f != 0 || m != n {
		t.Fatalf("first invalidation: full=%d meta=%d, want 0 and %d", f, m, n)
	}
	// Later invalidations, in this or another process, use the manifest.
	if _, err := c2.InvalidateByPath("f3.go"); err != nil {
		t.Fatal(err)
	}
	c3, _ := OpenDir(dir, DefaultPolicy())
	removed, err := c3.InvalidateByPath("f4.go")
	if err != nil || removed != 1 {
		t.Fatalf("InvalidateByPath = %d, %v", removed, err)
	}
	if _, err := c3.Prune(PruneOptions{}); err != nil {
		t.Fatal(err)
	}
	if _, err := c3.Inspect(InspectOptions{}); err != nil {
		t.Fatal(err)
	}
	if f, m := reads(c3); f != 0 || m != 0 {
		t.Fatalf("manifest not used: full=%d meta=%d", f, m)
	}
	res, err := c3.Clear(ClearOptions{})
	if err != nil || res.EntriesRemoved != n-2 {
		t.Fatalf("Clear = %+v, %v", res, err)
	}
	if f, m := reads(c3); f != 0 || m != 0 {
		t.Fatalf("Clear read entries: full=%d meta=%d", f, m)
	}
}

// TestGetVerifiesLazilyAndVerifyRemovesCorrupt: payload hashes are checked
// on Get and by Verify, not by metadata scans.
func TestGetVerifiesLazilyAndVerifyRemovesCorrupt(t *testing.T) {
	c, _ := OpenDir(t.TempDir(), DefaultPolicy())
	keys := fill(t, c, 3)
	p, _ := c.store.entryPath(keys[1])
	raw, _ := os.ReadFile(p)
	tampered := strings.Replace(string(raw), `\"name\":\"1\"`, `\"name\":\"9\"`, 1)
	if tampered == string(raw) {
		tampered = strings.Replace(string(raw), `"name": "1"`, `"name": "9"`, 1)
	}
	if tampered == string(raw) {
		t.Fatalf("could not tamper entry:\n%s", raw)
	}
	if err := os.WriteFile(p, []byte(tampered), 0o600); err != nil {
		t.Fatal(err)
	}
	if n, _ := c.InvalidateWhere(func(Metadata) bool { return false }); n != 0 {
		t.Fatalf("metadata scan removed %d entries", n)
	}
	res, err := c.Verify()
	if err != nil || res.Checked != 3 || res.CorruptRemoved != 1 {
		t.Fatalf("Verify = %+v, %v", res, err)
	}
	if _, err := os.Stat(p); !errors.Is(err, os.ErrNotExist) {
		t.Fatal("corrupt entry not removed by Verify")
	}
	var out sampleArtifact
	if hit, _, _ := c.Get(keys[0], ArtifactFileAnalysis, &out); !hit || out.Name != "0" {
		t.Fatalf("intact entry lost: hit=%v %+v", hit, out)
	}
}

// TestStaleRemovalKeepsFreshEntry: an entry replaced by a concurrent writer
// between the read and the delete is kept.
func TestStaleRemovalKeepsFreshEntry(t *testing.T) {
	c, _ := OpenDir(t.TempDir(), DefaultPolicy())
	spec := specN(1)
	key, err := c.Put(spec, sampleArtifact{Name: "old"}, PutOptions{TrackedDependencies: map[string]string{"a.go": "h1"}})
	if err != nil {
		t.Fatal(err)
	}
	var out sampleArtifact
	hit, _, _ := c.GetValidated(key, ArtifactFileAnalysis, &out, func(Metadata) bool {
		// Another writer stores a fresh entry under the same key while
		// this reader decides the old one is stale.
		if _, err := c.Put(spec, sampleArtifact{Name: "fresh"}, PutOptions{TrackedDependencies: map[string]string{"a.go": "h2", "b.go": "h3"}}); err != nil {
			t.Fatal(err)
		}
		return false
	})
	if hit {
		t.Fatal("stale entry reported as a hit")
	}
	if hit, meta, _ := c.Get(key, ArtifactFileAnalysis, &out); !hit || out.Name != "fresh" || meta.Dependencies["b.go"] != "h3" {
		t.Fatalf("fresh entry was deleted: hit=%v out=%+v", hit, out)
	}
}

func TestFlushStatsRetainsCountersOnFailure(t *testing.T) {
	dir := t.TempDir()
	c, _ := OpenDir(dir, DefaultPolicy())
	var out sampleArtifact
	c.Get(strings.Repeat("a", 64), ArtifactFileAnalysis, &out) // a miss
	// A directory where stats.json should be makes the write fail.
	if err := os.MkdirAll(statsFilePath(dir), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := c.FlushStats(); err == nil {
		t.Fatal("expected flush to fail")
	}
	if err := os.Remove(statsFilePath(dir)); err != nil {
		t.Fatal(err)
	}
	if err := c.FlushStats(); err != nil {
		t.Fatal(err)
	}
	if got := loadPersistedStats(dir).Misses; got != 1 {
		t.Fatalf("persisted misses = %d, want 1 (counters lost on failed flush)", got)
	}
	// fsutil.Lock keeps the lock file on disk (OS advisory lock); it must
	// simply be free again.
	unlock, err := fsutil.Lock(context.Background(), statsFilePath(dir)+".lock", 0, 0)
	if err != nil {
		t.Fatalf("stats lock not released: %v", err)
	}
	unlock()
}

func TestFlushStatsWaitsForLock(t *testing.T) {
	dir := t.TempDir()
	c, _ := OpenDir(dir, DefaultPolicy())
	c.RecordRecomputed(10)
	// Another process holding the stats lock.
	release, err := fsutil.Lock(context.Background(), statsFilePath(dir)+".lock", 0, 0)
	if err != nil {
		t.Fatal(err)
	}
	done := make(chan error, 1)
	go func() { done <- c.FlushStats() }()
	time.Sleep(50 * time.Millisecond)
	if loadPersistedStats(dir).BytesRecomputed != 0 {
		t.Fatal("stats written while another process held the lock")
	}
	release()
	if err := <-done; err != nil {
		t.Fatal(err)
	}
	if got := loadPersistedStats(dir).BytesRecomputed; got != 10 {
		t.Fatalf("BytesRecomputed = %d, want 10", got)
	}
}

// TestOversizedEntryDoesNotEmptyCache: an artifact bigger than the per-entry
// limit is rejected instead of evicting every other entry.
func TestOversizedEntryDoesNotEmptyCache(t *testing.T) {
	c, _ := OpenDir(t.TempDir(), Policy{Enabled: true, MaxBytes: 16 << 10, MaxEntries: 100, TTL: time.Hour})
	keys := fill(t, c, 3)
	big := sampleArtifact{Name: strings.Repeat("x", 20<<10)}
	if _, err := c.Put(specN(99), big, PutOptions{}); !errors.Is(err, ErrEntryTooLarge) {
		t.Fatalf("oversized Put err = %v, want ErrEntryTooLarge", err)
	}
	var out sampleArtifact
	for _, k := range keys {
		if hit, _, _ := c.Get(k, ArtifactFileAnalysis, &out); !hit {
			t.Fatalf("entry %s evicted by an oversized write", ShortKey(k))
		}
	}
	if u := c.store.usage(); u.entries != 3 {
		t.Fatalf("entries on disk = %d, want 3", u.entries)
	}
}

func TestSelectEvictionsOversizedFirst(t *testing.T) {
	now := time.Now()
	entries := []diskEntry{
		{key: "a", sizeBytes: 10, lastAccessed: now.Add(-3 * time.Hour)},
		{key: "b", sizeBytes: 10, lastAccessed: now.Add(-2 * time.Hour)},
		{key: "huge", sizeBytes: 1000, lastAccessed: now},
	}
	_, _, evicted := selectEvictions(entries, Policy{MaxBytes: 100}, now, false)
	if len(evicted) != 1 || evicted[0].key != "huge" {
		t.Fatalf("evicted %+v, want only the oversized entry", evicted)
	}
}

func BenchmarkInvalidateWhereWithManifest(b *testing.B) {
	dir := b.TempDir()
	c, _ := OpenDir(dir, DefaultPolicy())
	fill(b, c, 500)
	_, _ = c.InvalidateWhere(func(Metadata) bool { return false }) // builds the manifest
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		c2, _ := OpenDir(dir, DefaultPolicy())
		_, _ = c2.InvalidateWhere(func(Metadata) bool { return false })
		if f, m := reads(c2); f != 0 || m != 0 {
			b.Fatalf("entries read: full=%d meta=%d", f, m)
		}
	}
}
