package cli

import (
	"context"
	"fmt"
	"strings"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/account"
	"github.com/RidTheWann/ROrchestrator/internal/modelroute"
	"github.com/RidTheWann/ROrchestrator/internal/orchestrator"
)

// modelsView is the model selection view of one provider identity.
type modelsView struct {
	Provider string              `json:"provider"`
	Account  string              `json:"account,omitempty"`
	Enabled  bool                `json:"enabled"`
	Detected bool                `json:"detected"`
	Version  string              `json:"version,omitempty"`
	Caps     modelroute.Caps     `json:"capabilities"`
	Pinned   string              `json:"configured_model,omitempty"`
	Catalog  *modelroute.Catalog `json:"catalog,omitempty"`
	Error    string              `json:"error,omitempty"`
	Note     string              `json:"note,omitempty"`
}

func (a *App) cmdModels(ctx context.Context, args []string) error {
	fs := a.newFlags("models", "models [--provider claude|antigravity] [--refresh|--cached] [--json]")
	prov := fs.String("provider", "", "only show one provider: claude | antigravity")
	refresh := fs.Bool("refresh", false, "run the model discovery command now even if the cached list is fresh")
	cached := fs.Bool("cached", false, "show the cached model list only; never run a native CLI")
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
	root, cfg, err := a.load(ctx)
	if err != nil {
		return err
	}
	e := a.engine(ctx, root, cfg)
	opts := orchestrator.RunOptions{Account: a.account}
	var views []modelsView
	for _, st := range e.DetectProvidersFor(ctx, false, opts) {
		if *prov != "" && st.Name != *prov {
			continue
		}
		v := modelsView{Provider: st.Name, Account: st.Account, Enabled: st.Enabled, Detected: st.Installed, Version: st.Installation.Version}
		if !st.Installed {
			v.Error = st.Error
			views = append(views, v)
			continue
		}
		caps := st.Installation.Capabilities
		v.Caps = modelroute.CapsFor(st.Name, caps)
		acct, _, _ := e.SelectAccount(opts, st.Name)
		if acct != nil && acct.Model != "" {
			v.Pinned = acct.Model
		} else {
			v.Pinned = cfg.ProviderConfig(st.Name).Model
		}
		switch {
		case st.Name == account.ProviderClaude:
			v.Note = "Claude Code has no command that lists models; --model takes an alias (opus, sonnet, ...) or a full model name, checked by Claude Code itself"
		case !v.Caps.ModelList:
			v.Note = "this agy version does not list models (`agy models` not found); only an explicit --model is passed through"
		case !cfg.ProviderConfig(st.Name).ModelDiscovery:
			v.Note = "model discovery is disabled (providers.antigravity.model_discovery = false)"
		default:
			c, err := e.ModelCatalog(ctx, st.Name, acct, caps, !*cached, *refresh)
			v.Catalog = c
			if err != nil {
				v.Error = err.Error()
			}
		}
		views = append(views, v)
	}
	if a.jsonOut {
		return a.printJSON(map[string]any{"routing_mode": cfg.Router.Mode, "providers": views})
	}
	p := a.out
	p.Section("Models")
	p.Rows([][]string{
		{"Routing mode", cfg.Router.Mode},
		{"Default effort", cfg.Router.ThinkingEffort.Default},
	})
	for _, v := range views {
		p.Println()
		title := v.Provider
		if v.Account != "" {
			title += " · account " + v.Account
		}
		p.Println(p.Bold(title))
		if !v.Detected {
			p.Println("  " + p.Dim("not installed") + optional(v.Error))
			continue
		}
		effort := "NOT SUPPORTED"
		if v.Caps.EffortFlag {
			effort = strings.Join(v.Caps.EffortLevels, ", ")
			if effort == "" {
				effort = "supported (levels not documented)"
			}
			if v.Caps.EffortPerModel {
				effort += " (per model)"
			}
		}
		pinned := v.Pinned
		if pinned == "" {
			pinned = "none (CLI default)"
		}
		p.Rows([][]string{
			{"  --model", yesNo(v.Caps.ModelFlag) + " (per " + v.Caps.Scope + ")"},
			{"  --effort", effort},
			{"  Model list", yesNo(v.Caps.ModelList)},
			{"  Configured model", pinned},
		})
		if v.Note != "" {
			p.Println("  " + p.Dim(v.Note))
		}
		if v.Error != "" {
			p.Warn(v.Provider + " model discovery: " + v.Error)
		}
		c := v.Catalog
		if c == nil {
			if v.Caps.ModelList && v.Note == "" {
				p.Println("  " + p.Dim("no cached model list; run 'RO models --refresh'"))
			}
			continue
		}
		checked := "never"
		if !c.CheckedAt.IsZero() {
			checked = c.CheckedAt.Local().Format(time.DateTime)
		}
		state := "fresh"
		if c.Stale {
			state = "STALE"
		}
		p.Println(fmt.Sprintf("  %d models · source %s · last checked %s · %s", len(c.Models), c.Source, checked, state))
		for _, m := range c.Models {
			line := fmt.Sprintf("    %-28s %-9s", m.ID, m.Tier)
			if len(m.Efforts) > 0 {
				line += " effort: " + strings.Join(m.Efforts, ",")
			} else {
				line += " effort: not reported"
			}
			if m.Default {
				line += "  (default)"
			}
			p.Println(line)
		}
		if len(c.Added) > 0 {
			p.Println("  " + p.Dim("added since last check: "+strings.Join(c.Added, ", ")))
		}
		if len(c.Removed) > 0 {
			p.Warn("no longer listed: " + strings.Join(c.Removed, ", "))
		}
	}
	return nil
}

func optional(s string) string {
	if s == "" {
		return ""
	}
	return " (" + s + ")"
}
