package repl

import (
	"fmt"
	"strings"

	"github.com/RidTheWann/ROrchestrator/internal/metrics"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
)

// savings totals, for this interactive session, the prompt tokens that
// ROrchestrator kept out of the agents' prompts (local estimates) and the
// prompt tokens the providers reported reading from their cache.
type savings struct {
	runs int
	// sent is the estimated prompt tokens sent.
	sent int
	// context is what targeted selection, deduplication and compression
	// kept out: the relevant files sent whole minus the context sent.
	context int
	// output is command output withheld from follow-up prompts.
	output int
	// cacheRead is reported by the providers (0 when none reports it).
	cacheRead int64
}

// add counts one run.
func (s *savings) add(e metrics.Estimates, reported provider.Usage) {
	if e.PromptTokens == 0 && !reported.Reported {
		return
	}
	s.runs++
	s.sent += e.PromptTokens
	if kept := e.CandidateTokens - e.ContextTokens; kept > 0 {
		s.context += kept
	}
	s.output += e.OutputFilteredTokens
	if reported.CacheReadReported || reported.CacheReadTokens > 0 {
		s.cacheRead += reported.CacheReadTokens
	}
}

// line is the savings bar shown under the input box.
func (s *savings) line(g barGlyphs) string {
	if s.runs == 0 {
		return "Tokens saved: none yet (shown after the first task)"
	}
	saved := s.context + s.output
	parts := []string{"Tokens saved " + g.approx + compactNum(int64(saved))}
	if total := saved + s.sent; total > 0 && saved*100 >= total {
		pct := saved * 100 / total
		parts[0] += " " + bar(g, pct, 10) + fmt.Sprintf(" %d%% smaller prompts", pct)
	}
	detail := []string{"context " + compactNum(int64(s.context))}
	if s.output > 0 {
		detail = append(detail, "output "+compactNum(int64(s.output)))
	}
	parts = append(parts, strings.Join(detail, " · "))
	if s.cacheRead > 0 {
		parts = append(parts, "provider cache read "+compactNum(s.cacheRead))
	}
	return strings.Join(parts, " · ")
}

// barGlyphs are the filled and empty cells of a bar and the sign for
// "about".
type barGlyphs struct{ full, empty, approx string }

func bar(g barGlyphs, pct, width int) string {
	if pct < 0 {
		pct = 0
	}
	if pct > 100 {
		pct = 100
	}
	n := (pct*width + 50) / 100
	return strings.Repeat(g.full, n) + strings.Repeat(g.empty, width-n)
}

// compactNum writes 950, 12.4k, 3.1M.
func compactNum(n int64) string {
	switch {
	case n >= 1_000_000:
		return trimZero(fmt.Sprintf("%.1f", float64(n)/1_000_000)) + "M"
	case n >= 1_000:
		return trimZero(fmt.Sprintf("%.1f", float64(n)/1_000)) + "k"
	}
	return fmt.Sprint(n)
}

func trimZero(s string) string { return strings.TrimSuffix(s, ".0") }
