package orchestrator

import (
	"context"
	"strings"
	"testing"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/metrics"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/router"
)

func pct(v float64) *float64 { return &v }

// C7 end to end: the weekly Opus pool is exhausted while the account still
// has quota. Claude stays the provider and the reasoning task moves to
// Sonnet instead of hitting the exhausted Opus pool.
func TestQuotaPoolOpusExhaustedRoutesToSonnet(t *testing.T) {
	e := setup(t, "success")
	eng := e.engine(t)
	if err := eng.Quota.RecordRateLimit("claude", "", provider.RateLimitInfo{Status: "allowed", Window: "five_hour", UsedPct: pct(20)}); err != nil {
		t.Fatal(err)
	}
	if err := eng.Quota.RecordRateLimit("claude", "", provider.RateLimitInfo{Status: "rejected", Window: "seven_day_opus"}); err != nil {
		t.Fatal(err)
	}
	// The other models keep the provider available (no low-quota penalty).
	if lvl, why := eng.providerQuotaState("claude", nil); lvl != router.QuotaAvailable || !strings.Contains(why, "seven_day_opus") {
		t.Fatalf("provider quota = %q (%s), want AVAILABLE noting the Opus pool", lvl, why)
	}
	rep, err := eng.Run(context.Background(), RunOptions{
		Task: "investigate the intermittent race condition that corrupts results in calc under concurrency", NoVerify: true, NoReview: true})
	if err != nil {
		t.Fatalf("%v %v", err, rep.Warnings)
	}
	if rep.Decision.Primary != "claude" {
		for _, c := range rep.Decision.ProviderReport.Candidates {
			t.Logf("%s %d %+v", c.Provider, c.Score, c.ScoreBreakdown)
		}
		t.Fatalf("primary = %q, want claude", rep.Decision.Primary)
	}
	calls := taskCalls(t, e.rec)
	if len(calls) == 0 {
		t.Fatal("no task call")
	}
	if got := flagValue(calls[0].Args, "--model"); got != "sonnet" {
		t.Fatalf("--model %q, want sonnet (route %+v)", got, rep.Route)
	}
	if !strings.Contains(strings.Join(rep.Route.Notes, ";"), "skipped opus") {
		t.Fatalf("fallback not reported: %+v", rep.Route.Notes)
	}
}

// An exhausted account-wide window still takes the provider out.
func TestQuotaPoolWindowExhaustedIsExhausted(t *testing.T) {
	e := setup(t, "success")
	eng := e.engine(t)
	eng.Quota.RecordRateLimit("claude", "", provider.RateLimitInfo{Status: "rejected", Window: "five_hour"})
	if lvl, why := eng.providerQuotaState("claude", nil); lvl != router.QuotaExhausted || !strings.Contains(why, "five_hour") {
		t.Fatalf("provider quota = %q (%s), want EXHAUSTED", lvl, why)
	}
}

// After a failover the backup that carried the run is credited, not the
// primary that failed.
func TestRecentRunsCreditsFailoverBackup(t *testing.T) {
	t0 := time.Date(2026, 12, 1, 10, 0, 0, 0, time.UTC)
	recs := []metrics.Record{
		{Time: t0, RunID: "r1", Provider: "claude", Role: "implement", Status: "error"},
		{Time: t0.Add(time.Second), RunID: "r1", Provider: "antigravity", Role: "implement", Status: "ok"},
		{Time: t0.Add(2 * time.Second), RunID: "r2", Provider: "antigravity", Role: "answer", Status: "error"},
		{Time: t0.Add(3 * time.Second), RunID: "r2", Provider: "claude", Role: "answer", Status: "ok"},
		{Time: t0.Add(4 * time.Second), RunID: "r3", Provider: "antigravity", Role: "answer", Status: "ok"},
		{Time: t0.Add(5 * time.Second), RunID: "r3", Provider: "claude", Role: "implement", Status: "ok"},
	}
	got := recentRuns(recs, 20)
	if got["antigravity"] != 1 || got["claude"] != 2 {
		t.Fatalf("recentRuns = %v, want antigravity 1 (r1), claude 2 (r2, r3)", got)
	}
}
