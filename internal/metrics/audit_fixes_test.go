package metrics

import (
	"testing"
	"time"
)

func TestLocalMetricsAddMergesPrefixMatch(t *testing.T) {
	var m LocalMetrics
	m.Add(LocalMetrics{StablePrefixBytes: 10})
	if m.StablePrefixMatched {
		t.Fatal("no invocation matched yet")
	}
	m.Add(LocalMetrics{StablePrefixBytes: 10, StablePrefixMatched: true})
	m.Add(LocalMetrics{StablePrefixBytes: 10})
	if !m.StablePrefixMatched || m.StablePrefixBytes != 30 {
		t.Fatalf("merged = %+v", m)
	}
}

// The project's size is counted once, not once per invocation.
func TestAggregateProjectTokensNotSummed(t *testing.T) {
	recs := []Record{
		{RunID: "r1", Provider: "claude", Status: "ok", Estimated: Estimates{ProjectTokens: 1000, PromptTokens: 10}},
		{RunID: "r1", Provider: "claude", Status: "ok", Estimated: Estimates{ProjectTokens: 1000, PromptTokens: 10}},
		{RunID: "r2", Provider: "antigravity", Status: "ok", Estimated: Estimates{ProjectTokens: 1200, PromptTokens: 10}},
	}
	s := Aggregate(recs, time.Time{})
	if s.Total.Estimated.ProjectTokens != 1200 || s.Total.Estimated.PromptTokens != 30 {
		t.Fatalf("total estimates = %+v", s.Total.Estimated)
	}
	for _, p := range s.Providers {
		if p.Provider == "claude" && p.Estimated.ProjectTokens != 1000 {
			t.Fatalf("claude project tokens = %d", p.Estimated.ProjectTokens)
		}
	}
}
