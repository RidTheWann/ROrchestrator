package metrics

import (
	"os"
	"testing"
	"time"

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
