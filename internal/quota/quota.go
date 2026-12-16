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

// Level classifies one snapshot. The provider's own verdict comes first:
// a warning means LOW even when the reported percentage looks comfortable.
func (s Snapshot) Level() string {
	switch {
	case !s.Available:
		return LevelUnknown
	case s.Stale:
		return LevelStale
	case s.Exhausted():
		return LevelExhausted
	case s.Status == "allowed_warning":
		return LevelLow
	}
	if u, ok := s.Used(); ok {
		if 100-u <= LowRemainingPct {
			return LevelLow
		}
		return LevelAvailable
	}
	if s.Status == "allowed" {
		return LevelAvailable
	}
	return LevelUnknown
}

// modelFamilies are the model families a per-family quota window names
// (Claude's seven_day_opus and seven_day_sonnet).
var modelFamilies = map[string]bool{"opus": true, "sonnet": true, "haiku": true}

// GroupFamily returns the model family a quota group is limited to
// ("seven_day_opus" → "opus"), or "" when the group limits every model.
func GroupFamily(group string) string {
	parts := strings.Split(strings.ToLower(group), "_")
	if f := parts[len(parts)-1]; len(parts) > 1 && modelFamilies[f] {
		return f
	}
	return ""
}

// ModelFamily returns the family of a model alias or identifier ("opus",
// "opus[1m]" and "claude-opus-4-1-20250805" → "opus"), or "" when it names
// none.
func ModelFamily(model string) string {
	for _, t := range strings.FieldsFunc(strings.ToLower(model), func(r rune) bool {
		return !(r >= 'a' && r <= 'z' || r >= '0' && r <= '9')
	}) {
		if modelFamilies[t] {
			return t
		}
	}
	return ""
}

// IsModelPool reports whether s limits only some models (an Antigravity
// quota pool or a per-family window such as seven_day_opus) rather than
// every request of the account.
func IsModelPool(s Snapshot) bool {
	return s.LimitType == LimitModel || GroupFamily(s.ResourceGroup) != ""
}

// Covers reports whether the limit of s applies to model: a model the pool
// lists, the group itself, or a model of the family a per-family window
// limits.
func Covers(s Snapshot, model string) bool {
	if model == "" {
		return false
	}
	for _, m := range s.Models {
		if strings.EqualFold(m, model) {
			return true
		}
	}
	if strings.EqualFold(s.ResourceGroup, model) {
		return true
	}
	f := GroupFamily(s.ResourceGroup)
	return f != "" && ModelFamily(model) == f
}

// Summary is the account-level quota state derived from its snapshots.
type Summary struct {
	// Level is LevelAvailable, LevelLow, LevelExhausted, LevelStale or
	// LevelUnknown.
	Level  string
	Reason string
}

// Summarize derives the account-level state from fresh snapshots.
//
//   - An exhausted account-wide window (five_hour, seven_day) makes the
//     account EXHAUSTED; a low one makes it LOW.
//   - Listed model pools (Antigravity) make it EXHAUSTED only when every
//     fresh pool is exhausted, and LOW while some are exhausted or low, so
//     model routing can move to a pool that still has quota.
//   - A per-family window (Claude's seven_day_opus) limits only the models
//     of that family and never lowers the account: model routing moves
//     those tasks to another family (Opus exhausted → Sonnet). Its
//     exhaustion is named in the reason.
func Summarize(snaps []Snapshot) Summary {
	var freshListed, exhaustedListed, lowListed int
	var freshGlobal, exhaustedGlobal, lowGlobal int
	var freshFamily, stale int
	var exhaustedGroups, exhaustedFamilies []string
	for _, s := range snaps {
		lvl := s.Level()
		switch lvl {
		case LevelStale:
			stale++
			continue
		case LevelAvailable, LevelLow, LevelExhausted:
		default:
			continue
		}
		switch {
		case s.LimitType == LimitModel:
			freshListed++
			switch lvl {
			case LevelExhausted:
				exhaustedListed++
				exhaustedGroups = append(exhaustedGroups, s.ResourceGroup)
			case LevelLow:
				lowListed++
			}
		case GroupFamily(s.ResourceGroup) != "":
			freshFamily++
			if lvl == LevelExhausted {
				exhaustedFamilies = append(exhaustedFamilies, s.ResourceGroup)
			}
		default:
			freshGlobal++
			switch lvl {
			case LevelExhausted:
				exhaustedGlobal++
				exhaustedGroups = append(exhaustedGroups, s.ResourceGroup)
			case LevelLow:
				lowGlobal++
			}
		}
	}
	groups := strings.Join(exhaustedGroups, ", ")
	note := ""
	if len(exhaustedFamilies) > 0 {
		note = fmt.Sprintf("%s exhausted; other models available", strings.Join(exhaustedFamilies, ", "))
	}
	join := func(reason string) string {
		if note == "" {
			return reason
		}
		return reason + "; " + note
	}
	switch {
	case exhaustedGlobal > 0:
		return Summary{LevelExhausted, "window exhausted: " + groups}
	case freshListed > 0 && exhaustedListed == freshListed:
		return Summary{LevelExhausted, "all reported pools exhausted: " + groups}
	case exhaustedListed > 0:
		return Summary{LevelLow, join(fmt.Sprintf("some pools exhausted (%s); other pools available", groups))}
	case lowGlobal > 0 || lowListed > 0:
		return Summary{LevelLow, join("reported remaining quota is low")}
	case freshGlobal > 0 || freshListed > 0 || freshFamily > 0:
		return Summary{LevelAvailable, note}
	case stale > 0:
		return Summary{Level: LevelStale}
	}
	return Summary{Level: LevelUnknown}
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
// project). It is safe for concurrent use, and its writes re-read the file
// under a cross-process lock so concurrent ROrchestrator processes do not
// overwrite each other's readings.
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

// Lock timing of cache writes: a write waits this long for another process
// and takes over a lock file abandoned for longer than lockStale.
const (
	lockWait  = 3 * time.Second
	lockStale = 30 * time.Second
)

// update applies fn to the snapshots of key and saves the cache. With a
// path it holds the file's cross-process lock and starts from the file's
// current contents, so writes of other processes are kept.
func (c *Cache) update(key string, fn func([]Snapshot) []Snapshot) error {
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.path != "" {
		if fi, err := os.Lstat(c.path); err == nil && fi.Mode()&os.ModeSymlink != 0 {
			return fmt.Errorf("refusing to write quota cache through symlink %s", c.path)
		}
		if err := os.MkdirAll(filepath.Dir(c.path), 0o700); err != nil {
			return err
		}
		unlock, err := fsutil.Lock(context.Background(), c.path+".lock", lockWait, lockStale)
		if err != nil {
			// Keep the reading for this process; the file stays as it is.
			c.doc.Entries[key] = fn(c.doc.Entries[key])
			return err
		}
		defer unlock()
		var d cacheDoc
		if _, err := fsutil.ReadVersionedJSON(c.path, cacheSchema, cacheVersion, &d); err == nil && d.Entries != nil {
			c.doc = d
		}
	}
	c.doc.Entries[key] = fn(c.doc.Entries[key])
	return c.save()
}

// clone returns a deep copy of s (its slice and pointers are not shared).
func (s Snapshot) clone() Snapshot {
	out := s
	if s.Models != nil {
		out.Models = append([]string(nil), s.Models...)
	}
	cp := func(p *float64) *float64 {
		if p == nil {
			return nil
		}
		v := *p
		return &v
	}
	out.Limit, out.Remaining, out.RemainingPct, out.UsedPct = cp(s.Limit), cp(s.Remaining), cp(s.RemainingPct), cp(s.UsedPct)
	if s.ResetAt != nil {
		t := *s.ResetAt
		out.ResetAt = &t
	}
	return out
}

func cloneAll(src []Snapshot) []Snapshot {
	if src == nil {
		return nil
	}
	out := make([]Snapshot, len(src))
	for i, s := range src {
		out[i] = s.clone()
	}
	return out
}

// Get returns the cached snapshots of an identity with Stale set relative
// to maxAge (0 = never stale). The result is a deep copy.
func (c *Cache) Get(key string, maxAge time.Duration, now time.Time) []Snapshot {
	if c == nil {
		return nil
	}
	c.mu.Lock()
	defer c.mu.Unlock()
	src := c.doc.Entries[key]
	out := make([]Snapshot, len(src))
	for i, s := range src {
		out[i] = s.clone()
	}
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
	snaps = cloneAll(snaps)
	return c.update(key, func([]Snapshot) []Snapshot { return snaps })
}

// Upsert replaces snapshots of the same resource group and keeps others.
func (c *Cache) Upsert(key string, s Snapshot) error {
	s = s.clone()
	return c.update(key, func(list []Snapshot) []Snapshot { return upsert(list, s) })
}

func upsert(list []Snapshot, s Snapshot) []Snapshot {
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
	return list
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
	var snaps []Snapshot
	if m.Cache != nil {
		snaps = m.Cache.Get(t.key(), m.RefreshInterval, m.now())
	}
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
	if m.Cache == nil {
		aq := m.Cached(t)
		aq.Snapshots = snaps
		for _, s := range snaps {
			if s.Available {
				aq.Available, aq.UnavailableReason = true, ""
			}
		}
		aq.LastRefresh, aq.Level = now, ViewLevel(aq)
		return aq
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
	// The same rule as provider routing: an exhausted model pool (Opus)
	// leaves the account usable for the other models.
	switch Summarize(snaps).Level {
	case LevelExhausted:
		return account.QuotaExhausted
	case LevelAvailable, LevelLow:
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
