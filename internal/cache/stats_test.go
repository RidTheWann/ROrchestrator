package cache

import (
	"testing"
)

func TestStatsAccuracyAndPersistence(t *testing.T) {
	dir := t.TempDir()
	c, err := OpenDir(dir, DefaultPolicy())
	if err != nil {
		t.Fatal(err)
	}

	spec := KeySpec{
		ArtifactType:     ArtifactFileAnalysis,
		SchemaVersion:    1,
		GeneratorVersion: "2",
		Namespace:        "main.go",
		InputHash:        HashString("package main"),
	}
	key, _ := ComputeKey(spec)

	// Cold miss must never count as a hit.
	var got sampleArtifact
	if hit, _, _ := c.Get(key, ArtifactFileAnalysis, &got); hit {
		t.Fatal("cold lookup must miss")
	}
	c.RecordRecomputed(512)
	if _, err := c.Put(spec, sampleArtifact{Name: "main", Count: 1}, PutOptions{}); err != nil {
		t.Fatal(err)
	}
	if hit, _, _ := c.Get(key, ArtifactFileAnalysis, &got); !hit {
		t.Fatal("warm lookup must hit")
	}
	if err := c.FlushStats(); err != nil {
		t.Fatal(err)
	}

	// Re-open in a new Cache instance and verify persisted stats accumulate.
	c2, err := OpenDir(dir, DefaultPolicy())
	if err != nil {
		t.Fatal(err)
	}
	if hit, _, _ := c2.Get(key, ArtifactFileAnalysis, &got); !hit {
		t.Fatal("reopened cache must hit")
	}
	if err := c2.FlushStats(); err != nil {
		t.Fatal(err)
	}

	snap := c2.Stats()
	if snap.Hits != 2 || snap.Misses != 1 || snap.EntriesCreated != 1 {
		t.Fatalf("unexpected counters: %+v", snap)
	}
	if snap.CurrentEntries != 1 || snap.CurrentSizeBytes <= 0 {
		t.Fatalf("unexpected storage size: entries=%d bytes=%d", snap.CurrentEntries, snap.CurrentSizeBytes)
	}
	if snap.BytesRead <= 0 || snap.BytesWritten <= 0 || snap.BytesReused <= 0 || snap.BytesRecomputed != 512 {
		t.Fatalf("unexpected byte stats: %+v", snap)
	}
	if snap.GetOps != 3 || snap.PutOps != 1 {
		t.Fatalf("unexpected op counts: get=%d put=%d", snap.GetOps, snap.PutOps)
	}
	if snap.HitRate() < 0.6 || snap.HitRate() > 0.7 {
		t.Fatalf("unexpected hit rate: %f", snap.HitRate())
	}
	if snap.ByArtifact[ArtifactFileAnalysis] == nil || snap.ByArtifact[ArtifactFileAnalysis].Hits != 2 {
		t.Fatalf("unexpected per-artifact stats: %+v", snap.ByArtifact)
	}

	// Clear without resetting stats keeps counters, removes entries.
	res, err := c2.Clear(ClearOptions{ResetStats: false})
	if err != nil || res.EntriesRemoved != 1 {
		t.Fatalf("Clear: %+v %v", res, err)
	}
	snap2 := c2.Stats()
	if snap2.CurrentEntries != 0 || snap2.Hits != 2 {
		t.Fatalf("after clear: %+v", snap2)
	}
}
