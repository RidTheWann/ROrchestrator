package metrics

import (
	"os"
	"path/filepath"
	"testing"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/cache"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
)

func TestAppendLoadAggregate(t *testing.T) {
	root := t.TempDir()
	Append(root, Record{RunID: "r1", Provider: "claude", Status: "ok", Reported: provider.Usage{Reported: true, InputTokens: 100, OutputTokens: 10, CostUSD: 0.01, CostReported: true},
		Estimated: Estimates{PromptTokens: 90, CandidateTokens: 1000, ContextTokens: 60, DedupRemovedTokens: 5}, FilesSelected: 3})
	Append(root, Record{RunID: "r1", Provider: "claude", Status: "ok", Resumed: true, Reported: provider.Usage{Reported: true, InputTokens: 50}})
	Append(root, Record{RunID: "r2", Provider: "antigravity", Status: "error", Estimated: Estimates{PromptTokens: 40}})
	// Corrupt and future-version lines are skipped.
	f, _ := os.OpenFile(Path(root), os.O_APPEND|os.O_WRONLY, 0o600)
	f.WriteString("garbage\n{\"v\":99}\n")
	f.Close()
	recs, err := Load(root)
	if err != nil || len(recs) != 3 {
		t.Fatalf("%d %v", len(recs), err)
	}
	s := Aggregate(recs, time.Time{})
	if s.Runs != 2 || s.Invocations != 3 || s.Total.Reported.InputTokens != 150 || s.Total.ReportedCalls != 2 || s.Total.Errors != 1 {
		t.Fatalf("%+v", s)
	}
	if len(s.Providers) != 2 || s.Providers[0].Provider != "antigravity" || s.Providers[0].Reported.Reported {
		t.Fatalf("antigravity must have no reported usage: %+v", s.Providers)
	}
	if s.Providers[1].Resumed != 1 || s.Total.Estimated.CandidateTokens != 1000 {
		t.Fatalf("%+v", s.Providers[1])
	}
	if Aggregate(recs, time.Now().Add(time.Hour)).Invocations != 0 {
		t.Fatal("since filter")
	}
}

func TestV1MigrationAndAggregateCache(t *testing.T) {
	root := t.TempDir()
	// Write a legacy v1 record for Claude and Antigravity directly to metrics.jsonl.
	if err := os.MkdirAll(filepath.Join(root, ".rorch"), 0o700); err != nil {
		t.Fatal(err)
	}
	legacy := `{"v":1,"time":"2026-12-10T10:00:00Z","run_id":"r1","provider":"claude","role":"implement","status":"ok","reported":{"reported":true,"input_tokens":500,"output_tokens":100,"cache_read_tokens":2000,"cache_write_tokens":300},"estimated":{"prompt_tokens":400,"dedup_removed_tokens":80,"compression_saved_tokens":20},"chunks_deduped":2}` + "\n" +
		`{"v":1,"time":"2026-12-10T10:05:00Z","run_id":"r2","provider":"antigravity","role":"review","status":"ok","resumed":true,"reported":{"reported":true,"input_tokens":800,"output_tokens":120,"cache_read_tokens":600,"thinking_tokens":90},"estimated":{"prompt_tokens":300}}` + "\n"
	if err := os.WriteFile(Path(root), []byte(legacy), 0o600); err != nil {
		t.Fatal(err)
	}
	recs, err := Load(root)
	if err != nil || len(recs) != 2 {
		t.Fatalf("load migrated v1: %d %v", len(recs), err)
	}
	// Claude migrated record reports both reads and writes; Antigravity does NOT report writes.
	if !recs[0].Reported.CacheReadReported || !recs[0].Reported.CacheWriteReported {
		t.Fatalf("claude v1 migration flags: %+v", recs[0].Reported)
	}
	if !recs[1].Reported.CacheReadReported || recs[1].Reported.CacheWriteReported || !recs[1].Reported.ThinkingReported {
		t.Fatalf("antigravity v1 migration must not fabricate cache writes: %+v", recs[1].Reported)
	}

	// Append a v2 record with explicit LocalMetrics.
	if err := Append(root, Record{
		RunID: "r3", Provider: "claude", Role: "implement", Status: "ok",
		Reported: provider.Usage{Reported: true, InputTokens: 100, OutputTokens: 20, CacheReadTokens: 500, CacheReadReported: true, CacheWriteTokens: 0, CacheWriteReported: true},
		Local:    LocalMetrics{LocalCacheHits: 10, LocalCacheMisses: 2, BytesReused: 4096, BytesRecomputed: 1024, ContextRetrievedChunks: 4, ContextDeduplicatedChunks: 1, SessionReused: 1},
		Estimated: Estimates{
			PromptTokens: 200, DedupRemovedTokens: 50, CompressionSavedTokens: 10, OutputFilteredTokens: 30, StablePrefixTokens: 120,
		},
	}); err != nil {
		t.Fatal(err)
	}

	recs, err = Load(root)
	if err != nil || len(recs) != 3 {
		t.Fatalf("reload v1+v2: %d %v", len(recs), err)
	}

	localSnap := cache.Snapshot{Hits: 12, Misses: 3, CurrentEntries: 8, CurrentSizeBytes: 8192, BytesReused: 4096, BytesRecomputed: 1024}
	cr := AggregateCache(recs, localSnap, time.Time{})
	if cr.LocalCache.Hits != 12 || cr.LocalCache.Misses != 3 || cr.LocalCache.BytesReused != 4096 {
		t.Fatalf("local cache snapshot: %+v", cr.LocalCache)
	}
	if cl := cr.ProviderCache["claude"]; !cl.CacheReadReported || cl.CacheReadTokens != 2500 || !cl.CacheWriteReported || cl.CacheWriteTokens != 300 {
		t.Fatalf("claude provider cache: %+v", cl)
	}
	if ag := cr.ProviderCache["antigravity"]; !ag.CacheReadReported || ag.CacheReadTokens != 600 || ag.CacheWriteReported {
		t.Fatalf("antigravity provider cache must keep writes unreported: %+v", ag)
	}
	if cr.Estimated.EstimatedTokenReduction != 190 || cr.LocalMeasured.SessionReused != 2 {
		t.Fatalf("estimates/local: est=%+v local=%+v", cr.Estimated, cr.LocalMeasured)
	}
}

func TestOutcomeAndProviderPerformance(t *testing.T) {
	root := t.TempDir()
	now := time.Now().UTC()
	// Record 5 non-canceled runs for claude (3 ok, 2 trailing errors) + 1 canceled (excluded).
	for i, st := range []struct {
		status string
		errCat string
		ago    time.Duration
	}{
		{"ok", "", 5 * time.Hour},
		{"ok", "", 4 * time.Hour},
		{"ok", "", 3 * time.Hour},
		{"canceled", "canceled", 2 * time.Hour},
		{"error", "temporary_error", 1 * time.Hour},
		{"error", "rate_limit_or_quota", 10 * time.Minute},
	} {
		if err := Append(root, Record{
			Time: now.Add(-st.ago), RunID: "r" + string(rune('1'+i)), Provider: "claude",
			Role: "implement", TaskType: "bugfix", Status: st.status, ErrorCategory: st.errCat, DurationMS: 1000,
		}); err != nil {
			t.Fatal(err)
		}
	}
	if err := AppendOutcome(root, Outcome{Time: now.Add(-4 * time.Hour), RunID: "r1", Provider: "claude", TaskType: "bugfix", Passed: true, ChecksRan: 2}); err != nil {
		t.Fatal(err)
	}
	if err := AppendOutcome(root, Outcome{Time: now.Add(-3 * time.Hour), RunID: "r2", Provider: "claude", TaskType: "bugfix", Passed: false, ChecksRan: 2, ChecksFail: 1}); err != nil {
		t.Fatal(err)
	}

	recs, err := Load(root)
	if err != nil || len(recs) != 6 {
		t.Fatalf("recs=%d err=%v", len(recs), err)
	}
	outs, err := LoadOutcomes(root)
	if err != nil || len(outs) != 2 {
		t.Fatalf("outs=%d err=%v", len(outs), err)
	}
	perf := AggregateProviderPerformance(recs, outs, now.Add(-24*time.Hour), now, "bugfix")
	cp := perf["claude"]
	if cp.Observations != 5 || cp.Successes != 3 || cp.Errors != 2 || cp.RecentFailureStreak != 2 || cp.LastErrorCategory != "rate_limit_or_quota" {
		t.Fatalf("claude perf = %+v", cp)
	}
	if cp.VerifiedRuns != 2 || cp.VerificationPasses != 1 || cp.VerificationFails != 1 {
		t.Fatalf("verification perf = %+v", cp)
	}
}
