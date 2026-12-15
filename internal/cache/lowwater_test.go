package cache

import (
	"fmt"
	"testing"
	"time"
)

// TestFullCacheDoesNotPruneOnEveryWrite checks that a write that pushes the
// cache over its entry limit evicts down to the low-water mark, so the next
// writes do not each trigger a full prune.
func TestFullCacheDoesNotPruneOnEveryWrite(t *testing.T) {
	c, err := OpenDir(t.TempDir(), Policy{Enabled: true, MaxBytes: 64 << 20, MaxEntries: 100, TTL: time.Hour})
	if err != nil {
		t.Fatal(err)
	}
	put := func(i int) {
		t.Helper()
		if _, err := c.Put(KeySpec{
			ArtifactType:     ArtifactFileAnalysis,
			SchemaVersion:    1,
			GeneratorVersion: "1",
			InputHash:        HashString(fmt.Sprintf("in-%d", i)),
		}, sampleArtifact{Name: fmt.Sprint(i)}, PutOptions{}); err != nil {
			t.Fatal(err)
		}
	}
	for i := 0; i < 100; i++ {
		put(i)
	}
	if got := c.Stats().EntriesEvicted; got != 0 {
		t.Fatalf("evicted %d entries at the limit, want 0", got)
	}
	put(100) // 101 entries: over the limit, evict down to 90
	if got := c.Stats().EntriesEvicted; got != 11 {
		t.Fatalf("evicted %d entries, want 11 (down to the low-water mark of 90)", got)
	}
	if u := c.store.usage(); u.entries != 90 {
		t.Fatalf("entries after eviction = %d, want 90", u.entries)
	}
	for i := 101; i < 111; i++ { // back up to 100: no eviction
		put(i)
	}
	if got := c.Stats().EntriesEvicted; got != 11 {
		t.Fatalf("evicted %d entries while under the limit, want still 11", got)
	}
	put(111) // 101 again
	if got := c.Stats().EntriesEvicted; got != 22 {
		t.Fatalf("evicted %d entries, want 22", got)
	}
}

func TestLowWater(t *testing.T) {
	cases := []struct{ in, want int64 }{{0, 0}, {-1, 0}, {1, 1}, {3, 2}, {10, 9}, {10000, 9000}}
	for _, c := range cases {
		if got := lowWater(c.in); got != c.want {
			t.Errorf("lowWater(%d) = %d, want %d", c.in, got, c.want)
		}
	}
}
