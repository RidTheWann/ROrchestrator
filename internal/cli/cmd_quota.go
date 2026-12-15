package cli

import (
	"context"
	"os"
	"time"

	"golang.org/x/term"

	"github.com/RidTheWann/ROrchestrator/internal/account"
	"github.com/RidTheWann/ROrchestrator/internal/orchestrator"
	"github.com/RidTheWann/ROrchestrator/internal/quota"
)

// termWidth returns the terminal width of stdout (80 when unknown).
func (a *App) termWidth() int {
	if f, ok := a.Stdout.(*os.File); ok {
		if w, _, err := term.GetSize(int(f.Fd())); err == nil && w > 0 {
			return w
		}
	}
	return 80
}

// QuotaViews returns quota views for the given targets, refreshing the
// pollable ones (Antigravity) when forced or when the cache is stale.
func QuotaViews(ctx context.Context, m *quota.Manager, targets []quota.Target, force, cachedOnly bool) []quota.AccountQuota {
	views := make([]quota.AccountQuota, len(targets))
	var refresh []int
	for i, t := range targets {
		views[i] = m.Cached(t)
		if cachedOnly || t.Provider != account.ProviderAntigravity {
			continue
		}
		stale := len(views[i].Snapshots) == 0
		for _, s := range views[i].Snapshots {
			if s.Stale {
				stale = true
			}
		}
		if force || stale {
			refresh = append(refresh, i)
		}
	}
	if len(refresh) > 0 {
		ts := make([]quota.Target, len(refresh))
		for j, i := range refresh {
			ts[j] = targets[i]
		}
		for j, v := range m.Refresh(ctx, ts) {
			views[refresh[j]] = v
		}
	}
	return views
}

func (a *App) cmdQuota(ctx context.Context, args []string) error {
	fs := a.newFlags("quota", "quota [--all] [--provider claude|antigravity] [--refresh|--cached] [--json]")
	all := fs.Bool("all", false, "include disabled accounts")
	prov := fs.String("provider", "", "only show one provider: claude | antigravity")
	refresh := fs.Bool("refresh", false, "query the native CLIs now even if cached values are fresh")
	cached := fs.Bool("cached", false, "show cached values only; never run a native CLI")
	jsonFlag := fs.Bool("json", false, "output machine-readable JSON")
	if _, err := parse(fs, args); err != nil {
		return err
	}
	if *jsonFlag {
		a.jsonOut = true
	}
	if *prov == "agy" {
		*prov = account.ProviderAntigravity
	}
	if *prov != "" && !account.ValidProvider(*prov) {
		return usagef("--provider must be claude or antigravity")
	}
	if *refresh && *cached {
		return usagef("--refresh and --cached cannot be combined")
	}
	_, cfg, err := a.load(ctx)
	if err != nil {
		return err
	}
	var reg *account.Registry
	if cfg.Accounts.Enabled {
		r, warns, err := account.OpenDefault()
		for _, w := range warns {
			a.errOut.Warn(w)
		}
		if err == nil {
			reg = r
		}
	}
	m := orchestrator.NewQuotaManager(cfg.Config, reg)
	targets := quota.Targets(reg, *prov, *all)
	views := QuotaViews(ctx, m, targets, *refresh, *cached || !cfg.Accounts.Quota.Enabled)
	if a.jsonOut {
		return a.printJSON(map[string]any{"quota": views, "claude_usage_url": quota.ClaudeUsageURL})
	}
	if !cfg.Accounts.Quota.Enabled {
		a.out.Warn("quota refresh is disabled (accounts.quota.enabled = false); showing cached values only")
	}
	for _, l := range quota.Dashboard(a.out, views, a.termWidth(), time.Now(), "") {
		a.out.Println(l)
	}
	if *prov == "" || *prov == account.ProviderAntigravity {
		for i := range views {
			if views[i].Provider == account.ProviderAntigravity {
				a.printAntigravityPanel(ctx, cfg, reg, false, &views[i])
				break
			}
		}
	}
	return nil
}
