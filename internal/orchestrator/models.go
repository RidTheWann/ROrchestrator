package orchestrator

import (
	"context"
	"sort"
	"strings"

	"github.com/RidTheWann/ROrchestrator/internal/account"
	"github.com/RidTheWann/ROrchestrator/internal/modelcap"
	"github.com/RidTheWann/ROrchestrator/internal/modelroute"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
)

// ModelView is what ROrchestrator knows about the models of one provider
// identity: how the CLI accepts model and effort choices, the
// account-scoped model list with capability records, and models observed in
// local runs. It is the data behind `RO models` and `/models`.
type ModelView struct {
	Provider    string `json:"provider"`
	DisplayName string `json:"display_name,omitempty"`
	Account     string `json:"account,omitempty"`
	Key         string `json:"identity"`
	Enabled     bool   `json:"enabled"`
	Detected    bool   `json:"detected"`
	Version     string `json:"version,omitempty"`
	// Caps keeps the v0.8 JSON shape ("capabilities").
	Caps      modelroute.Caps         `json:"capabilities"`
	Selection provider.ModelSelection `json:"model_selection"`
	Pinned    string                  `json:"configured_model,omitempty"`
	// Catalog keeps the v0.8 JSON shape; Snapshot carries capabilities.
	Catalog  *modelroute.Catalog `json:"catalog,omitempty"`
	Snapshot *modelcap.Snapshot  `json:"capability_snapshot,omitempty"`
	// Observed are models that completed a local run for this identity
	// (shown for CLIs that cannot list models).
	Observed []modelcap.Model `json:"observed_models,omitempty"`
	Error    string           `json:"error,omitempty"`
	Note     string           `json:"note,omitempty"`
}

// ModelViewOptions select what ModelViews does.
type ModelViewOptions struct {
	// Provider restricts the views to one adapter ("" = all).
	Provider string
	// Discover runs the official list command when the cache is missing or
	// stale; Force runs it even when fresh. Without Discover only the cache
	// is read.
	Discover bool
	Force    bool
	Account  string
}

// ModelViews builds the model view of every (or one) provider identity.
func (e *Engine) ModelViews(ctx context.Context, o ModelViewOptions) []ModelView {
	opts := RunOptions{Account: o.Account}
	var views []ModelView
	for _, st := range e.DetectProvidersFor(ctx, false, opts) {
		if o.Provider != "" && st.Name != o.Provider {
			continue
		}
		v := ModelView{Provider: st.Name, DisplayName: st.DisplayName, Account: st.Account, Enabled: st.Enabled,
			Detected: st.Installed, Version: st.Installation.Version}
		acct, _, _ := e.SelectAccount(opts, st.Name)
		v.Key = account.IdentityKey(st.Name, accountID(acct))
		if !st.Installed {
			v.Error = st.Error
			views = append(views, v)
			continue
		}
		caps := st.Installation.Capabilities
		v.Selection = e.ModelSelection(st.Name, caps)
		v.Caps = modelroute.CapsFromSelection(v.Selection)
		v.Pinned = e.pinnedModel(st.Name, acct)
		v.Note = v.Selection.Note
		_, canList := e.Providers[st.Name].(provider.ModelLister)
		switch {
		case !v.Selection.ModelList || !canList:
			// No account-scoped listing: show what local runs verified.
		case !e.Cfg.ProviderConfig(st.Name).ModelDiscovery:
			v.Note = "model discovery is disabled (providers." + st.Name + ".model_discovery = false)"
		default:
			c, err := e.ModelCatalog(ctx, st.Name, acct, caps, o.Discover || o.Force, o.Force)
			v.Catalog = c
			if err != nil {
				v.Error = err.Error()
			}
			if reg := e.Capabilities(); reg != nil {
				v.Snapshot = reg.Snapshot(v.Key, e.Cfg.Router.ModelSelection.DiscoveryTTL.Duration)
				if v.Snapshot != nil && c != nil && c.Error != "" {
					v.Snapshot.Error, v.Snapshot.Stale = c.Error, true
				}
			}
		}
		if reg := e.Capabilities(); reg != nil {
			v.Observed = unlisted(reg.ObservedModels(v.Key, st.Name), v.Snapshot)
		}
		views = append(views, v)
	}
	sort.SliceStable(views, func(i, j int) bool { return views[i].Provider < views[j].Provider })
	return views
}

// unlisted drops observed models already present in the listed snapshot.
func unlisted(obs []modelcap.Model, s *modelcap.Snapshot) []modelcap.Model {
	if s == nil {
		return obs
	}
	var out []modelcap.Model
	for _, m := range obs {
		if s.Find(m.ID) == nil {
			out = append(out, m)
		}
	}
	return out
}

// FindModel locates a model across the views: listed models first, then
// observed and documented ones. ok is false when no provider knows it.
func FindModel(views []ModelView, id string) (ModelView, *modelcap.Model, bool) {
	for _, v := range views {
		if m := v.Snapshot.Find(id); m != nil {
			return v, m, true
		}
	}
	for _, v := range views {
		for i := range v.Observed {
			if strings.EqualFold(v.Observed[i].ID, id) {
				return v, &v.Observed[i], true
			}
		}
	}
	for _, v := range views {
		for _, d := range v.Selection.DocumentedModels {
			if strings.EqualFold(d, id) {
				m := modelcap.Model{ID: d, Provider: v.Provider, Availability: modelcap.AvailDocumented, Source: "CLI help (--model)"}
				m.Reasoning, m.Coding, m.ToolCalling, m.Streaming, m.Vision = modelcap.Unknown, modelcap.Unknown, modelcap.Unknown, modelcap.Unknown, modelcap.Unknown
				return v, &m, true
			}
		}
	}
	return ModelView{}, nil, false
}
