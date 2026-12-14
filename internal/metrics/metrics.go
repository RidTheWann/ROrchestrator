// Package metrics records and aggregates local usage analytics.
//
// Two kinds of numbers are kept strictly apart:
//
//   - Reported: token usage and cost exactly as the provider CLI reported
//     them. Absent when the provider did not report usage.
//   - Estimated: local heuristics (prompt size, context withheld, duplicates
//     removed). These are labelled estimates everywhere they are shown.
//
// Nothing is sent anywhere: analytics stay in .rorch/metrics.jsonl.
package metrics

import (
	"bufio"
	"encoding/json"
	"os"
	"path/filepath"
	"sort"
	"sync"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/store"
)

const recordVersion = 1

// Estimates are local, heuristic token counts.
type Estimates struct {
	PromptTokens           int `json:"prompt_tokens"`
	ContextTokens          int `json:"context_tokens"`
	CandidateTokens        int `json:"candidate_tokens"` // whole-file size of all relevant candidates
	ProjectTokens          int `json:"project_tokens"`   // whole indexed project
	DedupRemovedTokens     int `json:"dedup_removed_tokens"`
	CompressionSavedTokens int `json:"compression_saved_tokens"`
	OutputFilteredTokens   int `json:"output_filtered_tokens"` // command output withheld from follow-up prompts
}

// Record is one provider invocation.
type Record struct {
	V               int            `json:"v"`
	Time            time.Time      `json:"time"`
	RunID           string         `json:"run_id"`
	SessionID       string         `json:"session_id,omitempty"`
	Provider        string         `json:"provider"`
	Role            string         `json:"role"`
	Status          string         `json:"status"` // ok | error | canceled
	Resumed         bool           `json:"resumed,omitempty"`
	DurationMS      int64          `json:"duration_ms"`
	Reported        provider.Usage `json:"reported"`
	Estimated       Estimates      `json:"estimated"`
	FilesSelected   int            `json:"files_selected"`
	FilesReferenced int            `json:"files_referenced"`
	ChunksDeduped   int            `json:"chunks_deduped"`
}

// Path returns the metrics file of a project.
func Path(root string) string { return filepath.Join(store.Dir(root), "metrics.jsonl") }

var mu sync.Mutex

// Append adds a record (append-only JSON lines, 0600).
func Append(root string, r Record) error {
	mu.Lock()
	defer mu.Unlock()
	r.V = recordVersion
	if r.Time.IsZero() {
		r.Time = time.Now().UTC()
	}
	b, err := json.Marshal(r)
	if err != nil {
		return err
	}
	if err := os.MkdirAll(store.Dir(root), 0o700); err != nil {
		return err
	}
	f, err := os.OpenFile(Path(root), os.O_APPEND|os.O_CREATE|os.O_WRONLY, 0o600)
	if err != nil {
		return err
	}
	defer f.Close()
	_, err = f.Write(append(b, '\n'))
	return err
}

// Load reads all records, skipping malformed or newer-version lines.
func Load(root string) ([]Record, error) {
	f, err := os.Open(Path(root))
	if err != nil {
		if os.IsNotExist(err) {
			return nil, nil
		}
		return nil, err
	}
	defer f.Close()
	var out []Record
	sc := bufio.NewScanner(f)
	sc.Buffer(make([]byte, 64<<10), 4<<20)
	for sc.Scan() {
		var r Record
		if json.Unmarshal(sc.Bytes(), &r) != nil || r.V < 1 || r.V > recordVersion {
			continue
		}
		out = append(out, r)
	}
	return out, sc.Err()
}

// ProviderSummary aggregates records of one provider.
type ProviderSummary struct {
	Provider        string         `json:"provider"`
	Invocations     int            `json:"invocations"`
	Errors          int            `json:"errors"`
	Resumed         int            `json:"resumed"`
	ReportedCalls   int            `json:"reported_calls"` // invocations with provider-reported usage
	Reported        provider.Usage `json:"reported"`
	Estimated       Estimates      `json:"estimated"`
	TotalDurationMS int64          `json:"total_duration_ms"`
}

// Summary aggregates all records.
type Summary struct {
	Since         time.Time         `json:"since"`
	Runs          int               `json:"runs"`
	Invocations   int               `json:"invocations"`
	Providers     []ProviderSummary `json:"providers"`
	Total         ProviderSummary   `json:"total"`
	ChunksDeduped int               `json:"chunks_deduped"`
	FilesSelected int               `json:"files_selected"`
}

// Aggregate summarises records, optionally only those after since.
func Aggregate(recs []Record, since time.Time) Summary {
	s := Summary{Since: since}
	by := map[string]*ProviderSummary{}
	runs := map[string]bool{}
	add := func(ps *ProviderSummary, r Record) {
		ps.Invocations++
		if r.Status != "ok" {
			ps.Errors++
		}
		if r.Resumed {
			ps.Resumed++
		}
		if r.Reported.Reported {
			ps.ReportedCalls++
			ps.Reported.Add(r.Reported)
		}
		e := &ps.Estimated
		e.PromptTokens += r.Estimated.PromptTokens
		e.ContextTokens += r.Estimated.ContextTokens
		e.CandidateTokens += r.Estimated.CandidateTokens
		e.ProjectTokens += r.Estimated.ProjectTokens
		e.DedupRemovedTokens += r.Estimated.DedupRemovedTokens
		e.CompressionSavedTokens += r.Estimated.CompressionSavedTokens
		e.OutputFilteredTokens += r.Estimated.OutputFilteredTokens
		ps.TotalDurationMS += r.DurationMS
	}
	for _, r := range recs {
		if !since.IsZero() && r.Time.Before(since) {
			continue
		}
		runs[r.RunID] = true
		ps := by[r.Provider]
		if ps == nil {
			ps = &ProviderSummary{Provider: r.Provider}
			by[r.Provider] = ps
		}
		add(ps, r)
		add(&s.Total, r)
		s.ChunksDeduped += r.ChunksDeduped
		s.FilesSelected += r.FilesSelected
	}
	s.Total.Provider = "total"
	s.Runs = len(runs)
	s.Invocations = s.Total.Invocations
	for _, ps := range by {
		s.Providers = append(s.Providers, *ps)
	}
	sort.Slice(s.Providers, func(i, j int) bool { return s.Providers[i].Provider < s.Providers[j].Provider })
	return s
}
