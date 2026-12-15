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
	"sync"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/account"
	"github.com/RidTheWann/ROrchestrator/internal/cache"
	"github.com/RidTheWann/ROrchestrator/internal/config"
	"github.com/RidTheWann/ROrchestrator/internal/gitx"
	"github.com/RidTheWann/ROrchestrator/internal/index"
	"github.com/RidTheWann/ROrchestrator/internal/modelroute"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/provider/antigravity"
	"github.com/RidTheWann/ROrchestrator/internal/provider/claude"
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

// DefaultProviders instantiates the built-in adapters from configuration.
func DefaultProviders(cfg *config.Config) map[string]provider.Provider {
	return map[string]provider.Provider{
		claude.Name:      claude.New(cfg.ProviderConfig(claude.Name).Path),
		antigravity.Name: antigravity.New(cfg.ProviderConfig(antigravity.Name).Path),
	}
}

// ProviderStatus is the detected state of one provider.
type ProviderStatus struct {
	Name         string                `json:"name"`
	DisplayName  string                `json:"display_name"`
	Enabled      bool                  `json:"enabled"`
	Installed    bool                  `json:"installed"`
	Installation provider.Installation `json:"installation"`
	Auth         provider.AuthStatus   `json:"auth"`
	Error        string                `json:"error,omitempty"`
	// Account is the account whose authentication was checked ("" = the
	// provider's native login without a registered account).
	Account      string `json:"account,omitempty"`
	AccountLabel string `json:"account_label,omitempty"`
	PlanLabel    string `json:"plan_label,omitempty"`
}

// Status returns the router availability view.
func (s ProviderStatus) Availability() router.Availability {
	return router.Availability{Name: s.Name, Installed: s.Installed, Auth: s.Auth.State, Enabled: s.Enabled}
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
				Auth: provider.AuthStatus{State: provider.AuthUnknown}}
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
			acc, _, aerr := e.SelectAccount(opts, n)
			if acc != nil {
				st.Account, st.AccountLabel, st.PlanLabel = acc.ID, acc.Label(), acc.PlanLabel
			}
			if aerr != nil {
				st.Error = aerr.Error()
				st.Auth = provider.AuthStatus{State: provider.AuthUnavailable, Detail: aerr.Error()}
				out[i] = st
				return
			}
			if checkAuth && st.Enabled {
				st.Auth = e.checkAccountAuth(dctx, p, acc)
			}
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
