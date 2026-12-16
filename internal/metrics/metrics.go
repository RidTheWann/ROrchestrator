// Package metrics records and aggregates local usage analytics.
//
// Three independent categories are kept strictly apart and never mixed:
//
//   - Reported: token usage, cache read/write tokens, thinking tokens, and cost
//     exactly as the provider CLI reported them. Absent metrics remain marked
//     as not reported.
//   - Local: locally measured counts and bytes (local artifact cache hits and
//     misses, bytes reused/recomputed, chunks retrieved/deduplicated, session
//     reuse, terminal output lines filtered).
//   - Estimated: local heuristic token counts (prompt size, context withheld,
//     estimated token reduction). Never presented as provider measurements and
//     never derived by converting local bytes directly into provider tokens.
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

	"github.com/RidTheWann/ROrchestrator/internal/cache"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/store"
)

// recordVersion 4 adds optional TaskType and ErrorCategory fields for local
// historical reliability signals. Older v1-v3 records are read without loss.
const recordVersion = 4

// LocalMetrics are locally measured, non-estimated operational counters.
// They are strictly distinct from provider-reported token metrics.
type LocalMetrics struct {
	LocalCacheHits            int64 `json:"local_cache_hits,omitempty"`
	LocalCacheMisses          int64 `json:"local_cache_misses,omitempty"`
	BytesReused               int64 `json:"bytes_reused,omitempty"`
	BytesRecomputed           int64 `json:"bytes_recomputed,omitempty"`
	FilesRead                 int   `json:"files_read,omitempty"`
	FilesParsed               int   `json:"files_parsed,omitempty"`
	ContextRetrievedChunks    int   `json:"context_retrieved_chunks,omitempty"`
	ContextDeduplicatedChunks int   `json:"context_deduplicated_chunks,omitempty"`
	OutputFilteredLines       int   `json:"output_filtered_lines,omitempty"`
	SessionReused             int   `json:"session_reused,omitempty"`
	StablePrefixBytes         int   `json:"stable_prefix_bytes,omitempty"`
	StablePrefixMatched       bool  `json:"stable_prefix_matched,omitempty"`
}

// Add accumulates another LocalMetrics into m.
func (m *LocalMetrics) Add(o LocalMetrics) {
	m.LocalCacheHits += o.LocalCacheHits
	m.LocalCacheMisses += o.LocalCacheMisses
	m.BytesReused += o.BytesReused
	m.BytesRecomputed += o.BytesRecomputed
	m.FilesRead += o.FilesRead
	m.FilesParsed += o.FilesParsed
	m.ContextRetrievedChunks += o.ContextRetrievedChunks
	m.ContextDeduplicatedChunks += o.ContextDeduplicatedChunks
	m.OutputFilteredLines += o.OutputFilteredLines
	m.SessionReused += o.SessionReused
	m.StablePrefixBytes += o.StablePrefixBytes
	// Aggregated: true when any accumulated invocation reused its prefix.
	m.StablePrefixMatched = m.StablePrefixMatched || o.StablePrefixMatched
}

// Estimates are local, heuristic token counts.
type Estimates struct {
	PromptTokens           int `json:"prompt_tokens"`
	ContextTokens          int `json:"context_tokens"`
	CandidateTokens        int `json:"candidate_tokens"` // whole-file size of all relevant candidates
	ProjectTokens          int `json:"project_tokens"`   // whole indexed project
	DedupRemovedTokens     int `json:"dedup_removed_tokens"`
	CompressionSavedTokens int `json:"compression_saved_tokens"`
	OutputFilteredTokens   int `json:"output_filtered_tokens"` // command output withheld from follow-up prompts
	StablePrefixTokens     int `json:"stable_prefix_tokens,omitempty"`
}

// EstimatedTokenReduction returns the heuristic prompt-token reduction from
// local deduplication, compression, and output filtering (never mixed with
// provider billing or local cache byte reuse).
func (e Estimates) EstimatedTokenReduction() int {
	return e.DedupRemovedTokens + e.CompressionSavedTokens + e.OutputFilteredTokens
}

// Record is one provider invocation.
type Record struct {
	V               int            `json:"v"`
	Time            time.Time      `json:"time"`
	RunID           string         `json:"run_id"`
	SessionID       string         `json:"session_id,omitempty"`
	Provider        string         `json:"provider"`
	AccountID       string         `json:"account_id,omitempty"`
	Model           string         `json:"model,omitempty"`
	Effort          string         `json:"effort,omitempty"`
	Role            string         `json:"role"`
	TaskType        string         `json:"task_type,omitempty"`
	Status          string         `json:"status"` // ok | error | canceled
	ErrorCategory   string         `json:"error_category,omitempty"`
	Resumed         bool           `json:"resumed,omitempty"`
	DurationMS      int64          `json:"duration_ms"`
	Reported        provider.Usage `json:"reported"`
	Local           LocalMetrics   `json:"local,omitempty"`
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

// migrateRecord upgrades v1 records in memory to v2 semantics without
// fabricating unavailable provider metrics.
func migrateRecord(r *Record) {
	if r.V != 1 {
		return
	}
	if r.Reported.Reported {
		if r.Reported.CacheReadTokens > 0 || r.Provider == "claude" {
			r.Reported.CacheReadReported = true
		}
		if r.Reported.CacheWriteTokens > 0 || r.Provider == "claude" {
			r.Reported.CacheWriteReported = true
		}
		if r.Reported.ThinkingTokens > 0 {
			r.Reported.ThinkingReported = true
		}
	}
	if r.Local.ContextDeduplicatedChunks == 0 && r.ChunksDeduped > 0 {
		r.Local.ContextDeduplicatedChunks = r.ChunksDeduped
	}
	if r.Resumed && r.Local.SessionReused == 0 {
		r.Local.SessionReused = 1
	}
}

// Load reads all records, migrating v1 records and skipping malformed or
// newer-version lines.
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
		migrateRecord(&r)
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
	Local           LocalMetrics   `json:"local"`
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
		ps.Local.Add(r.Local)
		e := &ps.Estimated
		e.PromptTokens += r.Estimated.PromptTokens
		e.ContextTokens += r.Estimated.ContextTokens
		e.CandidateTokens += r.Estimated.CandidateTokens
		// The whole project's size is a level, not a flow: summing it per
		// invocation would count the project once per call.
		if r.Estimated.ProjectTokens > e.ProjectTokens {
			e.ProjectTokens = r.Estimated.ProjectTokens
		}
		e.DedupRemovedTokens += r.Estimated.DedupRemovedTokens
		e.CompressionSavedTokens += r.Estimated.CompressionSavedTokens
		e.OutputFilteredTokens += r.Estimated.OutputFilteredTokens
		e.StablePrefixTokens += r.Estimated.StablePrefixTokens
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

// AccountSummary aggregates the records of one provider account. Account ""
// is the native login used without (or before) a registered account.
type AccountSummary struct {
	Provider      string         `json:"provider"`
	AccountID     string         `json:"account_id"`
	Invocations   int            `json:"invocations"`
	Successes     int            `json:"successes"`
	Errors        int            `json:"errors"`
	SessionReuses int            `json:"session_reuses"`
	ReportedCalls int            `json:"reported_calls"`
	Reported      provider.Usage `json:"reported"`
	Local         LocalMetrics   `json:"local"`
	LastUsed      time.Time      `json:"last_used"`
}

// AggregateAccounts summarises records per provider account, optionally
// filtered by provider and/or account and limited to records after since.
// Token counts are provider-reported only; no subscription usage is derived.
func AggregateAccounts(recs []Record, since time.Time, providerFilter, accountFilter string) []AccountSummary {
	by := map[string]*AccountSummary{}
	for _, r := range recs {
		if (!since.IsZero() && r.Time.Before(since)) || (providerFilter != "" && r.Provider != providerFilter) || (accountFilter != "" && r.AccountID != accountFilter) {
			continue
		}
		key := r.Provider + "\x00" + r.AccountID
		as := by[key]
		if as == nil {
			as = &AccountSummary{Provider: r.Provider, AccountID: r.AccountID}
			by[key] = as
		}
		as.Invocations++
		if r.Status == "ok" {
			as.Successes++
		} else {
			as.Errors++
		}
		if r.Resumed {
			as.SessionReuses++
		}
		if r.Reported.Reported {
			as.ReportedCalls++
			as.Reported.Add(r.Reported)
		}
		as.Local.Add(r.Local)
		if r.Time.After(as.LastUsed) {
			as.LastUsed = r.Time
		}
	}
	out := make([]AccountSummary, 0, len(by))
	for _, as := range by {
		out = append(out, *as)
	}
	sort.Slice(out, func(i, j int) bool {
		if out[i].Provider != out[j].Provider {
			return out[i].Provider < out[j].Provider
		}
		return out[i].AccountID < out[j].AccountID
	})
	return out
}

// ProviderCacheSummary reports provider-managed prompt cache metrics for one
// provider, strictly preserving whether each metric was actually reported.
type ProviderCacheSummary struct {
	Provider           string `json:"provider"`
	Invocations        int    `json:"invocations"`
	ReportedCalls      int    `json:"reported_calls"`
	SessionReuses      int    `json:"session_reuses"`
	CacheReadTokens    int64  `json:"cache_read_tokens"`
	CacheReadReported  bool   `json:"cache_read_reported"`
	CacheWriteTokens   int64  `json:"cache_write_tokens"`
	CacheWriteReported bool   `json:"cache_write_reported"`
	ThinkingTokens     int64  `json:"thinking_tokens"`
	ThinkingReported   bool   `json:"thinking_reported"`
}

// EstimatedCacheSummary holds heuristic estimates kept separate from both
// provider-reported metrics and locally measured counts.
type EstimatedCacheSummary struct {
	EstimatedTokenReduction     int   `json:"estimated_token_reduction"`
	EstimatedRedundantContext   int   `json:"estimated_redundant_context_avoided"`
	EstimatedLocalBytesAvoided  int64 `json:"estimated_local_processing_bytes_avoided"`
	EstimatedStablePrefixTokens int   `json:"estimated_stable_prefix_tokens"`
}

// CacheReport separates local cache storage/measurements, provider-reported
// cache metrics, and heuristic estimates into independent sections.
type CacheReport struct {
	Since         time.Time                       `json:"since,omitempty"`
	LocalCache    cache.Snapshot                  `json:"local_cache"`
	LocalMeasured LocalMetrics                    `json:"local_measured"`
	ProviderCache map[string]ProviderCacheSummary `json:"provider_cache"`
	Estimated     EstimatedCacheSummary           `json:"estimated"`
}

// AggregateCache constructs a CacheReport keeping local cache metrics,
// provider-reported cache metrics, and estimates strictly separate.
func AggregateCache(recs []Record, localSnap cache.Snapshot, since time.Time) CacheReport {
	s := Aggregate(recs, since)
	prov := map[string]ProviderCacheSummary{
		"claude":      {Provider: "claude"},
		"antigravity": {Provider: "antigravity"},
	}
	for _, ps := range s.Providers {
		prov[ps.Provider] = ProviderCacheSummary{
			Provider:           ps.Provider,
			Invocations:        ps.Invocations,
			ReportedCalls:      ps.ReportedCalls,
			SessionReuses:      ps.Resumed,
			CacheReadTokens:    ps.Reported.CacheReadTokens,
			CacheReadReported:  ps.Reported.CacheReadReported,
			CacheWriteTokens:   ps.Reported.CacheWriteTokens,
			CacheWriteReported: ps.Reported.CacheWriteReported,
			ThinkingTokens:     ps.Reported.ThinkingTokens,
			ThinkingReported:   ps.Reported.ThinkingReported,
		}
	}
	e := s.Total.Estimated
	return CacheReport{
		Since:         since,
		LocalCache:    localSnap,
		LocalMeasured: s.Total.Local,
		ProviderCache: prov,
		Estimated: EstimatedCacheSummary{
			EstimatedTokenReduction:     e.EstimatedTokenReduction(),
			EstimatedRedundantContext:   e.DedupRemovedTokens,
			EstimatedLocalBytesAvoided:  localSnap.BytesReused,
			EstimatedStablePrefixTokens: e.StablePrefixTokens,
		},
	}
}

// ---- local verification outcomes & historical provider performance ---------

const outcomeVersion = 1

// Outcome records the local verification result of a completed implementation
// run. Kept in .rorch/outcomes.jsonl separate from metrics.jsonl so per-call
// invocation metrics remain strictly one line per provider call.
type Outcome struct {
	V           int       `json:"v"`
	Time        time.Time `json:"time"`
	RunID       string    `json:"run_id"`
	Provider    string    `json:"provider"`
	TaskType    string    `json:"task_type,omitempty"`
	Passed      bool      `json:"passed"`
	ChecksRan   int       `json:"checks_ran"`
	ChecksFail  int       `json:"checks_fail"`
	FixAttempts int       `json:"fix_attempts,omitempty"`
	DurationMS  int64     `json:"duration_ms,omitempty"`
}

// OutcomePath returns the local verification outcomes file of a project.
func OutcomePath(root string) string { return filepath.Join(store.Dir(root), "outcomes.jsonl") }

// AppendOutcome appends a verification outcome locally (0600).
func AppendOutcome(root string, o Outcome) error {
	mu.Lock()
	defer mu.Unlock()
	o.V = outcomeVersion
	if o.Time.IsZero() {
		o.Time = time.Now().UTC()
	}
	b, err := json.Marshal(o)
	if err != nil {
		return err
	}
	if err := os.MkdirAll(store.Dir(root), 0o700); err != nil {
		return err
	}
	f, err := os.OpenFile(OutcomePath(root), os.O_APPEND|os.O_CREATE|os.O_WRONLY, 0o600)
	if err != nil {
		return err
	}
	defer f.Close()
	_, err = f.Write(append(b, '\n'))
	return err
}

// LoadOutcomes reads local verification outcomes, skipping malformed lines.
func LoadOutcomes(root string) ([]Outcome, error) {
	f, err := os.Open(OutcomePath(root))
	if err != nil {
		if os.IsNotExist(err) {
			return nil, nil
		}
		return nil, err
	}
	defer f.Close()
	var out []Outcome
	sc := bufio.NewScanner(f)
	sc.Buffer(make([]byte, 32<<10), 2<<20)
	for sc.Scan() {
		var o Outcome
		if json.Unmarshal(sc.Bytes(), &o) != nil || o.V < 1 || o.V > outcomeVersion {
			continue
		}
		out = append(out, o)
	}
	return out, sc.Err()
}

// ProviderPerf aggregates strictly local, observed historical reliability and
// verification signals for one provider. Never fabricated and never sent
// anywhere.
type ProviderPerf struct {
	Provider            string `json:"provider"`
	Observations        int    `json:"observations"` // non-canceled invocations
	Successes           int    `json:"successes"`
	Errors              int    `json:"errors"`
	VerifiedRuns        int    `json:"verified_runs,omitempty"`
	VerificationPasses  int    `json:"verification_passes,omitempty"`
	VerificationFails   int    `json:"verification_fails,omitempty"`
	AvgDurationMS       int64  `json:"avg_duration_ms,omitempty"`
	RecentFailureStreak int    `json:"recent_failure_streak,omitempty"`
	LastErrorCategory   string `json:"last_error_category,omitempty"`
	TaskObservations    int    `json:"task_observations,omitempty"`
	TaskSuccesses       int    `json:"task_successes,omitempty"`
}

// AggregateProviderPerformance computes per-provider reliability statistics
// from local invocation records and verification outcomes after since.
// User-canceled invocations are excluded from observations. RecentFailureStreak
// counts consecutive errors at the end of a provider's recent window (within
// 24h of now) so stale historical outages do not persist indefinitely.
func AggregateProviderPerformance(recs []Record, outcomes []Outcome, since, now time.Time, taskType string) map[string]ProviderPerf {
	if now.IsZero() {
		now = time.Now().UTC()
	}
	type acc struct {
		perf        ProviderPerf
		okDurSum    int64
		okDurCount  int64
		nonCanceled []Record
	}
	by := map[string]*acc{}
	get := func(prov string) *acc {
		a := by[prov]
		if a == nil {
			a = &acc{perf: ProviderPerf{Provider: prov}}
			by[prov] = a
		}
		return a
	}
	for _, r := range recs {
		if r.Provider == "" || r.Status == "canceled" {
			continue
		}
		if !since.IsZero() && r.Time.Before(since) {
			continue
		}
		a := get(r.Provider)
		a.perf.Observations++
		if r.Status == "ok" {
			a.perf.Successes++
			if r.DurationMS > 0 {
				a.okDurSum += r.DurationMS
				a.okDurCount++
			}
		} else {
			a.perf.Errors++
		}
		if taskType != "" && r.TaskType == taskType {
			a.perf.TaskObservations++
			if r.Status == "ok" {
				a.perf.TaskSuccesses++
			}
		}
		a.nonCanceled = append(a.nonCanceled, r)
	}
	for _, o := range outcomes {
		if o.Provider == "" || o.ChecksRan <= 0 {
			continue
		}
		if !since.IsZero() && o.Time.Before(since) {
			continue
		}
		a := get(o.Provider)
		a.perf.VerifiedRuns++
		if o.Passed {
			a.perf.VerificationPasses++
		} else {
			a.perf.VerificationFails++
		}
	}
	recentCutoff := now.Add(-24 * time.Hour)
	out := make(map[string]ProviderPerf, len(by))
	for prov, a := range by {
		if a.okDurCount > 0 {
			a.perf.AvgDurationMS = a.okDurSum / a.okDurCount
		}
		// Compute trailing consecutive failure streak within the recent 24h window.
		sort.SliceStable(a.nonCanceled, func(i, j int) bool {
			return a.nonCanceled[i].Time.Before(a.nonCanceled[j].Time)
		})
		streak := 0
		lastErrCat := ""
		for i := len(a.nonCanceled) - 1; i >= 0; i-- {
			r := a.nonCanceled[i]
			if !r.Time.IsZero() && r.Time.Before(recentCutoff) {
				break
			}
			if r.Status == "ok" {
				break
			}
			streak++
			if lastErrCat == "" && r.ErrorCategory != "" {
				lastErrCat = r.ErrorCategory
			}
		}
		a.perf.RecentFailureStreak = streak
		a.perf.LastErrorCategory = lastErrCat
		out[prov] = a.perf
	}
	return out
}
