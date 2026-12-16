package router

import (
	"fmt"
	"sort"
	"strings"

	"github.com/RidTheWann/ROrchestrator/internal/config"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
)

// ScoreFactor records one transparent, additive component of an eligible
// candidate's preference score.
type ScoreFactor struct {
	Source string `json:"source"`
	Delta  int    `json:"delta"`
	Reason string `json:"reason"`
}

// CandidateEval captures the hard eligibility check and optional preference
// score of one provider candidate.
type CandidateEval struct {
	Provider       string        `json:"provider"`
	Eligible       bool          `json:"eligible"`
	Status         string        `json:"status"` // ELIGIBLE | INELIGIBLE
	Installed      bool          `json:"installed"`
	Enabled        bool          `json:"enabled"`
	AuthState      string        `json:"auth_state"`
	QuotaState     string        `json:"quota_state,omitempty"`
	IneligibleWhy  []string      `json:"ineligible_reasons,omitempty"`
	Score          int           `json:"score,omitempty"`
	ScoreApplied   bool          `json:"score_applied,omitempty"`
	ScoreBreakdown []ScoreFactor `json:"score_breakdown,omitempty"`
	Notes          []string      `json:"notes,omitempty"`
}

// ProviderDecisionReport is the structured, explainable report of a provider
// selection decision.
type ProviderDecisionReport struct {
	TaskLabel         string          `json:"task_label"`
	TaskType          string          `json:"task_type"`
	Profile           string          `json:"profile"`
	Complexity        string          `json:"complexity"`
	Risk              string          `json:"risk"`
	SecuritySensitive bool            `json:"security_sensitive,omitempty"`
	Strategy          string          `json:"strategy"`
	Candidates        []CandidateEval `json:"candidates"`
	SelectedProvider  string          `json:"selected_provider"`
	SelectionReasons  []string        `json:"selection_reasons"`
	Alternatives      []string        `json:"alternatives,omitempty"`
	DecisionSources   []string        `json:"decision_sources"`
	HistoryNote       string          `json:"history_note,omitempty"`
	ReviewNote        string          `json:"review_note,omitempty"`
}

// TaskLabel returns a human-readable label for a classification.
func TaskLabel(c Classification) string {
	switch c.Type {
	case TypeQuestion:
		if c.Complexity == Low {
			return "Simple Question"
		}
		return "Codebase Analysis"
	case TypeBugfix:
		if c.Profile == ProfileComplex || c.Profile == ProfileCritical || c.Profile == ProfileExtreme {
			return "Complex Debugging"
		}
		return "Bugfix"
	case TypeFeature:
		if c.Complexity == High {
			return "Complex Feature"
		}
		return "Feature Implementation"
	case TypeRefactor:
		return "Refactoring"
	case TypeArchitecture:
		return "Architecture"
	case TypeReview:
		return "Code Review"
	case TypeTest:
		return "Testing"
	case TypeDocs:
		return "Documentation"
	default:
		return titleWord(c.Type)
	}
}

// Summary renders the human-readable [RO PROVIDER ROUTER] block.
func (r *ProviderDecisionReport) Summary() []string {
	if r == nil {
		return nil
	}
	lines := []string{
		"Task          : " + r.TaskLabel,
		"Profile       : " + titleWord(r.Profile),
		"Complexity    : " + titleWord(r.Complexity),
		"Risk          : " + titleWord(r.Risk),
		"Strategy      : " + r.Strategy,
	}
	if len(r.Candidates) > 0 {
		lines = append(lines, "Candidates:")
		for _, c := range r.Candidates {
			line := fmt.Sprintf("  %-12s : %s", c.Provider, c.Status)
			if c.Eligible && c.ScoreApplied {
				line += fmt.Sprintf(" (score %d)", c.Score)
			} else if !c.Eligible && len(c.IneligibleWhy) > 0 {
				line += " (" + strings.Join(c.IneligibleWhy, "; ") + ")"
			}
			lines = append(lines, line)
			if c.Eligible && c.ScoreApplied && len(c.ScoreBreakdown) > 0 {
				parts := make([]string, 0, len(c.ScoreBreakdown))
				for _, f := range c.ScoreBreakdown {
					sign := "+"
					if f.Delta < 0 {
						sign = ""
					}
					parts = append(parts, fmt.Sprintf("%s %s%d", f.Reason, sign, f.Delta))
				}
				lines = append(lines, "    score      : "+strings.Join(parts, "; "))
			}
		}
	}
	if r.SelectedProvider != "" {
		lines = append(lines, "Selected Provider : "+r.SelectedProvider)
	}
	if len(r.SelectionReasons) > 0 {
		lines = append(lines, "Reason:")
		for _, why := range r.SelectionReasons {
			lines = append(lines, "  - "+why)
		}
	}
	if len(r.Alternatives) > 0 {
		lines = append(lines, "Alternative:")
		for _, alt := range r.Alternatives {
			lines = append(lines, "  - "+alt)
		}
	}
	if len(r.DecisionSources) > 0 {
		lines = append(lines, "Decision Source:")
		for _, src := range r.DecisionSources {
			lines = append(lines, "  - "+src)
		}
	}
	if r.HistoryNote != "" {
		lines = append(lines, "History       : "+r.HistoryNote)
	}
	if r.ReviewNote != "" {
		lines = append(lines, "Review        : "+r.ReviewNote)
	}
	return lines
}

// OneLine returns a compact single-line summary for stage progress output.
func (r *ProviderDecisionReport) OneLine() string {
	if r == nil {
		return ""
	}
	var cands []string
	for _, c := range r.Candidates {
		if c.Eligible && c.ScoreApplied {
			cands = append(cands, fmt.Sprintf("%s=%s(%d)", c.Provider, c.Status, c.Score))
		} else {
			cands = append(cands, fmt.Sprintf("%s=%s", c.Provider, c.Status))
		}
	}
	msg := fmt.Sprintf("%s (%s)", r.SelectedProvider, r.Strategy)
	if len(cands) > 0 {
		msg += " · " + strings.Join(cands, ", ")
	}
	if len(r.SelectionReasons) > 0 {
		msg += " · " + r.SelectionReasons[0]
	}
	return msg
}

type evalOptions struct {
	Permission      string
	RequireResume   bool
	RequireModel    bool
	RequireEffort   bool
	ExtraCaps       []string
	SessionProvider string
	Explicit        bool // true for explicit --agent or pinned routing_mode
}

func selectProvider(in Input, c Classification, perm, mode string, cfg *config.Config) (*ProviderDecisionReport, error) {
	ps := cfg.Router.ProviderSelection
	strategy := ps.Strategy
	if strategy == "" {
		strategy = config.ProviderStrategyIntelligent
	}
	priority := effectivePriority(ps.Priority, in.Providers)

	report := &ProviderDecisionReport{
		TaskLabel:         TaskLabel(c),
		TaskType:          c.Type,
		Profile:           c.Profile,
		Complexity:        c.Complexity,
		Risk:              c.Risk,
		SecuritySensitive: c.SecuritySensitive,
		DecisionSources:   []string{"Local task classification", "Provider capability detection", "User configuration"},
	}

	// Build normalized candidate list in deterministic order.
	availByName := map[string]Availability{}
	for _, a := range in.Providers {
		availByName[a.Name] = a
	}
	orderedNames := make([]string, 0, len(priority))
	for _, n := range priority {
		if _, ok := availByName[n]; ok {
			orderedNames = append(orderedNames, n)
		}
	}
	if in.Agent != "" {
		if _, ok := availByName[in.Agent]; !ok {
			availByName[in.Agent] = Availability{Name: in.Agent}
			orderedNames = append(orderedNames, in.Agent)
		}
	}
	if in.SessionProvider != "" {
		if _, ok := availByName[in.SessionProvider]; !ok {
			availByName[in.SessionProvider] = Availability{Name: in.SessionProvider}
			orderedNames = append(orderedNames, in.SessionProvider)
		}
	}

	// Detect explicit conflict between --agent and --session ownership.
	if in.SessionProvider != "" && in.Agent != "" && in.Agent != in.SessionProvider {
		report.Strategy = "Session Affinity"
		return report, fmt.Errorf("session belongs to provider %s, but --agent %s was requested (sessions are never resumed across providers)", in.SessionProvider, in.Agent)
	}

	// Determine whether selection is explicit, session-locked, manual, or automatic.
	explicitTarget := ""
	explicitReason := ""
	switch {
	case in.Agent != "":
		explicitTarget = in.Agent
		explicitReason = "provider chosen explicitly with --agent"
		report.Strategy = "Explicit Override"
	case in.SessionProvider != "":
		explicitTarget = in.SessionProvider
		explicitReason = fmt.Sprintf("preserving session affinity with %s", in.SessionProvider)
		report.Strategy = "Session Affinity"
		report.DecisionSources = append(report.DecisionSources, "Session ownership")
	case mode == config.ModeClaude || mode == config.ModeAntigravity:
		explicitTarget = mode
		explicitReason = "routing mode " + mode
		report.Strategy = "Pinned Mode (" + mode + ")"
	case mode == config.ModeManual:
		report.Strategy = "Manual"
		for _, name := range orderedNames {
			ev := evaluateCandidate(availByName[name], evalOptions{
				Permission:    perm,
				RequireResume: in.Requirements.RequireResume,
				RequireModel:  in.Requirements.RequireModelFlag,
				RequireEffort: in.Requirements.RequireEffortFlag,
				ExtraCaps:     in.Requirements.ExtraCapabilities,
			}, cfg)
			report.Candidates = append(report.Candidates, ev)
		}
		return report, fmt.Errorf("routing mode is manual: choose a provider with --agent claude|antigravity")
	}

	// Explicit or session-locked provider path.
	if explicitTarget != "" {
		extraCaps := append([]string(nil), in.Requirements.ExtraCapabilities...)
		reqResume := in.Requirements.RequireResume || in.SessionProvider != ""
		var targetEval CandidateEval
		found := false
		for _, name := range orderedNames {
			ev := evaluateCandidate(availByName[name], evalOptions{
				Permission:      perm,
				RequireResume:   reqResume,
				RequireModel:    in.Requirements.RequireModelFlag,
				RequireEffort:   in.Requirements.RequireEffortFlag,
				ExtraCaps:       extraCaps,
				SessionProvider: in.SessionProvider,
				Explicit:        name == explicitTarget,
			}, cfg)
			report.Candidates = append(report.Candidates, ev)
			if name == explicitTarget {
				targetEval, found = ev, true
			}
		}
		if !found || !targetEval.Eligible {
			detail := "not installed, enabled and authenticated"
			if found && len(targetEval.IneligibleWhy) > 0 {
				detail = strings.Join(targetEval.IneligibleWhy, "; ")
			}
			return report, fmt.Errorf("%w: %s is ineligible (%s; run `RO doctor`)", ErrNoProvider, explicitTarget, detail)
		}
		report.SelectedProvider = explicitTarget
		report.SelectionReasons = []string{
			explicitReason,
			"Native CLI is installed and authenticated",
			fmt.Sprintf("Required %s execution capabilities are verified", permLabel(perm)),
		}
		report.SelectionReasons = append(report.SelectionReasons, targetEval.Notes...)
		for _, ev := range report.Candidates {
			if ev.Provider != explicitTarget && ev.Eligible {
				report.Alternatives = append(report.Alternatives, ev.Provider)
			}
		}
		return report, nil
	}

	// Automatic routing path.
	switch strategy {
	case config.ProviderStrategyPriority:
		report.Strategy = "Priority Auto"
	case config.ProviderStrategyDefault:
		report.Strategy = "Default Auto"
	default:
		report.Strategy = "Intelligent Auto"
	}

	extraCaps := mergeStrings(ps.RequireCapabilities, in.Requirements.ExtraCapabilities)
	evals := make([]CandidateEval, 0, len(orderedNames))
	var eligibleIdx []int
	quotaObserved := false
	historyUsed := false
	var insufficientHist []string

	minObs := ps.History.MinObservations
	if minObs <= 0 {
		minObs = 5
	}

	for _, name := range orderedNames {
		a := availByName[name]
		if a.QuotaLevel != "" && a.QuotaLevel != QuotaUnknown && a.QuotaLevel != QuotaUnsupported {
			quotaObserved = true
		}
		ev := evaluateCandidate(a, evalOptions{
			Permission:      perm,
			RequireResume:   in.Requirements.RequireResume,
			RequireModel:    in.Requirements.RequireModelFlag,
			RequireEffort:   in.Requirements.RequireEffortFlag,
			ExtraCaps:       extraCaps,
			SessionProvider: in.SessionProvider,
			Explicit:        false,
		}, cfg)
		if ev.Eligible {
			eligibleIdx = append(eligibleIdx, len(evals))
		}
		evals = append(evals, ev)
	}
	// A history bonus only compares providers that all have enough local
	// runs: otherwise the provider used first would keep every task just
	// because the other one was never observed. Penalties always apply.
	compareHist := true
	for _, i := range eligibleIdx {
		if h := availByName[evals[i].Provider].History; h == nil || h.Observations < minObs {
			compareHist = false
		}
	}
	for _, i := range eligibleIdx {
		name := evals[i].Provider
		usedHist, histNote := scoreCandidate(&evals[i], availByName[name], c, cfg, strategy, priority, minObs, compareHist)
		if usedHist {
			historyUsed = true
		} else if histNote != "" {
			insufficientHist = append(insufficientHist, name+": "+histNote)
		}
	}
	report.Candidates = evals

	if quotaObserved {
		report.DecisionSources = append(report.DecisionSources, "Reported provider quota")
	}
	if strategy == config.ProviderStrategyIntelligent && ps.History.Enabled {
		if historyUsed {
			report.DecisionSources = append(report.DecisionSources, "Local historical metrics")
		} else if len(insufficientHist) > 0 {
			report.HistoryNote = fmt.Sprintf("not applied (insufficient local observations; need %d+ runs: %s)", minObs, strings.Join(insufficientHist, ", "))
		}
	}

	if len(eligibleIdx) == 0 {
		var reasons []string
		for _, ev := range evals {
			if len(ev.IneligibleWhy) > 0 {
				reasons = append(reasons, fmt.Sprintf("%s: %s", ev.Provider, strings.Join(ev.IneligibleWhy, ", ")))
			}
		}
		if len(reasons) == 0 {
			return report, fmt.Errorf("%w: install and sign in to Claude Code (`claude`) or Antigravity (`agy`); run `RO doctor`", ErrNoProvider)
		}
		return report, fmt.Errorf("%w: no eligible provider (%s); run `RO doctor`", ErrNoProvider, strings.Join(reasons, "; "))
	}

	if strategy == config.ProviderStrategyIntelligent && ps.Balance {
		balanceLoad(evals, eligibleIdx, availByName, c, ps.TaskPreferences)
	}

	// Rank eligible candidates deterministically:
	// 1. Higher preference score
	// 2. Configured priority order
	// 3. Alphabetical provider name
	prioRank := map[string]int{}
	for i, n := range priority {
		prioRank[n] = i
	}
	sort.SliceStable(eligibleIdx, func(i, j int) bool {
		a, b := evals[eligibleIdx[i]], evals[eligibleIdx[j]]
		if a.Score != b.Score {
			return a.Score > b.Score
		}
		ra, rb := prioRank[a.Provider], prioRank[b.Provider]
		if ra != rb {
			return ra < rb
		}
		return a.Provider < b.Provider
	})

	winner := evals[eligibleIdx[0]]
	report.SelectedProvider = winner.Provider
	for _, idx := range eligibleIdx[1:] {
		report.Alternatives = append(report.Alternatives, evals[idx].Provider)
	}

	// Build factual, honest selection reasons from what actually decided the winner.
	if len(eligibleIdx) == 1 {
		report.SelectionReasons = append(report.SelectionReasons, "Only eligible provider passing all availability, authentication, capability, and quota checks")
	} else {
		for _, f := range winner.ScoreBreakdown {
			if f.Delta != 0 {
				report.SelectionReasons = append(report.SelectionReasons, fmt.Sprintf("%s (%+d)", f.Reason, f.Delta))
			}
		}
	}
	report.SelectionReasons = append(report.SelectionReasons,
		"Native CLI is installed and authenticated",
		fmt.Sprintf("Required %s execution capabilities are verified", permLabel(perm)),
	)
	if c.SecuritySensitive {
		report.SelectionReasons = append(report.SelectionReasons, "Security-sensitive task: verified authentication and permission enforcement confirmed")
	}
	return report, nil
}

// evaluateCandidate runs hard eligibility gates. Every failing check is
// recorded so diagnostics are complete and honest.
func evaluateCandidate(a Availability, opts evalOptions, cfg *config.Config) CandidateEval {
	ev := CandidateEval{
		Provider:   a.Name,
		Installed:  a.Installed,
		Enabled:    a.Enabled,
		AuthState:  a.Auth.Label(),
		QuotaState: a.QuotaLevel,
	}
	if a.QuotaLevel == "" {
		ev.QuotaState = "UNKNOWN"
	}

	if !a.Enabled {
		ev.IneligibleWhy = append(ev.IneligibleWhy, "disabled in configuration")
	}
	if !a.Installed {
		ev.IneligibleWhy = append(ev.IneligibleWhy, "native CLI is not installed")
	}
	if a.BlockingErr != "" {
		ev.IneligibleWhy = append(ev.IneligibleWhy, a.BlockingErr)
	}

	// Authentication check: unknown auth is NEVER treated as confirmed availability.
	if a.Installed && a.Enabled {
		switch a.Auth {
		case provider.AuthOK:
			// verified
		case provider.AuthUnknown, "":
			msg := "authentication status is unknown (not verified as authenticated)"
			if a.AuthDetail != "" {
				msg += ": " + a.AuthDetail
			}
			ev.IneligibleWhy = append(ev.IneligibleWhy, msg)
		case provider.AuthMissing:
			ev.IneligibleWhy = append(ev.IneligibleWhy, "not authenticated")
		case provider.AuthExpired:
			ev.IneligibleWhy = append(ev.IneligibleWhy, "authentication expired")
		case provider.AuthNotIsolated:
			ev.IneligibleWhy = append(ev.IneligibleWhy, "account is not isolated")
		default:
			ev.IneligibleWhy = append(ev.IneligibleWhy, fmt.Sprintf("authentication unavailable (%s)", a.Auth.Label()))
		}
	}

	// Capability check: unknown capabilities are NEVER treated as confirmed availability.
	if a.Installed {
		if a.Capabilities == nil || !a.Capabilities.Detected {
			ev.IneligibleWhy = append(ev.IneligibleWhy, "CLI capabilities unknown (not detected)")
		} else {
			caps := a.Capabilities
			if !caps.Headless || !caps.StreamJSON {
				ev.IneligibleWhy = append(ev.IneligibleWhy, "CLI does not support required headless stream-json execution")
			}
			if opts.Permission != "" && !caps.SupportsPermission(opts.Permission) {
				ev.IneligibleWhy = append(ev.IneligibleWhy, fmt.Sprintf("CLI does not support required %s permission mode", opts.Permission))
			}
			if opts.RequireResume && !caps.Resume {
				ev.IneligibleWhy = append(ev.IneligibleWhy, "CLI does not support native session resume")
			}
			if opts.RequireModel && !caps.ModelSelection {
				ev.IneligibleWhy = append(ev.IneligibleWhy, "CLI does not support --model selection")
			}
			if opts.RequireEffort && !caps.Effort {
				ev.IneligibleWhy = append(ev.IneligibleWhy, "CLI does not support --effort selection")
			}
			for _, capName := range opts.ExtraCaps {
				if !caps.HasCapability(capName) {
					ev.IneligibleWhy = append(ev.IneligibleWhy, fmt.Sprintf("CLI lacks required capability %q", capName))
				}
			}
		}
	}

	// Session ownership check.
	if opts.SessionProvider != "" && a.Name != opts.SessionProvider {
		ev.IneligibleWhy = append(ev.IneligibleWhy, fmt.Sprintf("session belongs to %s (session affinity preserved)", opts.SessionProvider))
	}

	// Quota check: only verified CLI-reported exhaustion blocks automatic selection.
	// Unknown or stale quota is never treated as exhausted.
	quotaAware := cfg == nil || cfg.ProviderConfig(a.Name).QuotaAwareRouting
	if quotaAware && a.QuotaLevel == QuotaExhausted {
		if opts.Explicit {
			note := "reported quota is exhausted (proceeding due to explicit provider selection)"
			if a.QuotaDetail != "" {
				note += ": " + a.QuotaDetail
			}
			ev.Notes = append(ev.Notes, note)
		} else {
			msg := "reported quota is exhausted"
			if a.QuotaDetail != "" {
				msg += " (" + a.QuotaDetail + ")"
			}
			ev.IneligibleWhy = append(ev.IneligibleWhy, msg)
		}
	}

	ev.Eligible = len(ev.IneligibleWhy) == 0
	if ev.Eligible {
		ev.Status = StatusEligible
	} else {
		ev.Status = StatusIneligible
	}
	return ev
}

// scoreCandidate computes a transparent, deterministic preference score for an
// eligible candidate. Returns whether historical data was applied and an
// optional note when history was insufficient.
// With compareHist false (another eligible provider lacks enough local
// runs) only historical penalties are applied, never bonuses.
func scoreCandidate(ev *CandidateEval, a Availability, c Classification, cfg *config.Config, strategy string, priority []string, minObs int, compareHist bool) (bool, string) {
	ev.ScoreApplied = true
	add := func(source string, delta int, reason string) {
		ev.Score += delta
		ev.ScoreBreakdown = append(ev.ScoreBreakdown, ScoreFactor{Source: source, Delta: delta, Reason: reason})
	}

	// Priority baseline applies in all automatic strategies.
	rank := indexOf(priority, a.Name)
	if rank >= 0 {
		pts := 10 - rank*2
		if pts < 2 {
			pts = 2
		}
		add("priority", pts, fmt.Sprintf("configured provider priority #%d", rank+1))
	}

	if strategy == config.ProviderStrategyPriority {
		return false, ""
	}

	// Configured general.default_provider retains its precedence over priority order.
	if dp := cfg.General.DefaultProvider; dp != "" && dp != "auto" && dp == a.Name {
		add("default_provider", 20, "matches general.default_provider="+dp)
	}

	if strategy == config.ProviderStrategyDefault {
		return false, ""
	}

	// Intelligent strategy: configurable task & profile preferences.
	prefs := cfg.Router.ProviderSelection.TaskPreferences
	if len(prefs) > 0 {
		if c.SecuritySensitive && prefs["security"] == a.Name {
			add("task_preference", 45, "matches configured security task preference")
		} else if prefs[c.Type] == a.Name {
			add("task_preference", 40, fmt.Sprintf("matches configured %s task preference", c.Type))
		}
		if prefs[c.Profile] == a.Name {
			add("profile_preference", 30, fmt.Sprintf("matches configured %s profile preference", c.Profile))
		}
	}
	// Balanced routing: built-in preferences for the keys you set none for.
	if cfg.Router.ProviderSelection.Balance {
		if key, want := balancedPreference(c, prefs); want == a.Name {
			add("balance", 25, fmt.Sprintf("balanced routing: %s tasks go to %s (router.provider_selection.balance)", key, want))
		}
	}

	// Quota adjustment: low reported quota receives a transparent penalty;
	// available, unknown, stale, and unsupported stay neutral (0).
	if cfg.ProviderConfig(a.Name).QuotaAwareRouting && a.QuotaLevel == QuotaLow {
		reason := "reported quota is low"
		if a.QuotaDetail != "" {
			reason += " (" + a.QuotaDetail + ")"
		}
		add("quota", -15, reason)
	}

	// Optional local historical performance adjustment (strictly gated by minObs).
	if !cfg.Router.ProviderSelection.History.Enabled {
		return false, ""
	}
	if a.History == nil || a.History.Observations < minObs {
		obs := 0
		if a.History != nil {
			obs = a.History.Observations
		}
		return false, fmt.Sprintf("%d/%d", obs, minObs)
	}

	histDelta := 0
	var histFactors []ScoreFactor
	// The success rate on this type of task is used once it has enough
	// observations of its own; otherwise the rate over all tasks.
	obs, succ, scope := a.History.Observations, a.History.Successes, ""
	if a.History.TaskObservations >= minObs && c.Type != "" {
		obs, succ, scope = a.History.TaskObservations, a.History.TaskSuccesses, c.Type+" "
	}
	sr := float64(succ) / float64(obs)
	switch {
	case sr >= 0.90:
		histDelta += 5
		histFactors = append(histFactors, ScoreFactor{
			Source: "history", Delta: 5,
			Reason: fmt.Sprintf("local %sexecution success rate %.0f%% (%d/%d runs)", scope, sr*100, succ, obs),
		})
	case sr < 0.50:
		histDelta -= 10
		histFactors = append(histFactors, ScoreFactor{
			Source: "history", Delta: -10,
			Reason: fmt.Sprintf("low local %sexecution success rate %.0f%% (%d/%d runs)", scope, sr*100, succ, obs),
		})
	case sr < 0.75:
		histDelta -= 5
		histFactors = append(histFactors, ScoreFactor{
			Source: "history", Delta: -5,
			Reason: fmt.Sprintf("reduced local %sexecution success rate %.0f%% (%d/%d runs)", scope, sr*100, succ, obs),
		})
	}

	if a.History.VerifiedRuns >= minObs {
		vr := float64(a.History.VerificationPasses) / float64(a.History.VerifiedRuns)
		switch {
		case vr >= 0.85:
			histDelta += 5
			histFactors = append(histFactors, ScoreFactor{
				Source: "history", Delta: 5,
				Reason: fmt.Sprintf("local verification pass rate %.0f%% (%d/%d verified)", vr*100, a.History.VerificationPasses, a.History.VerifiedRuns),
			})
		case vr < 0.60:
			histDelta -= 5
			histFactors = append(histFactors, ScoreFactor{
				Source: "history", Delta: -5,
				Reason: fmt.Sprintf("low local verification pass rate %.0f%% (%d/%d verified)", vr*100, a.History.VerificationPasses, a.History.VerifiedRuns),
			})
		}
	}

	switch {
	case a.History.RecentFailureStreak >= 3:
		histDelta -= 10
		histFactors = append(histFactors, ScoreFactor{
			Source: "history", Delta: -10,
			Reason: fmt.Sprintf("recent failure streak (%d consecutive errors)", a.History.RecentFailureStreak),
		})
	case a.History.RecentFailureStreak == 2:
		histDelta -= 5
		histFactors = append(histFactors, ScoreFactor{
			Source: "history", Delta: -5,
			Reason: "recent failure streak (2 consecutive errors)",
		})
	}

	if !compareHist {
		// Keep only the penalties: the other provider has no comparable
		// record, so a bonus would be unfair even when a penalty offsets it.
		var kept []ScoreFactor
		histDelta = 0
		for _, f := range histFactors {
			if f.Delta < 0 {
				kept = append(kept, f)
				histDelta += f.Delta
			}
		}
		histFactors = kept
	}
	// Clamp cumulative historical adjustment to [-15, +10] to avoid noisy swings.
	if histDelta > 10 {
		diff := histDelta - 10
		histDelta = 10
		histFactors = append(histFactors, ScoreFactor{Source: "history", Delta: -diff, Reason: "historical bonus capped at +10"})
	} else if histDelta < -15 {
		diff := -15 - histDelta
		histDelta = -15
		histFactors = append(histFactors, ScoreFactor{Source: "history", Delta: diff, Reason: "historical penalty capped at -15"})
	}
	for _, f := range histFactors {
		add(f.Source, f.Delta, f.Reason)
	}
	if !compareHist && len(histFactors) == 0 {
		return false, fmt.Sprintf("bonus withheld until every provider has %d+ runs", minObs)
	}
	return true, ""
}

// balancedDefaults are the built-in task preferences of balanced routing,
// by classification key. They only spread the work: they say nothing about
// which provider is better, and a task_preferences entry for the same key
// replaces them.
var balancedDefaults = map[string]string{
	"security":       "claude",
	ProfileExtreme:   "claude",
	ProfileCritical:  "claude",
	ProfileComplex:   "claude",
	TypeQuestion:     "antigravity",
	TypeDocs:         "antigravity",
	TypeTest:         "antigravity",
	TypeArchitecture: "claude",
}

// balanceKeys are the classification keys balanced routing looks up, most
// specific first.
func balanceKeys(c Classification) []string {
	keys := []string{c.Profile, c.Type}
	if c.SecuritySensitive {
		keys = append([]string{"security"}, keys...)
	}
	return keys
}

// balancedPreference returns the balanced-routing key and provider for c,
// or "" when the user configured a preference for it or none applies.
func balancedPreference(c Classification, prefs map[string]string) (string, string) {
	for _, k := range balanceKeys(c) {
		if _, set := prefs[k]; set {
			return "", ""
		}
		if p, ok := balancedDefaults[k]; ok {
			return k, p
		}
	}
	return "", ""
}

// neutralTask reports whether neither the user nor balanced routing
// prefers a provider for c (for example an ordinary feature or bugfix).
func neutralTask(c Classification, prefs map[string]string) bool {
	for _, k := range balanceKeys(c) {
		if _, set := prefs[k]; set {
			return false
		}
		if _, ok := balancedDefaults[k]; ok {
			return false
		}
	}
	return true
}

// Load balancing: when one eligible provider handled more than
// loadShareLimit of the recent runs (at least loadMinRuns of them), every
// other eligible provider gets loadBonus. A neutral task (no preference
// for any provider) also goes to the provider with the fewest recent runs:
// it gets neutralBonus, enough to outweigh the priority order but not a
// history penalty or low quota.
const (
	loadMinRuns    = 6
	loadShareLimit = 0.6
	loadBonus      = 6
	neutralBonus   = 8
)

func balanceLoad(evals []CandidateEval, eligible []int, avail map[string]Availability, c Classification, prefs map[string]string) {
	if len(eligible) < 2 {
		return
	}
	total, top, leader := 0, 0, ""
	least := -1
	for _, i := range eligible {
		n := avail[evals[i].Provider].RecentRuns
		total += n
		if n > top {
			top, leader = n, evals[i].Provider
		}
		if least < 0 || n < least {
			least = n
		}
	}
	if top > least && neutralTask(c, prefs) {
		for _, i := range eligible {
			ev := &evals[i]
			if avail[ev.Provider].RecentRuns != least {
				continue
			}
			ev.Score += neutralBonus
			ev.ScoreBreakdown = append(ev.ScoreBreakdown, ScoreFactor{Source: "balance", Delta: neutralBonus,
				Reason: fmt.Sprintf("balanced routing: %s tasks have no preferred provider; %s has the fewest recent runs (%d vs %d)", c.Type, ev.Provider, least, top)})
		}
	}
	if total < loadMinRuns || float64(top) <= loadShareLimit*float64(total) {
		return
	}
	for _, i := range eligible {
		ev := &evals[i]
		if ev.Provider == leader {
			continue
		}
		ev.Score += loadBonus
		ev.ScoreBreakdown = append(ev.ScoreBreakdown, ScoreFactor{Source: "balance", Delta: loadBonus,
			Reason: fmt.Sprintf("load balance: %s handled %d of the last %d runs", leader, top, total)})
	}
}

// effectivePriority returns the deterministic provider priority list, adding
// any known providers not explicitly listed so future adapters are handled.
func effectivePriority(configured []string, avail []Availability) []string {
	base := configured
	if len(base) == 0 {
		base = []string{"claude", "antigravity"}
	}
	seen := map[string]bool{}
	out := make([]string, 0, len(base)+len(avail))
	for _, n := range base {
		if n != "" && !seen[n] {
			seen[n] = true
			out = append(out, n)
		}
	}
	var extra []string
	for _, a := range avail {
		if a.Name != "" && !seen[a.Name] {
			seen[a.Name] = true
			extra = append(extra, a.Name)
		}
	}
	sort.Strings(extra)
	return append(out, extra...)
}

func indexOf(list []string, target string) int {
	for i, s := range list {
		if s == target {
			return i
		}
	}
	return -1
}

func mergeStrings(a, b []string) []string {
	if len(a) == 0 && len(b) == 0 {
		return nil
	}
	seen := map[string]bool{}
	out := make([]string, 0, len(a)+len(b))
	for _, s := range append(append([]string(nil), a...), b...) {
		if s != "" && !seen[s] {
			seen[s] = true
			out = append(out, s)
		}
	}
	return out
}

func permLabel(perm string) string {
	if perm == "" {
		return provider.PermEdit
	}
	return perm
}

func titleWord(s string) string {
	if s == "" {
		return s
	}
	return strings.ToUpper(s[:1]) + s[1:]
}
