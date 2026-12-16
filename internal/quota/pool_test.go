package quota

import (
	"context"
	"fmt"
	"path/filepath"
	"sync"
	"testing"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/account"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
)

func TestLevelStatusBeforePercentage(t *testing.T) {
	for _, c := range []struct {
		name string
		s    Snapshot
		want string
	}{
		{"warning with low usage", Snapshot{Available: true, Status: "allowed_warning", UsedPct: f(30)}, LevelLow},
		{"warning without usage", Snapshot{Available: true, Status: "allowed_warning"}, LevelLow},
		{"allowed without usage", Snapshot{Available: true, Status: "allowed"}, LevelAvailable},
		{"allowed but high usage", Snapshot{Available: true, Status: "allowed", UsedPct: f(85)}, LevelLow},
		{"rejected", Snapshot{Available: true, Status: "rejected", UsedPct: f(10)}, LevelExhausted},
		{"no verdict", Snapshot{Available: true}, LevelUnknown},
	} {
		if got := c.s.Level(); got != c.want {
			t.Errorf("%s: Level() = %s, want %s", c.name, got, c.want)
		}
	}
}

func TestModelFamilyCoverage(t *testing.T) {
	opus := Snapshot{ResourceGroup: "seven_day_opus", Available: true}
	for _, c := range []struct {
		snap  Snapshot
		model string
		want  bool
	}{
		{opus, "opus", true},
		{opus, "Opus", true},
		{opus, "opus[1m]", true},
		{opus, "claude-opus-4-1-20250805", true},
		{opus, "sonnet", false},
		{opus, "claude-sonnet-4-5", false},
		{opus, "", false},
		{Snapshot{ResourceGroup: "seven_day_sonnet"}, "claude-sonnet-4-5", true},
		{Snapshot{ResourceGroup: "seven_day"}, "opus", false},
		{Snapshot{ResourceGroup: "five_hour"}, "sonnet", false},
		{Snapshot{ResourceGroup: "Gemini Pro", Models: []string{"gemini-3-pro"}}, "gemini-3-pro", true},
		{Snapshot{ResourceGroup: "Gemini Pro", Models: []string{"gemini-3-pro"}}, "gemini-3-flash", false},
	} {
		if got := Covers(c.snap, c.model); got != c.want {
			t.Errorf("Covers(%s, %q) = %v, want %v", c.snap.ResourceGroup, c.model, got, c.want)
		}
	}
	if GroupFamily("seven_day_overage_included") != "" || GroupFamily("opus") != "" {
		t.Fatal("a non-family group was read as a family window")
	}
}

func TestSummarizeModelPools(t *testing.T) {
	ok := Snapshot{ResourceGroup: "five_hour", LimitType: LimitSession, Available: true, Status: "allowed", UsedPct: f(10)}
	opusOut := Snapshot{ResourceGroup: "seven_day_opus", LimitType: LimitWeekly, Available: true, Status: "rejected"}
	weekOut := Snapshot{ResourceGroup: "seven_day", LimitType: LimitWeekly, Available: true, Status: "rejected"}
	pool := func(name string, rem float64) Snapshot {
		return Snapshot{ResourceGroup: name, LimitType: LimitModel, Available: true, RemainingPct: f(rem)}
	}
	for _, c := range []struct {
		name  string
		snaps []Snapshot
		want  string
	}{
		{"opus window only", []Snapshot{opusOut}, LevelAvailable},
		{"opus window with session", []Snapshot{ok, opusOut}, LevelAvailable},
		{"opus window with low session", []Snapshot{{ResourceGroup: "five_hour", Available: true, Status: "allowed_warning"}, opusOut}, LevelLow},
		{"weekly window", []Snapshot{ok, opusOut, weekOut}, LevelExhausted},
		{"one listed pool exhausted", []Snapshot{pool("flash", 0), pool("pro", 50)}, LevelLow},
		{"every listed pool exhausted", []Snapshot{pool("flash", 0), pool("pro", 0)}, LevelExhausted},
		{"fresh", []Snapshot{ok}, LevelAvailable},
		{"nothing", nil, LevelUnknown},
	} {
		if got := Summarize(c.snaps).Level; got != c.want {
			t.Errorf("%s: Summarize = %s, want %s", c.name, got, c.want)
		}
	}
}

// Account selection agrees with provider routing: an exhausted Opus window
// does not take the account out of rotation; an exhausted session window does.
func TestStateModelPoolOnlyExhaustion(t *testing.T) {
	now := time.Date(2030, 1, 1, 0, 0, 0, 0, time.UTC)
	m := &Manager{Cache: OpenCache(""), RefreshInterval: time.Hour, Now: func() time.Time { return now }}
	m.RecordRateLimit("claude", "a", provider.RateLimitInfo{Status: "allowed", Window: "five_hour", UsedPct: f(20)})
	m.RecordRateLimit("claude", "a", provider.RateLimitInfo{Status: "rejected", Window: "seven_day_opus"})
	if got := m.State("claude", "a"); got != account.QuotaAvailable {
		t.Fatalf("opus exhausted only: State = %v, want available", got)
	}
	// Status "allowed" alone (no percentage) is verified availability.
	m.RecordRateLimit("claude", "b", provider.RateLimitInfo{Status: "allowed", Window: "five_hour"})
	if got := m.State("claude", "b"); got != account.QuotaAvailable {
		t.Fatalf("allowed status: State = %v, want available", got)
	}
	m.RecordRateLimit("claude", "a", provider.RateLimitInfo{Status: "rejected", Window: "five_hour"})
	if got := m.State("claude", "a"); got != account.QuotaExhausted {
		t.Fatalf("session window exhausted: State = %v, want exhausted", got)
	}
}

func TestManagerWithoutCache(t *testing.T) {
	m := &Manager{}
	v := m.Cached(Target{Provider: "claude"})
	if v.Available || v.Level != LevelUnknown {
		t.Fatalf("nil cache view = %+v", v)
	}
	if out := m.Refresh(context.Background(), []Target{{Provider: "claude"}}); len(out) != 1 {
		t.Fatalf("refresh = %+v", out)
	}
	if m.State("claude", "") != account.QuotaUnknown {
		t.Fatal("nil cache state must be unknown")
	}
	if err := m.RecordRateLimit("claude", "", provider.RateLimitInfo{Window: "five_hour"}); err != nil {
		t.Fatal(err)
	}
}

func TestCacheCopiesAreDeep(t *testing.T) {
	c := OpenCache("")
	reset := time.Date(2030, 1, 1, 5, 0, 0, 0, time.UTC)
	in := []Snapshot{{ResourceGroup: "pro", Models: []string{"gemini-3-pro"}, RemainingPct: f(50), ResetAt: &reset, Available: true}}
	if err := c.Replace("k", in); err != nil {
		t.Fatal(err)
	}
	// The caller's slice is not shared with the cache...
	*in[0].RemainingPct, in[0].Models[0] = 1, "changed"
	got := c.Get("k", 0, time.Time{})
	if *got[0].RemainingPct != 50 || got[0].Models[0] != "gemini-3-pro" {
		t.Fatalf("Replace kept the caller's memory: %+v", got[0])
	}
	// ...nor is a returned copy.
	*got[0].RemainingPct, got[0].Models[0] = 2, "changed"
	*got[0].ResetAt = time.Time{}
	again := c.Get("k", 0, time.Time{})
	if *again[0].RemainingPct != 50 || again[0].Models[0] != "gemini-3-pro" || !again[0].ResetAt.Equal(reset) {
		t.Fatalf("Get returned shared memory: %+v", again[0])
	}
}

// Two processes (two Cache values on one file) keep each other's writes.
func TestCacheCrossProcessWritesMerge(t *testing.T) {
	path := filepath.Join(t.TempDir(), "quota.json")
	a, b := OpenCache(path), OpenCache(path)
	if err := a.Upsert("claude/a", Snapshot{ResourceGroup: "five_hour", Available: true}); err != nil {
		t.Fatal(err)
	}
	if err := b.Upsert("claude/b", Snapshot{ResourceGroup: "five_hour", Available: true}); err != nil {
		t.Fatal(err)
	}
	if err := a.Upsert("claude/a", Snapshot{ResourceGroup: "seven_day", Available: true}); err != nil {
		t.Fatal(err)
	}
	r := OpenCache(path)
	if len(r.Get("claude/a", 0, time.Time{})) != 2 || len(r.Get("claude/b", 0, time.Time{})) != 1 {
		t.Fatalf("a write was lost: a=%+v b=%+v", r.Get("claude/a", 0, time.Time{}), r.Get("claude/b", 0, time.Time{}))
	}
}

func TestCacheConcurrentUse(t *testing.T) {
	path := filepath.Join(t.TempDir(), "quota.json")
	caches := []*Cache{OpenCache(path), OpenCache(path)}
	var wg sync.WaitGroup
	for i := 0; i < 8; i++ {
		wg.Add(1)
		go func(i int) {
			defer wg.Done()
			c := caches[i%2]
			key := fmt.Sprintf("claude/%d", i)
			if err := c.Upsert(key, Snapshot{ResourceGroup: "five_hour", UsedPct: f(float64(i)), Available: true}); err != nil {
				t.Error(err)
			}
			for _, s := range c.Get(key, time.Hour, time.Now()) {
				*s.UsedPct = -1
			}
		}(i)
	}
	wg.Wait()
	r := OpenCache(path)
	for i := 0; i < 8; i++ {
		got := r.Get(fmt.Sprintf("claude/%d", i), 0, time.Time{})
		if len(got) != 1 || *got[0].UsedPct != float64(i) {
			t.Fatalf("entry %d = %+v", i, got)
		}
	}
}
