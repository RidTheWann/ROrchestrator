// Package quota is ROrchestrator's quota intelligence service.
//
// It normalizes plan-quota information that native provider CLIs expose
// through supported, machine-readable interfaces, caches it per account and
// marks it stale when it ages. It never estimates, extrapolates or converts
// token counts into subscription usage: a value that was not reported is
// unavailable, and is shown as such.
//
// Sources:
//
//   - Antigravity: `agy usage --json` (Antigravity CLI 1.5.22 and later;
//     not available with Gemini API key authentication). Quota pools are
//     kept as the CLI groups them.
//   - Claude Code: there is no stable command that reports plan usage. The
//     CLI does emit typed `rate_limit_event` messages in its stream-json
//     output when rate-limit state changes; ROrchestrator records those as
//     they arrive during real runs (no polling, no extra requests). Claude
//     Code's structured /usage control request is explicitly marked
//     experimental and unstable by Anthropic, so it is not used.
package quota

import (
	"context"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"sync"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/account"
	"github.com/RidTheWann/ROrchestrator/internal/fsutil"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/provider/antigravity"
)

// ClaudeUsageURL is Anthropic's official plan usage page.
const ClaudeUsageURL = "https://claude.ai/settings/usage"

// Sources of quota data.
const (
	SourceAgyUsage        = "agy usage --json"
	SourceClaudeRateLimit = "claude stream-json rate_limit_event"
)

// Limit types.
const (
	LimitSession = "session" // Claude five-hour window
	LimitWeekly  = "weekly"
	LimitModel   = "model-group" // Antigravity quota pool
	LimitOther   = "other"
)

// Snapshot is one normalized quota reading. Every optional measurement is a
// pointer: nil means the provider did not report it.
type Snapshot struct {
	Provider      string     `json:"provider"`
	AccountID     string     `json:"account_id"`
	ResourceGroup string     `json:"resource_group"`
	Models        []string   `json:"models,omitempty"`
	LimitType     string     `json:"limit_type"`
	Limit         *float64   `json:"limit,omitempty"`
	Remaining     *float64   `json:"remaining,omitempty"`
	RemainingPct  *float64   `json:"remaining_pct,omitempty"`
	UsedPct       *float64   `json:"used_pct,omitempty"`
	ResetAt       *time.Time `json:"reset_at,omitempty"`
	// Status is the provider's own verdict where it gives one
	// (allowed | allowed_warning | rejected).
	Status            string    `json:"status,omitempty"`
	RetrievedAt       time.Time `json:"retrieved_at"`
	Source            string    `json:"source"`
	Available         bool      `json:"available"`
	Stale             bool      `json:"stale"`
	UnavailableReason string    `json:"unavailable_reason,omitempty"`
}

// Used returns the used percentage when it is known (reported directly or
// as the complement of a reported remaining percentage).
func (s Snapshot) Used() (float64, bool) {
	if s.UsedPct != nil {
		return *s.UsedPct, true
	}
	if s.RemainingPct != nil {
		return 100 - *s.RemainingPct, true
	}
	return 0, false
}

// Exhausted reports whether verified data shows the limit reached.
func (s Snapshot) Exhausted() bool {
	if !s.Available || s.Stale {
		return false
	}
	if s.Status == "rejected" {
		return true
	}
	if s.RemainingPct != nil && *s.RemainingPct <= 0 {
		return true
	}
	if s.Remaining != nil && *s.Remaining <= 0 && s.RemainingPct == nil {
		return true
	}
	return s.UsedPct != nil && *s.UsedPct >= 100
}

// AccountQuota is the quota view of one account.
type AccountQuota struct {
	Provider  string     `json:"provider"`
	AccountID string     `json:"account_id"`
	Label     string     `json:"label"`
	PlanLabel string     `json:"plan_label,omitempty"`
	Auth      string     `json:"auth"`
	Snapshots []Snapshot `json:"snapshots"`
	// Available is false when no measurement is available for the account.
	Available         bool      `json:"available"`
	UnavailableReason string    `json:"unavailable_reason,omitempty"`
	LastRefresh       time.Time `json:"last_refresh,omitempty"`
	DashboardURL      string    `json:"dashboard_url,omitempty"`
	// Level summarizes the account's quota: AVAILABLE, LOW, EXHAUSTED,
	// UNKNOWN, UNSUPPORTED or STALE.
	Level string `json:"level"`
}

// Quota levels. They are derived only from values the native CLI reported.
const (
	LevelAvailable   = "AVAILABLE"
	LevelLow         = "LOW"
	LevelExhausted   = "EXHAUSTED"
	LevelUnknown     = "UNKNOWN"
	LevelUnsupported = "UNSUPPORTED"
	LevelStale       = "STALE"
)

// LowRemainingPct is the display threshold at or below which a reported
// remaining percentage is shown as LOW. It classifies reported values; it is
// never used as a quota value itself.
const LowRemainingPct = 20.0

// Level classifies one snapshot.
func (s Snapshot) Level() string {
	switch {
	case !s.Available:
		return LevelUnknown
	case s.Stale:
		return LevelStale
	case s.Exhausted():
		return LevelExhausted
	}
	if u, ok := s.Used(); ok {
		if 100-u <= LowRemainingPct {
			return LevelLow
		}
		return LevelAvailable
	}
	switch s.Status {
	case "allowed_warning":
		return LevelLow
	case "allowed":
		return LevelAvailable
	}
	return LevelUnknown
}

// ViewLevel summarizes an account: the most severe level among its fresh
// snapshots, STALE when every reading is stale, UNKNOWN without readings.
func ViewLevel(v AccountQuota) string {
	rank := map[string]int{LevelAvailable: 1, LevelLow: 2, LevelExhausted: 3}
	best, stale, known := "", false, false
	for _, s := range v.Snapshots {
		l := s.Level()
		switch l {
		case LevelStale:
			stale = true
		case LevelUnknown:
		default:
			known = true
			if rank[l] > rank[best] {
				best = l
			}
		}
	}
	switch {
	case known:
		return best
	case stale:
		return LevelStale
	}
	return LevelUnknown
}

// ---- cache ---------------------------------------------------------------

const (
	cacheSchema  = "rorch.quota"
	cacheVersion = 1
)

type cacheDoc struct {
	// Entries maps account.IdentityKey -> snapshots.
	Entries map[string][]Snapshot `json:"entries"`
}

// Cache stores snapshots under the user state directory (never in the
// project). It is safe for concurrent use.
type Cache struct {
	mu   sync.Mutex
	path string
	doc  cacheDoc
}

// OpenCache loads the cache at path (missing or unreadable = empty).
func OpenCache(path string) *Cache {
	c := &Cache{path: path, doc: cacheDoc{Entries: map[string][]Snapshot{}}}
	if path != "" {
		var d cacheDoc
		if _, err := fsutil.ReadVersionedJSON(path, cacheSchema, cacheVersion, &d); err == nil && d.Entries != nil {
			c.doc = d
		}
	}
	return c
}

// DefaultCachePath returns <state dir>/quota.json.
func DefaultCachePath(stateDir string) string { return filepath.Join(stateDir, "quota.json") }

func (c *Cache) save() error {
	if c.path == "" {
		return nil
	}
	if fi, err := os.Lstat(c.path); err == nil && fi.Mode()&os.ModeSymlink != 0 {
		return fmt.Errorf("refusing to write quota cache through symlink %s", c.path)
	}
	return fsutil.WriteVersionedJSON(c.path, cacheSchema, cacheVersion, c.doc)
}

// Get returns the cached snapshots of an identity with Stale set relative
// to maxAge (0 = never stale).
func (c *Cache) Get(key string, maxAge time.Duration, now time.Time) []Snapshot {
	c.mu.Lock()
	defer c.mu.Unlock()
	src := c.doc.Entries[key]
	out := make([]Snapshot, len(src))
	copy(out, src)
	for i := range out {
		out[i].Stale = maxAge > 0 && now.Sub(out[i].RetrievedAt) > maxAge
		// A window whose reset time has passed no longer describes the
		// current window.
		if out[i].ResetAt != nil && now.After(*out[i].ResetAt) {
			out[i].Stale = true
		}
	}
	return out
}

// Replace stores the full snapshot set of an identity.
func (c *Cache) Replace(key string, snaps []Snapshot) error {
	c.mu.Lock()
	defer c.mu.Unlock()
	c.doc.Entries[key] = snaps
	return c.save()
}

// Upsert replaces snapshots of the same resource group and keeps others.
func (c *Cache) Upsert(key string, s Snapshot) error {
	c.mu.Lock()
	defer c.mu.Unlock()
	list := c.doc.Entries[key]
	replaced := false
	for i := range list {
		if list[i].ResourceGroup == s.ResourceGroup {
			list[i], replaced = s, true
		}
	}
	if !replaced {
		list = append(list, s)
	}
	sort.SliceStable(list, func(i, j int) bool { return groupOrder(list[i].ResourceGroup) < groupOrder(list[j].ResourceGroup) })
	c.doc.Entries[key] = list
	return c.save()
}

func groupOrder(g string) int {
	switch g {
	case "five_hour":
		return 0
	case "seven_day":
		return 1
	}
	return 2
}

// ---- manager -------------------------------------------------------------

// Manager refreshes and serves quota data.
type Manager struct {
	Cache    *Cache
	Registry *account.Registry
	AgyPath  string
	// RefreshInterval: snapshots older than this are stale.
	RefreshInterval time.Duration
	Timeout         time.Duration
	Now             func() time.Time
}

func (m *Manager) now() time.Time {
	if m.Now != nil {
		return m.Now()
	}
	return time.Now()
}

// Target is an account (or the native login of a provider when Account is
// nil) whose quota is requested.
type Target struct {
	Provider string
	Account  *account.Account
}

func (t Target) key() string {
	id := ""
	if t.Account != nil {
		id = t.Account.ID
	}
	return account.IdentityKey(t.Provider, id)
}

// RecordRateLimit stores a rate-limit event that a native CLI emitted during
// a run of the given account.
func (m *Manager) RecordRateLimit(providerName, accountID string, info provider.RateLimitInfo) error {
	if m == nil || m.Cache == nil {
		return nil
	}
	s := Snapshot{Provider: providerName, AccountID: accountID, ResourceGroup: info.Window, LimitType: windowLimitType(info.Window),
		UsedPct: info.UsedPct, ResetAt: info.ResetAt, Status: info.Status, RetrievedAt: m.now().UTC(),
		Source: SourceClaudeRateLimit, Available: true}
	if s.ResourceGroup == "" {
		s.ResourceGroup = "current"
	}
	if info.UsedPct != nil {
		rem := 100 - *info.UsedPct
		if rem < 0 {
			rem = 0
		}
		s.RemainingPct = &rem
	}
	return m.Cache.Upsert(account.IdentityKey(providerName, accountID), s)
}

func windowLimitType(w string) string {
	switch {
	case w == "five_hour":
		return LimitSession
	case strings.HasPrefix(w, "seven_day"):
		return LimitWeekly
	}
	return LimitOther
}

// WindowLabel is a short human label for a quota group.
func WindowLabel(group string) string {
	switch group {
	case "five_hour":
		return "Session"
	case "seven_day":
		return "Weekly"
	case "seven_day_opus":
		return "Weekly Opus"
	case "seven_day_sonnet":
		return "Weekly Sonnet"
	case "seven_day_overage_included", "overage":
		return "Extra usage"
	case "current":
		return "Current limit"
	}
	return group
}

// Cached returns the cached quota of a target without running anything.
func (m *Manager) Cached(t Target) AccountQuota {
	aq := m.baseView(t)
	snaps := m.Cache.Get(t.key(), m.RefreshInterval, m.now())
	aq.Snapshots = snaps
	for _, s := range snaps {
		if s.Available {
			aq.Available = true
		}
		if s.RetrievedAt.After(aq.LastRefresh) {
			aq.LastRefresh = s.RetrievedAt
		}
	}
	if !aq.Available {
		aq.UnavailableReason = m.unavailableReason(t)
	}
	aq.Level = ViewLevel(aq)
	return aq
}

func (m *Manager) baseView(t Target) AccountQuota {
	aq := AccountQuota{Provider: t.Provider, Label: "native login", Auth: string(provider.AuthUnknown)}
	if t.Account != nil {
		aq.AccountID, aq.Label, aq.PlanLabel, aq.Auth = t.Account.ID, t.Account.Label(), t.Account.PlanLabel, string(t.Account.State())
	}
	if t.Provider == account.ProviderClaude {
		aq.DashboardURL = ClaudeUsageURL
	}
	return aq
}

func (m *Manager) unavailableReason(t Target) string {
	switch t.Provider {
	case account.ProviderClaude:
		return "not reported yet: Claude Code has no supported quota command; plan limits are recorded from the rate-limit events it emits during runs (see " + ClaudeUsageURL + ")"
	case account.ProviderAntigravity:
		return "not retrieved yet: refresh to run `agy usage --json`"
	}
	return "not available"
}

// Refresh updates the quota of targets concurrently (bounded, with
// timeouts). Only Antigravity is polled; Claude targets return their cached
// observations. It never blocks longer than the per-target timeout.
func (m *Manager) Refresh(ctx context.Context, targets []Target) []AccountQuota {
	out := make([]AccountQuota, len(targets))
	var wg sync.WaitGroup
	for i, t := range targets {
		i, t := i, t
		wg.Add(1)
		go func() {
			defer wg.Done()
			out[i] = m.refreshOne(ctx, t)
		}()
	}
	wg.Wait()
	return out
}

func (m *Manager) refreshOne(ctx context.Context, t Target) AccountQuota {
	if t.Provider != account.ProviderAntigravity {
		return m.Cached(t)
	}
	timeout := m.Timeout
	if timeout <= 0 {
		timeout = 20 * time.Second
	}
	ctx, cancel := context.WithTimeout(ctx, timeout)
	defer cancel()
	ad := antigravity.New(m.AgyPath)
	inst, err := ad.Detect(ctx)
	if err != nil {
		return m.withError(t, err)
	}
	if ok, reason := antigravity.UsageSupport(inst, ""); !ok && reason != "unknown" {
		return m.withError(t, fmt.Errorf("%w: %s", provider.ErrUnsupported, reason))
	}
	rep, err := ad.Usage(ctx)
	if err != nil {
		return m.withError(t, err)
	}
	now := m.now().UTC()
	accID := ""
	if t.Account != nil {
		accID = t.Account.ID
	}
	var snaps []Snapshot
	for _, g := range rep.Groups {
		s := Snapshot{Provider: t.Provider, AccountID: accID, ResourceGroup: g.Name, Models: g.Models, LimitType: LimitModel,
			Limit: g.Limit, Remaining: g.Remaining, RemainingPct: g.RemainingPct, UsedPct: g.UsedPct, ResetAt: g.ResetAt,
			RetrievedAt: now, Source: SourceAgyUsage, Available: g.Recognized}
		snaps = append(snaps, s)
	}
	_ = m.Cache.Replace(t.key(), snaps)
	return m.Cached(t)
}

// withError returns the cached view annotated with why refresh failed.
func (m *Manager) withError(t Target, err error) AccountQuota {
	aq := m.Cached(t)
	reason := err.Error()
	switch {
	case errors.Is(err, antigravity.ErrUsageAPIKey):
		reason = "`agy usage` is not available with Gemini API key authentication"
	case errors.Is(err, provider.ErrNotInstalled):
		reason = "Antigravity CLI not installed"
	case errors.Is(err, provider.ErrAuth):
		reason = "Antigravity CLI is not signed in"
	}
	if aq.Available {
		aq.UnavailableReason = "refresh failed (" + reason + "); showing the last successful reading"
	} else {
		aq.UnavailableReason = reason
		if errors.Is(err, provider.ErrUnsupported) {
			aq.Level = LevelUnsupported
		}
	}
	return aq
}

// State reports the verified quota state of an account for selection.
func (m *Manager) State(providerName, accountID string) account.QuotaState {
	if m == nil || m.Cache == nil {
		return account.QuotaUnknown
	}
	snaps := m.Cache.Get(account.IdentityKey(providerName, accountID), m.RefreshInterval, m.now())
	known := false
	for _, s := range snaps {
		if s.Exhausted() {
			return account.QuotaExhausted
		}
		if s.Available && !s.Stale {
			if _, ok := s.Used(); ok {
				known = true
			}
		}
	}
	if known {
		return account.QuotaAvailable
	}
	return account.QuotaUnknown
}

// Targets lists the quota targets for the registry, optionally filtered by
// provider. When a provider has no registered accounts, its native login is
// included so quota can still be shown.
func Targets(reg *account.Registry, providerFilter string, all bool) []Target {
	var out []Target
	for _, p := range []string{account.ProviderClaude, account.ProviderAntigravity} {
		if providerFilter != "" && p != providerFilter {
			continue
		}
		var accs []*account.Account
		if reg != nil {
			accs = reg.ForProvider(p)
		}
		if len(accs) == 0 {
			out = append(out, Target{Provider: p})
			continue
		}
		for _, a := range accs {
			if !all && !a.Enabled {
				continue
			}
			out = append(out, Target{Provider: p, Account: a})
		}
	}
	return out
}
