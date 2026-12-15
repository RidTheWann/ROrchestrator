package repl

import (
	"strings"
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/metrics"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
)

func TestSavingsLine(t *testing.T) {
	g := barGlyphs{full: "#", empty: "-", approx: "~"}
	var s savings
	if got := s.line(g); !strings.Contains(got, "none yet") {
		t.Fatalf("empty: %q", got)
	}
	s.add(metrics.Estimates{PromptTokens: 3000, ContextTokens: 2000, CandidateTokens: 11000, OutputFilteredTokens: 1000}, provider.Usage{})
	s.add(metrics.Estimates{PromptTokens: 1000, ContextTokens: 500, CandidateTokens: 300}, provider.Usage{Reported: true, CacheReadTokens: 48000, CacheReadReported: true})
	got := s.line(g)
	// Saved: 9000 (context) + 1000 (output) of 14000 = 71%.
	for _, want := range []string{"Tokens saved ~10k", "#######---", "71% smaller prompts", "context 9k", "output 1k", "provider cache read 48k"} {
		if !strings.Contains(got, want) {
			t.Fatalf("line %q missing %q", got, want)
		}
	}
	if compactNum(1250) != "1.2k" && compactNum(1250) != "1.3k" {
		t.Fatalf("compactNum(1250) = %q", compactNum(1250))
	}
	if compactNum(3_100_000) != "3.1M" || compactNum(950) != "950" {
		t.Fatal("compactNum")
	}
}
