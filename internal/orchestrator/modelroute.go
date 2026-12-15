package orchestrator

import (
	"context"
	"fmt"
	"strings"

	"github.com/RidTheWann/ROrchestrator/internal/account"
	"github.com/RidTheWann/ROrchestrator/internal/config"
	"github.com/RidTheWann/ROrchestrator/internal/modelcap"
	"github.com/RidTheWann/ROrchestrator/internal/modelroute"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/quota"
	"github.com/RidTheWann/ROrchestrator/internal/router"
	"github.com/RidTheWann/ROrchestrator/internal/session"
)

// routingMode is the active model routing mode of a run.
func (e *Engine) routingMode(opts RunOptions) string {
	if opts.Routing != "" {
		return opts.Routing
	}
	return e.Cfg.Router.Mode
}

// modelAutoFor reports whether the model of providerName is chosen
// automatically for this run (no explicit model override).
func (e *Engine) modelAutoFor(opts RunOptions, providerName string) bool {
	return opts.ModelOverrides[providerName] == "" && e.Cfg.Router.ModelAuto(e.routingMode(opts))
}

// pinnedModel is the configured model of an identity: the account's
// preferred model, else the provider configuration's.
func (e *Engine) pinnedModel(providerName string, a *account.Account) string {
	if a != nil && a.Model != "" {
		return a.Model
	}
	return e.Cfg.ProviderConfig(providerName).Model
}

// ModelCatalog returns the model list of an identity for adapters whose CLI
// can list the models of the signed-in account (provider.ModelLister). With
// discover false only the cache is read. It returns nil when the adapter
// cannot list models or discovery is disabled.
func (e *Engine) ModelCatalog(ctx context.Context, providerName string, a *account.Account, caps provider.Capabilities, discover, force bool) (*modelroute.Catalog, error) {
	p := e.Providers[providerName]
	if p == nil || e.Models == nil || !e.Cfg.ProviderConfig(providerName).ModelDiscovery || !provider.SelectionOf(p, caps).ModelList {
		return nil, nil
	}
	if _, ok := p.(provider.ModelLister); !ok {
		return nil, nil
	}
	key := account.IdentityKey(providerName, accountID(a))
	ttl := e.Cfg.Router.ModelSelection.DiscoveryTTL.Duration
	if !discover {
		return e.Models.Cached(key, ttl), nil
	}
	// Discovery runs under the identity's own authentication context.
	bound, err := e.providerFor(providerName, a)
	if err != nil {
		return nil, err
	}
	l, ok := bound.(provider.ModelLister)
	if !ok {
		return nil, nil
	}
	return e.Models.Discover(ctx, key, l.ListModels, modelcap.DiscoverOptions{
		Provider: providerName, Source: l.ModelListSource(), TTL: ttl, Force: force,
		CLI: modelcap.CLIFacts{StreamJSON: caps.StreamJSON},
	}, e.Cfg.Router.Models[providerName])
}

// Capabilities returns the model capability registry (nil when model
// caching is unavailable).
func (e *Engine) Capabilities() *modelcap.Registry {
	if e.Models == nil {
		return nil
	}
	return e.Models.Registry()
}

// ModelSelection returns how the installed CLI of providerName accepts
// model and effort choices, as its adapter declares it.
func (e *Engine) ModelSelection(providerName string, caps provider.Capabilities) provider.ModelSelection {
	return provider.SelectionOf(e.Providers[providerName], caps)
}

// quotaLevelFunc returns the reported quota level of the pool that contains
// a model, for quota-aware selection (nil when disabled or unknown).
func (e *Engine) quotaLevelFunc(providerName string, a *account.Account) func(string) string {
	if e.Quota == nil || !e.Cfg.ProviderConfig(providerName).QuotaAwareRouting {
		return nil
	}
	view := e.Quota.Cached(quota.Target{Provider: providerName, Account: a})
	if len(view.Snapshots) == 0 {
		return nil
	}
	return func(model string) string {
		level := ""
		for _, s := range view.Snapshots {
			if !snapshotCovers(s, model) {
				continue
			}
			l := s.Level()
			if l == quota.LevelExhausted {
				return l
			}
			if level == "" {
				level = l
			}
		}
		return level
	}
}

func snapshotCovers(s quota.Snapshot, model string) bool {
	for _, m := range s.Models {
		if strings.EqualFold(m, model) {
			return true
		}
	}
	return strings.EqualFold(s.ResourceGroup, model)
}

// routeModel decides the model and reasoning effort of a provider call and
// reports the decision. Resumed conversations keep their model.
func (e *Engine) routeModel(ctx context.Context, opts RunOptions, decision router.Decision, providerName string, statuses []ProviderStatus,
	sess *session.Session, resumed bool, a *account.Account, candidateFiles int) (*modelroute.Decision, error) {
	var caps provider.Capabilities
	for _, s := range statuses {
		if s.Name == providerName {
			caps = s.Installation.Capabilities
		}
	}
	mode := e.routingMode(opts)
	modelAuto := e.Cfg.Router.ModelAuto(mode)
	class := modelroute.Classify(opts.Task, decision.Classification, candidateFiles, e.Cfg.Router)
	in := modelroute.Input{
		Provider: providerName, Mode: mode, Class: class, Override: opts.ModelOverrides[providerName],
		Pinned: e.pinnedModel(providerName, a), EffortOverride: opts.EffortOverride,
		DefaultEffort: e.Cfg.Router.ThinkingEffort.Default, Resumed: resumed, Caps: modelroute.CapsOf(e.Providers[providerName], caps),
		TierPins: e.tierPins(providerName, a, caps), QuotaLevel: e.quotaLevelFunc(providerName, a),
		ModelAuto: modelAuto, EffortAuto: e.Cfg.Router.EffortAuto(mode), ModelEnabled: e.Cfg.Router.ModelSelection.Enabled,
	}
	if sess != nil {
		in.SessionModel = sess.Model
	}
	if modelAuto && in.Override == "" {
		// Also for a resumed conversation: its model may move up a tier.
		cat, err := e.ModelCatalog(ctx, providerName, a, caps, !opts.DryRun, false)
		if err != nil {
			e.Out.Warn(fmt.Sprintf("model discovery for %s failed: %s", providerName, err))
		}
		if cat != nil {
			if len(cat.Added) > 0 || len(cat.Removed) > 0 {
				e.Out.Warn(fmt.Sprintf("%s model list changed: added %v, removed %v", providerName, cat.Added, cat.Removed))
			}
			in.Catalog = cat
		}
	} else if in.Override != "" {
		// Validate explicit choices against a cached list when one exists.
		in.Catalog, _ = e.ModelCatalog(ctx, providerName, a, caps, false, false)
	}
	d, err := modelroute.Route(in)
	if err != nil {
		return nil, err
	}
	if resumed && sess != nil && sess.Model != "" && d.Model != "" && d.Model != sess.Model && d.ModelSource == "override" {
		d.Notes = append(d.Notes, fmt.Sprintf("model changes from %s to %s in this conversation", sess.Model, d.Model))
	}
	e.Out.Stage("Router", routerLine(d))
	for _, n := range d.Notes {
		e.Out.Info("router: " + n)
	}
	return &d, nil
}

func routerLine(d modelroute.Decision) string {
	model := d.Model
	if model == "" {
		model = "CLI default"
	}
	effort := d.Effort
	if effort == "" {
		effort = "not set"
	}
	return fmt.Sprintf("%s · %s complexity · model %s (%s) · effort %s (%s) · routing %s",
		modelroute.CategoryLabel(d.Class.TaskCategory), d.Class.Complexity, model, d.ModelSource, effort, d.EffortSource, strings.ToUpper(d.Mode))
}

// builtinTierAliases are the model aliases a CLI documents for its own
// latest models, used for tiers the user did not pin when the CLI cannot
// list the account's models. Claude Code's --model takes "haiku", "sonnet"
// and "opus" for the latest model of each family, so complex, critical and
// extreme tasks get Opus instead of whatever the plan's default model is.
// A plan without Opus can keep the CLI default for that tier with
// [router.models.claude] reasoning = "".
var builtinTierAliases = map[string]map[string]string{
	"claude": {config.TierFast: "haiku", config.TierBalanced: "sonnet", config.TierReasoning: "opus"},
}

// tierPins returns the model pinned to each tier for providerName: the
// user's [router.models.<provider>] pins, plus built-in aliases for tiers
// left unset (a pin set to "" keeps the CLI default for that tier). A model
// chosen in providers.<name>.model or the account turns the aliases off.
func (e *Engine) tierPins(providerName string, a *account.Account, caps provider.Capabilities) map[string]string {
	user := e.Cfg.Router.Models[providerName]
	def := builtinTierAliases[providerName]
	if len(def) == 0 || !caps.Has("--model") || e.pinnedModel(providerName, a) != "" {
		return user // no flag, or the user chose the model of this provider or account
	}
	if p := e.Providers[providerName]; p != nil && provider.SelectionOf(p, caps).ModelList {
		return user // the model list is the source of truth
	}
	out := make(map[string]string, len(def)+len(user))
	for t, m := range def {
		out[t] = m
	}
	for t, m := range user {
		out[t] = m
	}
	return out
}

// ValidRoutingMode reports whether s is a model routing mode.
func ValidRoutingMode(s string) bool {
	switch s {
	case config.RouteManual, config.RouteAuto, config.RouteModelAuto, config.RouteEffortAuto:
		return true
	}
	return false
}

// supportRouting is what a supporting call (a plan, a critique, a review, a
// collaboration partner's plan, an arena competitor) needs to choose its
// model and effort like the main call does: the run's options and detected
// providers, and the classification the call is routed for.
type supportRouting struct {
	opts     RunOptions
	statuses []ProviderStatus
	class    router.Classification
	files    int
}

// routedCall is the model decision of a supporting call and the account it
// was made for. With ok false the call keeps the configured model.
type routedCall struct {
	route *modelroute.Decision
	acct  *account.Account
	ok    bool
}

// apply makes a's call use the decision and its account.
func (rc routedCall) apply(a invokeArgs) invokeArgs {
	if rc.ok {
		a.route, a.acct, a.acctSet = rc.route, rc.acct, true
	}
	return a
}

// routeSupport routes the model and effort of a supporting call in a fresh
// session of providerName. When routing fails it warns and the call keeps
// the configured model.
func (e *Engine) routeSupport(ctx context.Context, sr supportRouting, providerName string) routedCall {
	if len(sr.statuses) == 0 {
		return routedCall{}
	}
	acct, _, err := e.SelectAccount(sr.opts, providerName)
	if err != nil {
		return routedCall{} // the call itself reports the account problem
	}
	d, err := e.routeModel(ctx, sr.opts, router.Decision{Classification: sr.class}, providerName, sr.statuses, nil, false, acct, sr.files)
	if err != nil {
		e.Out.Warn(fmt.Sprintf("model routing for %s failed (%s); it uses its configured model", providerName, err))
		return routedCall{}
	}
	return routedCall{route: d, acct: acct, ok: true}
}

// reviewClass is the classification a review of a change classified as c
// is routed with: a code review, as risky as the change.
func reviewClass(c router.Classification) router.Classification {
	r := c
	r.Type = router.TypeReview
	if r.Profile == router.ProfileSimple {
		r.Profile = router.ProfileNormal
	}
	return r
}
