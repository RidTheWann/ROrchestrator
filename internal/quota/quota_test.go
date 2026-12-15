package quota

import (
	"context"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/account"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/provider/providertest"
	"github.com/RidTheWann/ROrchestrator/internal/ui"
)

func TestMain(m *testing.M) {
	providertest.Run()
	os.Exit(m.Run())
}

func f(v float64) *float64 { return &v }

func TestSnapshotUsedAndExhausted(t *testing.T) {
	s := Snapshot{Available: true, RemainingPct: f(30)}
	if u, ok := s.Used(); !ok || u != 70 {
		t.Fatalf("used %v %v", u, ok)
	}
	if (Snapshot{Available: true}).Exhausted() {
		t.Fatal("unknown quota must not count as exhausted")
	}
	if _, ok := (Snapshot{Available: true}).Used(); ok {
		t.Fatal("unknown quota must not report a used value")
	}
	if !(Snapshot{Available: true, Status: "rejected"}).Exhausted() {
		t.Fatal("rejected must be exhausted")
	}
	if !(Snapshot{Available: true, UsedPct: f(100)}).Exhausted() {
		t.Fatal("100% used must be exhausted")
	}
	if (Snapshot{Available: true, UsedPct: f(100), Stale: true}).Exhausted() {
		t.Fatal("stale data must not mark an account exhausted")
	}
}

func TestCachePersistenceStaleAndResetPassed(t *testing.T) {
	path := filepath.Join(t.TempDir(), "quota.json")
	now := time.Date(2030, 1, 1, 0, 0, 0, 0, time.UTC)
	reset := now.Add(time.Hour)
	c := OpenCache(path)
	if err := c.Upsert("claude/a", Snapshot{ResourceGroup: "seven_day", RetrievedAt: now, Available: true, UsedPct: f(10)}); err != nil {
		t.Fatal(err)
	}
	if err := c.Upsert("claude/a", Snapshot{ResourceGroup: "five_hour", RetrievedAt: now, Available: true, UsedPct: f(40), ResetAt: &reset}); err != nil {
		t.Fatal(err)
	}
	c2 := OpenCache(path)
	got := c2.Get("claude/a", 5*time.Minute, now.Add(time.Minute))
	if len(got) != 2 || got[0].ResourceGroup != "five_hour" || got[0].Stale || got[1].Stale {
		t.Fatalf("reloaded %+v", got)
	}
	got = c2.Get("claude/a", 5*time.Minute, now.Add(10*time.Minute))
	if !got[0].Stale || !got[1].Stale {
		t.Fatal("old snapshots must be stale")
	}
	got = c2.Get("claude/a", 0, now.Add(2*time.Hour))
	if !got[0].Stale || got[1].Stale {
		t.Fatalf("passed reset must mark only that window stale: %+v", got)
	}
	if fi, err := os.Stat(path); err != nil || fi.Mode().Perm()&0o077 != 0 && os.PathSeparator == '/' {
		t.Logf("cache mode %v", fi.Mode())
	}
}

func TestCacheRefusesSymlink(t *testing.T) {
	dir := t.TempDir()
	target := filepath.Join(dir, "elsewhere.json")
	os.WriteFile(target, []byte("{}"), 0o600)
	link := filepath.Join(dir, "quota.json")
	if err := os.Symlink(target, link); err != nil {
		t.Skip("symlinks unavailable")
	}
	c := OpenCache(link)
	if err := c.Replace("x", nil); err == nil {
		t.Fatal("wrote through a symlink")
	}
}

func TestRecordRateLimitAndState(t *testing.T) {
	now := time.Date(2030, 1, 1, 0, 0, 0, 0, time.UTC)
	m := &Manager{Cache: OpenCache(""), RefreshInterval: time.Hour, Now: func() time.Time { return now }}
	if m.State("claude", "a") != account.QuotaUnknown {
		t.Fatal("empty cache must be unknown")
	}
	if err := m.RecordRateLimit("claude", "a", provider.RateLimitInfo{Status: "allowed", Window: "five_hour", UsedPct: f(42)}); err != nil {
		t.Fatal(err)
	}
	if m.State("claude", "a") != account.QuotaAvailable {
		t.Fatal("known quota must be available")
	}
	m.RecordRateLimit("claude", "a", provider.RateLimitInfo{Status: "rejected", Window: "seven_day"})
	if m.State("claude", "a") != account.QuotaExhausted {
		t.Fatal("rejected window must be exhausted")
	}
	if m.State("claude", "b") != account.QuotaUnknown {
		t.Fatal("quota leaked across accounts")
	}
	// Unknown utilization stays unknown: no RemainingPct invented.
	m.RecordRateLimit("claude", "c", provider.RateLimitInfo{Status: "allowed", Window: "five_hour"})
	snaps := m.Cache.Get("claude/c", 0, now)
	if len(snaps) != 1 || snaps[0].RemainingPct != nil || snaps[0].UsedPct != nil {
		t.Fatalf("invented a value: %+v", snaps)
	}
}

func TestCachedViewsAndStatusSegment(t *testing.T) {
	now := time.Date(2030, 1, 1, 0, 0, 0, 0, time.UTC)
	m := &Manager{Cache: OpenCache(""), Now: func() time.Time { return now }}
	claude := &account.Account{ID: "claude-max-1", Provider: "claude", Isolation: account.IsolationConfigDir, Enabled: true}
	v := m.Cached(Target{Provider: "claude", Account: claude})
	if v.Available || !strings.Contains(v.UnavailableReason, ClaudeUsageURL) || v.DashboardURL != ClaudeUsageURL {
		t.Fatalf("claude unknown view %+v", v)
	}
	if seg := StatusSegment(v); seg != "Quota: N/A" {
		t.Fatalf("unknown quota segment %q", seg)
	}
	m.RecordRateLimit("claude", "claude-max-1", provider.RateLimitInfo{Window: "five_hour", UsedPct: f(42)})
	if seg := StatusSegment(m.Cached(Target{Provider: "claude", Account: claude})); seg != "Session: 42%" {
		t.Fatalf("segment %q", seg)
	}
	v = m.Cached(Target{Provider: "antigravity"})
	if v.Available || v.Level != LevelUnknown {
		t.Fatalf("unchecked antigravity view %+v", v)
	}
}

func TestRefreshAntigravityWithFakeCLI(t *testing.T) {
	_, ap := providertest.Install(t)
	t.Setenv("FAKE_AGY_VERSION", "1.5.22")
	provider.ResetCache()
	native := &account.Account{ID: "default", Provider: "antigravity", Isolation: account.IsolationNative, Enabled: true}
	rec := filepath.Join(t.TempDir(), "rec.jsonl")
	t.Setenv("FAKE_RECORD", rec)
	m := &Manager{Cache: OpenCache(""), AgyPath: ap, Timeout: 10 * time.Second}
	views := m.Refresh(context.Background(), []Target{{Provider: "antigravity", Account: native}})
	if !views[0].Available || len(views[0].Snapshots) != 2 || *views[0].Snapshots[0].RemainingPct != 25 || views[0].Level != LevelAvailable {
		t.Fatalf("native view %+v", views[0])
	}
	usageCalls := 0
	for _, r := range providertest.ReadRecords(t, rec) {
		if len(r.Args) > 0 && r.Args[0] == "usage" {
			usageCalls++
		}
		if len(r.Args) > 0 && r.Args[0] == "logout" {
			t.Fatal("quota refresh ran agy logout")
		}
	}
	if usageCalls != 1 {
		t.Fatalf("expected one agy usage call, got %d", usageCalls)
	}

	t.Setenv("FAKE_AGY_VERSION", "1.5.9")
	provider.ResetCache()
	m2 := &Manager{Cache: OpenCache(""), AgyPath: ap, Timeout: 10 * time.Second}
	v := m2.Refresh(context.Background(), []Target{{Provider: "antigravity", Account: native}})[0]
	if v.Available || !strings.Contains(v.UnavailableReason, "1.5.22") || v.Level != LevelUnsupported {
		t.Fatalf("old agy must explain the version requirement: %+v", v)
	}

	t.Setenv("FAKE_AGY_VERSION", "1.5.22")
	t.Setenv("FAKE_SCENARIO", "usage_api_key")
	provider.ResetCache()
	m3 := &Manager{Cache: OpenCache(""), AgyPath: ap, Timeout: 10 * time.Second}
	v = m3.Refresh(context.Background(), []Target{{Provider: "antigravity", Account: native}})[0]
	if v.Available || !strings.Contains(v.UnavailableReason, "API key") || v.Level != LevelUnsupported {
		t.Fatalf("api-key auth must be explained: %+v", v)
	}
}

func TestDashboardNeverShowsUnknownAsZero(t *testing.T) {
	p := ui.New(&strings.Builder{}, "never")
	now := time.Date(2030, 1, 1, 0, 0, 0, 0, time.UTC)
	views := []AccountQuota{
		{Provider: "claude", AccountID: "claude-max-1", Label: "claude-max-1", PlanLabel: "Max", Auth: "ok", UnavailableReason: "not reported yet", DashboardURL: ClaudeUsageURL},
		{Provider: "antigravity", AccountID: "agy-pro-1", Label: "agy-pro-1", Auth: "ok", Available: true, LastRefresh: now,
			Snapshots: []Snapshot{{ResourceGroup: "Gemini Pro", Source: SourceAgyUsage, Available: true, RemainingPct: f(25), RetrievedAt: now}}},
	}
	out := strings.Join(Dashboard(p, views, 80, now, ""), "\n")
	for _, want := range []string{"claude-max-1", "N/A", ClaudeUsageURL, "Gemini Pro", "75% used", "25% left"} {
		if !strings.Contains(out, want) {
			t.Errorf("dashboard missing %q:\n%s", want, out)
		}
	}
	if strings.Contains(out, "0% used") && !strings.Contains(out, "100% used") {
		t.Errorf("unknown quota rendered as zero:\n%s", out)
	}
}

func refreshWith(t *testing.T, env map[string]string, timeout time.Duration) AccountQuota {
	t.Helper()
	_, ap := providertest.Install(t)
	t.Setenv("FAKE_AGY_VERSION", "1.5.22")
	for k, v := range env {
		t.Setenv(k, v)
	}
	provider.ResetCache()
	m := &Manager{Cache: OpenCache(""), AgyPath: ap, Timeout: timeout}
	return m.Refresh(context.Background(), []Target{{Provider: "antigravity"}})[0]
}

func TestAntigravityQuotaLevels(t *testing.T) {
	v := refreshWith(t, map[string]string{"FAKE_AGY_USAGE": `{"quotas":[{"modelGroup":"Gemini Pro","remainingFraction":0,"resetTime":"2099-01-01T00:00:00Z"}]}`}, 10*time.Second)
	if v.Level != LevelExhausted {
		t.Fatalf("exhausted: %+v", v)
	}
	v = refreshWith(t, map[string]string{"FAKE_AGY_USAGE": `{"quotas":[{"modelGroup":"Gemini Pro","remainingFraction":0.1}]}`}, 10*time.Second)
	if v.Level != LevelLow {
		t.Fatalf("low: %+v", v)
	}
	v = refreshWith(t, map[string]string{"FAKE_AGY_USAGE": `{"something":"else"}`}, 10*time.Second)
	if v.Available || v.Level != LevelUnknown || !strings.Contains(v.UnavailableReason, "recognizes") {
		t.Fatalf("changed JSON must not produce quota: %+v", v)
	}
	v = refreshWith(t, map[string]string{"FAKE_AGY_USAGE": `not json`}, 10*time.Second)
	if v.Available || v.Level != LevelUnknown {
		t.Fatalf("invalid JSON: %+v", v)
	}
	v = refreshWith(t, map[string]string{"FAKE_SCENARIO": "usage_unknown_command"}, 10*time.Second)
	if v.Level != LevelUnsupported {
		t.Fatalf("unknown command: %+v", v)
	}
	start := time.Now()
	v = refreshWith(t, map[string]string{"FAKE_SCENARIO": "usage_slow"}, 300*time.Millisecond)
	if v.Available || time.Since(start) > 5*time.Second {
		t.Fatalf("timeout not enforced: %+v after %v", v, time.Since(start))
	}
}

func TestStaleLevel(t *testing.T) {
	now := time.Date(2030, 1, 1, 0, 0, 0, 0, time.UTC)
	m := &Manager{Cache: OpenCache(""), RefreshInterval: time.Minute, Now: func() time.Time { return now }}
	m.Cache.Replace("antigravity", []Snapshot{{ResourceGroup: "g", Available: true, RemainingPct: f(50), RetrievedAt: now.Add(-time.Hour), Source: SourceAgyUsage}})
	if v := m.Cached(Target{Provider: "antigravity"}); v.Level != LevelStale {
		t.Fatalf("stale: %+v", v)
	}
}
