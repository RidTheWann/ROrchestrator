package cli

import (
	"context"
	"fmt"
	"sort"
	"strings"

	"github.com/RidTheWann/ROrchestrator/internal/account"
	"github.com/RidTheWann/ROrchestrator/internal/modelview"
	"github.com/RidTheWann/ROrchestrator/internal/orchestrator"
)

func (a *App) cmdModels(ctx context.Context, args []string) error {
	fs := a.newFlags("models", "models [--provider ID] [--refresh|--cached] [--capabilities] [--details MODEL] [--json]")
	prov := fs.String("provider", "", "only show one provider (claude | antigravity)")
	refresh := fs.Bool("refresh", false, "run the model discovery command now even if the cached list is fresh")
	cached := fs.Bool("cached", false, "show the cached model list only; never run a native CLI")
	capsFlag := fs.Bool("capabilities", false, "show the capability state of every model (supported / unsupported / unknown)")
	details := fs.String("details", "", "show everything known (and unknown) about one model")
	jsonFlag := fs.Bool("json", false, "output machine-readable JSON")
	pos, err := parse(fs, args)
	if err != nil {
		return err
	}
	if *jsonFlag {
		a.jsonOut = true
	}
	if len(pos) == 1 && pos[0] == "refresh" {
		*refresh = true
	} else if len(pos) > 0 {
		return usagef("unexpected argument %q (did you mean --details %s?)", pos[0], pos[0])
	}
	if *prov == "agy" {
		*prov = account.ProviderAntigravity
	}
	if *refresh && *cached {
		return usagef("--refresh and --cached cannot be combined")
	}
	root, cfg, err := a.load(ctx)
	if err != nil {
		return err
	}
	e := a.engine(ctx, root, cfg)
	if *prov != "" {
		if _, ok := e.Providers[*prov]; !ok {
			return usagef("--provider must be one of: %s", strings.Join(sortedKeys(e.Providers), ", "))
		}
	}
	views := e.ModelViews(ctx, orchestrator.ModelViewOptions{Provider: *prov, Discover: !*cached, Force: *refresh, Account: a.account})
	if *details != "" {
		v, m, ok := orchestrator.FindModel(views, *details)
		if !ok {
			known := modelview.KnownModelIDs(views)
			hint := "no provider lists, documents or has run this model"
			if len(known) > 0 {
				hint += "; known: " + strings.Join(known, ", ")
			}
			return fmt.Errorf("model %q: %s", *details, hint)
		}
		if a.jsonOut {
			return a.printJSON(map[string]any{"provider": v.Provider, "identity": v.Key, "model": m, "unknown": m.Unknowns()})
		}
		modelview.RenderDetails(a.out, v, m)
		return nil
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
	modelview.Render(p, views, modelview.Options{Capabilities: *capsFlag})
	return nil
}

func sortedKeys[V any](m map[string]V) []string {
	out := make([]string, 0, len(m))
	for k := range m {
		out = append(out, k)
	}
	sort.Strings(out)
	return out
}
