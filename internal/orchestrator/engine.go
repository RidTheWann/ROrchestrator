// Package orchestrator is the execution engine. It runs the pipeline
//
//	index → retrieve → route → build prompt → execute → inspect changes →
//	verify → targeted fix loop → optional independent review → report
//
// and persists sessions, metrics and memory along the way.
package orchestrator

import (
	"context"
	"errors"
	"fmt"
	"path/filepath"
	"sort"
	"strings"
	"sync"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/account"
	"github.com/RidTheWann/ROrchestrator/internal/cache"
	"github.com/RidTheWann/ROrchestrator/internal/config"
	"github.com/RidTheWann/ROrchestrator/internal/gitx"
	"github.com/RidTheWann/ROrchestrator/internal/index"
	"github.com/RidTheWann/ROrchestrator/internal/metrics"
	"github.com/RidTheWann/ROrchestrator/internal/modelroute"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/provider/builtin"
	"github.com/RidTheWann/ROrchestrator/internal/quota"
	"github.com/RidTheWann/ROrchestrator/internal/router"
	"github.com/RidTheWann/ROrchestrator/internal/store"
)

// Reporter receives progress for display. Implementations must be safe for
// use from a single goroutine at a time (the engine is sequential).
type Reporter interface {
	Stage(name, detail string)
	Info(msg string)
	Warn(msg string)
	AgentEvent(providerName string, ev provider.Event)
}

// InvocationInfo identifies one provider invocation: who answers, with
// which account, model and thinking effort, and in which role.
type InvocationInfo struct {
	Provider string
	Account  string // "" for the provider's native login
	Model    string // "" when the CLI default is used
	Effort   string
	Role     string
}

// InvocationReporter is optionally implemented by a Reporter that wants to
// know, right before each provider invocation starts, who runs it (for
// example to print a response header).
type InvocationReporter interface {
	Invocation(InvocationInfo)
}

// NopReporter discards everything.
type NopReporter struct{}

// Stage implements Reporter.
func (NopReporter) Stage(string, string) {}

// Info implements Reporter.
func (NopReporter) Info(string) {}

// Warn implements Reporter.
func (NopReporter) Warn(string) {}

// AgentEvent implements Reporter.
func (NopReporter) AgentEvent(string, provider.Event) {}

// Engine holds everything needed to run tasks in one project.
type Engine struct {
	Root      string
	Cfg       *config.Config
	Cache     *cache.Cache
	Providers map[string]provider.Provider
	Git       *gitx.Git // nil outside git repositories
	Out       Reporter
	Remote    string
	Branch    string
	// Accounts is the user-level account registry (nil: accounts disabled;
	// every provider uses its native login as in v0.7).
	Accounts *account.Registry
	// Quota caches plan-quota data per account (nil: quota disabled).
	Quota *quota.Manager
	// Models caches the model lists the provider CLIs report.
	Models *modelroute.Store
	// initErrs holds adapters whose optional initialization failed; they
	// are reported as unusable.
	initErrs map[string]error
	// auth remembers confirmed sign-ins for the engine's lifetime.
	auth authMemo
	// PersonalClaude overrides the personal Claude Code configuration that
	// isolated accounts inherit from (default: the one Claude Code uses
	// outside ROrchestrator, see account.PersonalClaudeFrom).
	PersonalClaude account.PersonalClaude
	// mcpNotes remembers inheritance notices already shown, so each is
	// shown once.
	mcpNotes onceSet
}

// CachePolicy converts configuration settings into a local cache.Policy.
func CachePolicy(cfg *config.Config) cache.Policy {
	if cfg == nil {
		return cache.DefaultPolicy()
	}
	return cache.Policy{
		Enabled:    cfg.Cache.Enabled && cfg.Optimization.ContextCache,
		MaxBytes:   int64(cfg.Cache.MaxSizeMB) << 20,
		MaxEntries: cfg.Cache.MaxEntries,
		TTL:        cfg.Cache.TTL.Duration,
	}
}

// New builds an engine for the project at root.
func New(ctx context.Context, root string, cfg *config.Config, out Reporter) *Engine {
	if out == nil {
		out = NopReporter{}
	}
	e := &Engine{Root: root, Cfg: cfg, Out: out, Providers: DefaultProviders(cfg)}
	e.initErrs = provider.Initialize(ctx, e.Providers)
	e.openAccounts()
	e.Models = modelroute.OpenStore(modelroute.DefaultStorePath())
	if c, err := cache.Open(root, CachePolicy(cfg)); err == nil {
		e.Cache = c
	}
	if g, err := gitx.Open(ctx, root); err == nil {
		e.Git = g
		e.Remote = g.RemoteURL(ctx)
		e.Branch = g.Branch(ctx)
	}
	return e
}

// DefaultProviders instantiates the built-in adapters from configuration
// through the adapter registry.
func DefaultProviders(cfg *config.Config) map[string]provider.Provider {
	return ProvidersFrom(builtin.Registry(), cfg)
}

// ProvidersFrom instantiates every adapter of reg with its configured
// executable path.
func ProvidersFrom(reg *provider.Registry, cfg *config.Config) map[string]provider.Provider {
	return reg.Instantiate(func(id string) string { return cfg.ProviderConfig(id).Path })
}

// Close releases adapter resources (adapters implementing provider.Closer).
func (e *Engine) Close() error {
	if e == nil {
		return nil
	}
	err := provider.Shutdown(e.Providers)
	e.Providers = map[string]provider.Provider{}
	return err
}

// ProviderStatus is the detected state of one provider.
type ProviderStatus struct {
	Name         string                     `json:"name"`
	DisplayName  string                     `json:"display_name"`
	Enabled      bool                       `json:"enabled"`
	Installed    bool                       `json:"installed"`
	Installation provider.Installation      `json:"installation"`
	CapProfile   provider.CapabilityProfile `json:"capability_profile"`
	Auth         provider.AuthStatus        `json:"auth"`
	QuotaLevel   string                     `json:"quota_level,omitempty"`
	QuotaDetail  string                     `json:"quota_detail,omitempty"`
	Error        string                     `json:"error,omitempty"`
	BlockingErr  string                     `json:"blocking_err,omitempty"`
	// Account is the account whose authentication was checked ("" = the
	// provider's native login without a registered account).
	Account      string `json:"account,omitempty"`
	AccountLabel string `json:"account_label,omitempty"`
	PlanLabel    string `json:"plan_label,omitempty"`
	// Features lists the optional adapter interfaces the adapter implements.
	Features provider.Features `json:"adapter_features"`
}

// Availability returns the provider router's availability view for this status.
func (s ProviderStatus) Availability() router.Availability {
	av := router.Availability{
		Name:        s.Name,
		Installed:   s.Installed,
		Auth:        s.Auth.State,
		AuthDetail:  s.Auth.Detail,
		Enabled:     s.Enabled,
		QuotaLevel:  s.QuotaLevel,
		QuotaDetail: s.QuotaDetail,
		BlockingErr: s.BlockingErr,
	}
	if s.Installed {
		cp := s.CapProfile
		av.Capabilities = &cp
	}
	return av
}

// assessCapabilities delegates to the adapter when it implements
// provider.CapabilityAssessor, keeping CLI-specific logic inside adapters.
func assessCapabilities(p provider.Provider, caps provider.Capabilities) provider.CapabilityProfile {
	return provider.AssessOf(p, caps)
}

// providerQuotaState computes provider-level quota state strictly from cached,
// CLI-reported snapshots without making extra network calls or estimating from
// token counts. For multi-pool providers (Antigravity), the provider is
// EXHAUSTED only when every fresh reported pool is exhausted; partial pool
// exhaustion is reported as LOW so model-level quota routing can still pick an
// available pool. Unknown or stale snapshots remain UNKNOWN / STALE.
func (e *Engine) providerQuotaState(providerName string, acc *account.Account) (string, string) {
	if e.Quota == nil || !e.Cfg.ProviderConfig(providerName).QuotaAwareRouting {
		return router.QuotaUnknown, ""
	}
	view := e.Quota.Cached(quota.Target{Provider: providerName, Account: acc})
	if len(view.Snapshots) == 0 {
		return router.QuotaUnknown, ""
	}

	var freshModelPools, exhaustedModelPools, lowModelPools int
	var freshGlobal, exhaustedGlobal, lowGlobal int
	var staleCount int
	var exhaustedGroups []string

	for _, s := range view.Snapshots {
		lvl := s.Level()
		if lvl == quota.LevelStale {
			staleCount++
			continue
		}
		if lvl == quota.LevelUnknown {
			continue
		}
		if s.LimitType == quota.LimitModel {
			freshModelPools++
			switch lvl {
			case quota.LevelExhausted:
				exhaustedModelPools++
				exhaustedGroups = append(exhaustedGroups, s.ResourceGroup)
			case quota.LevelLow:
				lowModelPools++
			}
		} else {
			// Window-based limits (e.g. Claude five_hour / seven_day).
			isModelWindow := strings.HasPrefix(s.ResourceGroup, "seven_day_") && s.ResourceGroup != "seven_day_overage_included"
			if isModelWindow {
				freshModelPools++
				if lvl == quota.LevelExhausted {
					exhaustedModelPools++
					exhaustedGroups = append(exhaustedGroups, s.ResourceGroup)
				} else if lvl == quota.LevelLow {
					lowModelPools++
				}
			} else {
				freshGlobal++
				if lvl == quota.LevelExhausted {
					exhaustedGlobal++
					exhaustedGroups = append(exhaustedGroups, s.ResourceGroup)
				} else if lvl == quota.LevelLow {
					lowGlobal++
				}
			}
		}
	}

	if exhaustedGlobal > 0 {
		return router.QuotaExhausted, fmt.Sprintf("window exhausted: %s", strings.Join(exhaustedGroups, ", "))
	}
	if freshModelPools > 0 && exhaustedModelPools == freshModelPools {
		return router.QuotaExhausted, fmt.Sprintf("all reported pools exhausted: %s", strings.Join(exhaustedGroups, ", "))
	}
	if exhaustedModelPools > 0 {
		return router.QuotaLow, fmt.Sprintf("some pools exhausted (%s); other pools available", strings.Join(exhaustedGroups, ", "))
	}
	if lowGlobal > 0 || lowModelPools > 0 {
		return router.QuotaLow, "reported remaining quota is low"
	}
	if freshGlobal > 0 || freshModelPools > 0 {
		return router.QuotaAvailable, ""
	}
	if staleCount > 0 {
		return router.QuotaStale, ""
	}
	return router.QuotaUnknown, ""
}

// routerAvailability builds the full router.Availability slice from detected
// provider statuses, attaching local historical metrics when enabled.
func (e *Engine) routerAvailability(statuses []ProviderStatus, taskType string) []router.Availability {
	var perfMap map[string]metrics.ProviderPerf
	if e.Cfg != nil && e.Cfg.Analytics.Enabled && e.Cfg.Router.ProviderSelection.History.Enabled && e.Root != "" {
		recs, _ := metrics.Load(e.Root)
		outcomes, _ := metrics.LoadOutcomes(e.Root)
		var since time.Time
		if w := e.Cfg.Router.ProviderSelection.History.Window.Duration; w > 0 {
			since = time.Now().UTC().Add(-w)
		}
		perfMap = metrics.AggregateProviderPerformance(recs, outcomes, since, time.Now().UTC(), taskType)
	}
	var recent map[string]int
	if e.Cfg != nil && e.Cfg.Router.ProviderSelection.Balance && e.Root != "" {
		recs, _ := metrics.Load(e.Root)
		recent = recentRuns(recs, recentRunWindow)
	}
	avail := make([]router.Availability, 0, len(statuses))
	for _, s := range statuses {
		av := s.Availability()
		av.RecentRuns = recent[s.Name]
		if perf, ok := perfMap[s.Name]; ok && perf.Observations > 0 {
			av.History = &router.ProviderHistory{
				Observations:        perf.Observations,
				Successes:           perf.Successes,
				Errors:              perf.Errors,
				VerifiedRuns:        perf.VerifiedRuns,
				VerificationPasses:  perf.VerificationPasses,
				VerificationFails:   perf.VerificationFails,
				AvgDurationMS:       perf.AvgDurationMS,
				RecentFailureStreak: perf.RecentFailureStreak,
				LastErrorCategory:   perf.LastErrorCategory,
			}
		}
		avail = append(avail, av)
	}
	return avail
}

// recentRunWindow is how many recent runs balanced routing looks at.
const recentRunWindow = 20

// recentRuns counts, per provider, the runs among the last n that it
// carried out: the provider of a run's implement call, or of its answer
// call when it changed nothing (a collaboration partner's plan is an answer
// call too, so implement wins). Canceled calls are left out.
func recentRuns(recs []metrics.Record, n int) map[string]int {
	type run struct{ impl, answer string }
	runs := map[string]*run{}
	var order []string
	for i := len(recs) - 1; i >= 0; i-- {
		r := recs[i]
		if r.Status == "canceled" || r.RunID == "" || (r.Role != "implement" && r.Role != "answer") {
			continue
		}
		ru := runs[r.RunID]
		if ru == nil {
			if len(order) == n {
				continue
			}
			ru = &run{}
			runs[r.RunID] = ru
			order = append(order, r.RunID)
		}
		if r.Role == "implement" {
			ru.impl = r.Provider
		} else {
			ru.answer = r.Provider
		}
	}
	out := map[string]int{}
	for _, id := range order {
		if p := runs[id].impl; p != "" {
			out[p]++
		} else if p := runs[id].answer; p != "" {
			out[p]++
		}
	}
	return out
}

// DetectProviders detects installation and auth state of all providers
// concurrently, checking auth of the account each provider would use for a
// new conversation. When checkAuth is false auth is reported as unknown.
func (e *Engine) DetectProviders(ctx context.Context, checkAuth bool) []ProviderStatus {
	return e.DetectProvidersFor(ctx, checkAuth, RunOptions{})
}

// DetectProvidersFor is DetectProviders for the accounts that opts would
// select (explicit --account or interactive selections).
func (e *Engine) DetectProvidersFor(ctx context.Context, checkAuth bool, opts RunOptions) []ProviderStatus {
	names := make([]string, 0, len(e.Providers))
	for n := range e.Providers {
		names = append(names, n)
	}
	sort.Strings(names)
	out := make([]ProviderStatus, len(names))
	var wg sync.WaitGroup
	for i, n := range names {
		wg.Add(1)
		go func(i int, n string) {
			defer wg.Done()
			p := e.Providers[n]
			st := ProviderStatus{Name: n, DisplayName: p.DisplayName(), Enabled: e.Cfg.ProviderConfig(n).Enabled,
				Auth: provider.AuthStatus{State: provider.AuthUnknown}, Features: provider.FeaturesOf(p)}
			if ierr := e.initErrs[n]; ierr != nil {
				st.Error = "adapter initialization failed: " + ierr.Error()
				st.BlockingErr = st.Error
				st.Auth = provider.AuthStatus{State: provider.AuthUnavailable, Detail: st.Error}
				out[i] = st
				return
			}
			dctx, cancel := context.WithTimeout(ctx, 30*time.Second)
			defer cancel()
			inst, err := p.Detect(dctx)
			if err != nil {
				st.Error = err.Error()
				if !errors.Is(err, provider.ErrNotInstalled) {
					st.Installed = inst.Path != ""
				}
				out[i] = st
				return
			}
			st.Installed, st.Installation = true, inst
			st.CapProfile = assessCapabilities(p, inst.Capabilities)
			acc, _, aerr := e.SelectAccount(opts, n)
			if acc != nil {
				st.Account, st.AccountLabel, st.PlanLabel = acc.ID, acc.Label(), acc.PlanLabel
			}
			if aerr != nil {
				st.Error = aerr.Error()
				st.BlockingErr = aerr.Error()
				st.Auth = provider.AuthStatus{State: provider.AuthUnavailable, Detail: aerr.Error()}
				out[i] = st
				return
			}
			if checkAuth && st.Enabled {
				if memo, ok := e.auth.get(n, acc, time.Now()); ok {
					st.Auth = memo
				} else {
					st.Auth = e.checkAccountAuth(dctx, p, acc)
					e.auth.put(n, acc, st.Auth, time.Now())
				}
			}
			st.QuotaLevel, st.QuotaDetail = e.providerQuotaState(n, acc)
			out[i] = st
		}(i, n)
	}
	wg.Wait()
	return out
}

// LoadIndex loads and incrementally updates the project index, integrating
// with the local content-addressed artifact cache when enabled.
func (e *Engine) LoadIndex(ctx context.Context) (*index.Index, index.Stats, error) {
	if _, err := store.Ensure(e.Root); err != nil {
		return nil, index.Stats{}, fmt.Errorf("create %s: %w", store.Dir(e.Root), err)
	}
	var idx *index.Index
	if e.Cfg.Optimization.ContextCache {
		idx = index.Load(e.Root)
	} else {
		idx = &index.Index{Root: e.Root, Files: map[string]*index.FileEntry{}, Excluded: index.Excluded{}}
	}
	st, err := idx.Update(ctx, index.Options{
		MaxFileBytes: e.Cfg.Context.MaxIndexFileBytes,
		Exclude:      e.Cfg.Context.Exclude,
		Cache:        e.Cache,
	})
	if err != nil {
		return nil, st, err
	}
	if err := idx.Save(); err != nil {
		e.Out.Warn("could not persist index: " + err.Error())
	}
	if e.Cache != nil {
		_ = e.Cache.FlushStats()
	}
	return idx, st, nil
}

// RunLogDir returns the run log directory, or "" if logging is disabled.
func (e *Engine) RunLogDir(runID string) string {
	if !e.Cfg.Storage.KeepFullLogs {
		return ""
	}
	d, err := store.RunDir(e.Root, runID)
	if err != nil {
		return ""
	}
	return d
}

func rel(root, p string) string {
	if r, err := filepath.Rel(root, p); err == nil {
		return r
	}
	return p
}
