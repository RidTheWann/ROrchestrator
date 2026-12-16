package modelroute

import (
	"errors"
	"fmt"
	"sort"
	"strings"

	"github.com/RidTheWann/ROrchestrator/internal/config"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
)

// Quota levels the router reads (see package quota).
const (
	QuotaExhausted = "EXHAUSTED"
)

// Caps is what the installed provider CLI supports for model and effort
// selection, detected from its help text.
type Caps struct {
	// ModelFlag: the CLI accepts --model on each invocation.
	ModelFlag bool `json:"model_flag"`
	// ModelList: the CLI can list the models of the signed-in account.
	ModelList bool `json:"model_list"`
	// EffortFlag: the CLI accepts --effort.
	EffortFlag bool `json:"effort_flag"`
	// EffortLevels the CLI documents for --effort.
	EffortLevels []string `json:"effort_levels,omitempty"`
	// EffortPerModel: supported levels differ per model, so an effort is
	// sent automatically only when the model's own levels are known.
	EffortPerModel bool `json:"effort_per_model"`
	// Scope is where a model choice applies: "invocation" (headless runs
	// take --model per call) for both supported CLIs.
	Scope string `json:"scope"`
	// DocumentedModels are model values the CLI's help names as accepted
	// (not verified for the signed-in account).
	DocumentedModels []string `json:"documented_models,omitempty"`
}

// CapsOf derives the selection capabilities of an adapter from its
// detected CLI capabilities. Provider-specific knowledge (for example that
// Antigravity reports effort levels per model) lives in the adapter's
// provider.ModelSelectionDescriber, not here.
func CapsOf(p provider.Provider, pc provider.Capabilities) Caps {
	return CapsFromSelection(provider.SelectionOf(p, pc))
}

// CapsFromSelection converts an adapter's model-selection description.
func CapsFromSelection(sel provider.ModelSelection) Caps {
	scope := sel.Scope
	if scope == "" {
		scope = "invocation"
	}
	return Caps{ModelFlag: sel.ModelFlag, ModelList: sel.ModelList, EffortFlag: sel.EffortFlag, EffortLevels: sel.EffortLevels,
		EffortPerModel: sel.EffortPerModel, Scope: scope, DocumentedModels: sel.DocumentedModels}
}

// Input to Route.
type Input struct {
	Provider string
	// Mode is the active routing mode (config.RouteManual, ...).
	Mode  string
	Class Classification
	// Override is an explicit per-run/interactive model choice; it always
	// wins over automatic selection.
	Override string
	// Pinned is the configured model (account or provider config), used in
	// manual model modes and for ambiguous tasks.
	Pinned string
	// EffortOverride is an explicit effort choice; it always wins.
	EffortOverride string
	// DefaultEffort is used for ambiguous tasks in automatic effort mode.
	DefaultEffort string
	// SessionModel is the model a resumed conversation used.
	SessionModel string
	Resumed      bool
	Caps         Caps
	Catalog      *Catalog
	// TierPins are the configured [router.models.<provider>] pins.
	TierPins map[string]string
	// QuotaLevel returns the quota level of the pool containing a model
	// ("" when unknown). nil disables quota-aware selection.
	QuotaLevel   func(model string) string
	ModelAuto    bool
	EffortAuto   bool
	ModelEnabled bool
}

// Decision is the routing outcome shown to the user.
type Decision struct {
	Provider string         `json:"provider"`
	Mode     string         `json:"mode"`
	Class    Classification `json:"classification"`
	// Model is the model passed with --model ("" = the CLI's default).
	Model       string `json:"model"`
	ModelSource string `json:"model_source"` // override | session | auto | pinned | default
	// Effort is the level passed with --effort ("" = none sent).
	Effort       string   `json:"effort"`
	EffortSource string   `json:"effort_source"` // override | auto | default | none
	Notes        []string `json:"notes,omitempty"`
	Reason       string   `json:"reason"`
	// Evidence lists the capability facts the decision relied on.
	Evidence []string `json:"evidence,omitempty"`
}

// ErrNoModelAvailable is returned when every candidate model is unavailable.
var ErrNoModelAvailable = errors.New("no available model")

var tierFallback = map[string][]string{
	config.TierReasoning: {config.TierReasoning, config.TierBalanced, config.TierFast},
	config.TierBalanced:  {config.TierBalanced, config.TierReasoning, config.TierFast},
	config.TierFast:      {config.TierFast, config.TierBalanced, config.TierReasoning},
}

// Route chooses the model and effort of one invocation.
func Route(in Input) (Decision, error) {
	d := Decision{Provider: in.Provider, Mode: in.Mode, Class: in.Class}
	exhausted := func(m string) bool { return in.QuotaLevel != nil && m != "" && in.QuotaLevel(m) == QuotaExhausted }
	catKnown := in.Catalog != nil && len(in.Catalog.Models) > 0

	// ---- model ----
	switch {
	case in.Override != "":
		d.Model, d.ModelSource = in.Override, "override"
		if catKnown && !in.Catalog.Has(in.Override) {
			return d, fmt.Errorf("%w: model %q is not in the list the %s CLI reports for this account (%s)", ErrNoModelAvailable, in.Override, in.Provider, modelIDs(in.Catalog))
		}
		if exhausted(in.Override) {
			d.Notes = append(d.Notes, fmt.Sprintf("the reported quota for %s is exhausted; using it because you selected it", in.Override))
		}
	case in.Resumed && in.SessionModel != "" && upgradeModel(in, exhausted, &d):
		// A heavier task moved the conversation to a stronger model.
	case in.Resumed && in.SessionModel != "":
		// A continuing conversation keeps its model unless a heavier task
		// needs a stronger one (above): never a silent or downward switch.
		d.Model, d.ModelSource = in.SessionModel, "session"
		if catKnown && !in.Catalog.Has(in.SessionModel) {
			return d, fmt.Errorf("%w: this conversation used %q, which the %s CLI no longer lists for this account; start a new conversation or choose a model", ErrNoModelAvailable, in.SessionModel, in.Provider)
		}
		if exhausted(in.SessionModel) {
			return d, fmt.Errorf("%w: this conversation's model %q has exhausted its reported quota; ROrchestrator does not move a conversation to another model of the same or a lower tier — choose another model or start a new conversation", ErrNoModelAvailable, in.SessionModel)
		}
	case !in.ModelAuto || !in.ModelEnabled:
		d.Model, d.ModelSource = in.Pinned, "pinned"
		if d.Model == "" {
			d.ModelSource = "default"
		}
	case in.Class.Ambiguous:
		d.Model, d.ModelSource = in.Pinned, "default"
		d.Notes = append(d.Notes, "ambiguous request: using the default model")
	default:
		m, note, err := pickModel(in, exhausted)
		if err != nil {
			return d, err
		}
		d.Model, d.ModelSource = m, "auto"
		if m == "" {
			d.ModelSource = "default"
		}
		if note != "" {
			d.Notes = append(d.Notes, note)
		}
	}
	if d.Model != "" && !in.Caps.ModelFlag {
		d.Notes = append(d.Notes, "the CLI does not accept --model; its default model is used")
		d.Model, d.ModelSource = "", "default"
	}
	d.Evidence = append(d.Evidence, modelEvidence(in, d)...)

	// ---- effort ----
	var want string
	switch {
	case NormalizeEffort(in.EffortOverride) != "":
		want, d.EffortSource = in.EffortOverride, "override"
	case in.EffortAuto && in.Class.Ambiguous:
		want, d.EffortSource = in.DefaultEffort, "default"
	case in.EffortAuto:
		want, d.EffortSource = in.Class.RecommendedEffort, "auto"
	default:
		d.EffortSource = "none"
	}
	want = NormalizeEffort(want)
	if want != "" && effortIndex(want) < 0 {
		if d.EffortSource == "override" {
			return d, fmt.Errorf("%w: %q (use %s)", ErrUnknownEffort, want, strings.Join(provider.KnownEffortLevels, ", "))
		}
		d.Notes = append(d.Notes, fmt.Sprintf("effort %q is not a recognized level; no effort sent", want))
		want, d.EffortSource = "", "none"
	}
	if want != "" {
		eff, note := resolveEffort(in, d.Model, want, d.EffortSource == "override")
		d.Effort = eff
		if note != "" {
			d.Notes = append(d.Notes, note)
		}
		if ev := effortEvidence(in, d.Model, eff); ev != "" {
			d.Evidence = append(d.Evidence, ev)
		}
		if eff == "" {
			d.EffortSource = "none"
		}
	}
	d.Reason = in.Class.Reason
	return d, nil
}

var tierRank = map[string]int{config.TierFast: 0, config.TierBalanced: 1, config.TierReasoning: 2}

// modelTier returns the tier of model id for this provider: from the
// account's model list, else the tier the user or a built-in alias pins it
// to, else the identifier heuristic.
func modelTier(in Input, id string) string {
	if m := in.Catalog.Find(id); m != nil && m.Tier != "" {
		return m.Tier
	}
	for t, pin := range in.TierPins {
		if pin != "" && strings.EqualFold(pin, id) {
			return t
		}
	}
	return TierOf(id, "", nil)
}

// upgradeModel moves a resumed conversation to a stronger model when model
// selection is automatic and the new task recommends a higher tier than the
// conversation's model has: a conversation that began with small talk on
// the fast model is not stuck there for the hard task that follows. The
// model is never lowered inside a conversation. It reports whether d was
// set.
func upgradeModel(in Input, exhausted func(string) bool, d *Decision) bool {
	if !in.ModelAuto || !in.ModelEnabled || in.Class.Ambiguous {
		return false
	}
	want := in.Class.RecommendedModelTier
	if want == "" {
		want = config.TierBalanced
	}
	have := modelTier(in, in.SessionModel)
	if tierRank[want] <= tierRank[have] {
		return false
	}
	m, note, err := pickModel(in, exhausted)
	if err != nil || m == "" || strings.EqualFold(m, in.SessionModel) || tierRank[modelTier(in, m)] <= tierRank[have] {
		return false
	}
	d.Model, d.ModelSource = m, "auto"
	d.Notes = append(d.Notes, fmt.Sprintf("this %s task needs a %s model: the conversation moves up from %s (%s)", CategoryLabel(in.Class.TaskCategory), want, in.SessionModel, have))
	if note != "" {
		d.Notes = append(d.Notes, note)
	}
	return true
}

// pickModel selects a model for the recommended tier: the configured tier
// pin, else the first listed model of that tier, falling back across tiers
// only to models the account lists and whose quota is not exhausted.
func pickModel(in Input, exhausted func(string) bool) (string, string, error) {
	tier := in.Class.RecommendedModelTier
	if tier == "" {
		tier = config.TierBalanced
	}
	catKnown := in.Catalog != nil && len(in.Catalog.Models) > 0
	if !catKnown {
		return pickPinned(in, tier, exhausted)
	}
	var skipped []string
	for _, t := range tierFallback[tier] {
		var cands []string
		if pin := in.TierPins[t]; pin != "" && in.Catalog.Has(pin) {
			cands = append(cands, pin)
		}
		cands = append(cands, tierCandidates(in.Catalog, t, in.Class.RecommendedEffort)...)
		for _, c := range cands {
			if exhausted(c) {
				skipped = append(skipped, c)
				continue
			}
			note := ""
			if len(skipped) > 0 {
				note = fmt.Sprintf("skipped %s (reported quota exhausted)", strings.Join(dedupe(skipped), ", "))
			}
			if t != tier {
				if note != "" {
					note += "; "
				}
				note += fmt.Sprintf("no available %s model, using a %s model", tier, t)
			}
			return c, note, nil
		}
	}
	if len(skipped) > 0 {
		return "", "", fmt.Errorf("%w: every model this account lists has exhausted its reported quota (%s); wait for the reset shown by `RO quota`", ErrNoModelAvailable, strings.Join(dedupe(skipped), ", "))
	}
	return in.Pinned, "", nil
}

// pickPinned chooses among configured tier pins when the CLI reports no
// model list: the pin of the recommended tier, falling back across tiers
// (reasoning → balanced → fast) when the reported quota of a pin's pool is
// exhausted. A tier without a pin uses the configured or CLI default model.
func pickPinned(in Input, tier string, exhausted func(string) bool) (string, string, error) {
	var skipped []string
	for _, t := range tierFallback[tier] {
		m, pinned := in.TierPins[t], true
		if m == "" {
			m, pinned = in.Pinned, false
		}
		if exhausted(m) {
			skipped = append(skipped, m)
			continue
		}
		var notes []string
		if len(skipped) > 0 {
			notes = append(notes, fmt.Sprintf("skipped %s (reported quota exhausted)", strings.Join(dedupe(skipped), ", ")))
			if t != tier {
				notes = append(notes, fmt.Sprintf("no available %s model, using a %s model", tier, t))
			}
		}
		if !pinned && in.Caps.ModelList {
			notes = append(notes, "model list unavailable: using the default model")
		}
		return m, strings.Join(notes, "; "), nil
	}
	return "", "", fmt.Errorf("%w: every configured model has exhausted its reported quota (%s); wait for the reset shown by `RO quota`", ErrNoModelAvailable, strings.Join(dedupe(skipped), ", "))
}

// ErrUnknownEffort is returned for an explicit effort that is not a
// recognized level.
var ErrUnknownEffort = errors.New("unknown effort level")

// NormalizeEffort returns the canonical spelling of an effort level
// ("High " → "high"). Unrecognized values are returned lower-cased.
func NormalizeEffort(s string) string { return strings.ToLower(strings.TrimSpace(s)) }

// resolveEffort validates an effort level against what the CLI and model
// support, lowering it to the nearest supported level. It returns "" when
// no supported level can be sent.
func resolveEffort(in Input, model, want string, explicit bool) (string, string) {
	if !in.Caps.EffortFlag {
		if explicit {
			return "", fmt.Sprintf("the %s CLI does not support --effort; effort %s not sent", in.Provider, want)
		}
		return "", ""
	}
	levels := normalizeLevels(in.Caps.EffortLevels)
	modelKnown := false
	if m := in.Catalog.Find(model); m != nil && len(m.Efforts) > 0 {
		levels, modelKnown = normalizeLevels(m.Efforts), true
	}
	if in.Caps.EffortPerModel && !modelKnown && !explicit {
		return "", "the selected model's effort levels are not reported; no effort sent"
	}
	if len(levels) == 0 {
		if explicit {
			return want, ""
		}
		return "", "the CLI does not list its effort levels; no effort sent"
	}
	if contains(levels, want) {
		return want, ""
	}
	got := nearestLower(levels, want)
	if got == "" {
		return "", fmt.Sprintf("effort %s is not supported (supported: %s); no effort sent", want, strings.Join(levels, ", "))
	}
	return got, fmt.Sprintf("effort %s is not supported here; using %s", want, got)
}

// tierCandidates returns the catalog models of tier t in listing order,
// except that models reporting support for the recommended effort come
// before models whose effort levels are reported without it. Models whose
// levels are not reported keep their place among the latter, so an
// unknown capability is never ranked as a confirmed one. Within each group,
// a model whose identifier names an effort variant closest to the
// recommended effort comes first ("-high" for a critical task, "-low" for a
// light one); identifiers without a variant count as medium.
func tierCandidates(c *Catalog, t, effort string) []string {
	var match, rest []string
	for _, m := range c.Models {
		if m.Tier != t {
			continue
		}
		if effort != "" && contains(m.Efforts, effort) {
			match = append(match, m.ID)
		} else {
			rest = append(rest, m.ID)
		}
	}
	if effort != "" {
		byVariant(match, effort)
		byVariant(rest, effort)
	}
	return append(match, rest...)
}

// byVariant stably orders ids by how far their variant effort is from want.
func byVariant(ids []string, want string) {
	w := effortIndex(want)
	if w < 0 {
		return
	}
	dist := func(id string) int {
		v := effortIndex(variantEffort(id))
		if v < 0 {
			v = effortIndex("medium")
		}
		if v > w {
			return v - w
		}
		return w - v
	}
	sort.SliceStable(ids, func(i, j int) bool { return dist(ids[i]) < dist(ids[j]) })
}

func effortIndex(level string) int {
	for i, k := range provider.KnownEffortLevels {
		if k == level {
			return i
		}
	}
	return -1
}

// modelEvidence explains the model choice with the facts it rests on.
func modelEvidence(in Input, d Decision) []string {
	if d.Model == "" {
		if in.Catalog == nil || len(in.Catalog.Models) == 0 {
			return []string{"no account-scoped model list for " + in.Provider + "; the CLI's default model applies"}
		}
		return nil
	}
	var out []string
	if m := in.Catalog.Find(d.Model); m != nil {
		when := ""
		if !in.Catalog.CheckedAt.IsZero() {
			when = " at " + in.Catalog.CheckedAt.Local().Format("Jan 02 15:04")
		}
		out = append(out, fmt.Sprintf("%s is listed by `%s` for this account%s", m.ID, in.Catalog.Source, when))
		if d.ModelSource == "auto" && m.Tier != "" {
			src := m.TierSource
			if src == "" {
				src = "heuristic"
			}
			out = append(out, fmt.Sprintf("tier %s (%s) for a %s task", m.Tier, src, in.Class.RecommendedModelTier))
		}
	} else if in.Catalog == nil || len(in.Catalog.Models) == 0 {
		out = append(out, fmt.Sprintf("%s is not verified against an account model list (%s has none); the CLI validates it", d.Model, in.Provider))
	}
	return out
}

// effortEvidence explains where the support of the chosen effort is known
// from.
func effortEvidence(in Input, model, eff string) string {
	if eff == "" {
		return ""
	}
	if m := in.Catalog.Find(model); m != nil && contains(m.Efforts, eff) {
		return fmt.Sprintf("effort %s is reported for %s by `%s`", eff, m.ID, in.Catalog.Source)
	}
	if contains(in.Caps.EffortLevels, eff) {
		return fmt.Sprintf("effort %s is documented for --effort by the %s CLI", eff, in.Provider)
	}
	return fmt.Sprintf("effort %s was chosen explicitly; support is not listed", eff)
}

func normalizeLevels(levels []string) []string {
	out := make([]string, 0, len(levels))
	for _, l := range levels {
		if l = NormalizeEffort(l); l != "" {
			out = append(out, l)
		}
	}
	return out
}

// nearestLower returns the highest supported level at or below want, else
// the lowest supported level above it. An unrecognized want has no place
// in the order and yields "" (never a silent drop to the lowest level).
func nearestLower(levels []string, want string) string {
	idx := effortIndex
	w := idx(want)
	if w < 0 {
		return ""
	}
	best, bestIdx := "", -1
	for _, l := range levels {
		if i := idx(l); i >= 0 && i <= w && i > bestIdx {
			best, bestIdx = l, i
		}
	}
	if best != "" {
		return best
	}
	// Nothing lower: use the lowest supported level above.
	bestIdx = len(provider.KnownEffortLevels)
	for _, l := range levels {
		if i := idx(l); i >= 0 && i < bestIdx {
			best, bestIdx = l, i
		}
	}
	return best
}

func contains(list []string, s string) bool {
	for _, x := range list {
		if x == s {
			return true
		}
	}
	return false
}

func dedupe(s []string) []string {
	seen := map[string]bool{}
	var out []string
	for _, x := range s {
		if !seen[x] {
			seen[x] = true
			out = append(out, x)
		}
	}
	return out
}

func modelIDs(c *Catalog) string {
	var ids []string
	for _, m := range c.Models {
		ids = append(ids, m.ID)
	}
	return strings.Join(ids, ", ")
}

// Summary renders the [RO ROUTER] block.
func (d Decision) Summary() []string {
	model := d.Model
	if model == "" {
		model = "CLI default"
	}
	effort := d.Effort
	if effort == "" {
		effort = "not set"
	}
	lines := []string{
		"Task       : " + CategoryLabel(d.Class.TaskCategory),
		"Complexity : " + titleCase(d.Class.Complexity),
		"Model      : " + model + " (" + d.ModelSource + ")",
		"Effort     : " + titleCase(effort) + " (" + d.EffortSource + ")",
		"Routing    : " + strings.ToUpper(d.Mode),
	}
	if d.Reason != "" {
		lines = append(lines, "Reason     : "+d.Reason)
	}
	for _, n := range d.Notes {
		lines = append(lines, "Note       : "+n)
	}
	for _, e := range d.Evidence {
		lines = append(lines, "Evidence   : "+e)
	}
	return lines
}

func titleCase(s string) string {
	if s == "" {
		return s
	}
	return strings.ToUpper(s[:1]) + s[1:]
}
