package router

import (
	"fmt"
	"sort"
	"strings"

	"github.com/RidTheWann/ROrchestrator/internal/config"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
)

// ReviewerInput configures capability-aware independent reviewer selection.
type ReviewerInput struct {
	// Primary is the provider that implemented (or drafted) the work being
	// reviewed. Independent review prefers an eligible provider other than Primary.
	Primary string
	// Explicit pins a specific reviewer provider (e.g. `RO review --agent claude`).
	Explicit string
	// RequireDifferent forbids falling back to Primary (e.g. `RO review --mode cross-agent`
	// or `RO plan --critique`).
	RequireDifferent bool
	// AllowSameProviderFallback permits falling back to Primary in a fresh,
	// read-only session when no other eligible read-only provider exists.
	AllowSameProviderFallback bool
	Providers                 []Availability
	Config                    *config.Config
}

// ReviewerDecision is the outcome of reviewer selection.
type ReviewerDecision struct {
	Reviewer     string                  `json:"reviewer"`
	CrossAgent   bool                    `json:"cross_agent"`
	FallbackSame bool                    `json:"fallback_same,omitempty"`
	Reason       string                  `json:"reason"`
	Report       *ProviderDecisionReport `json:"report,omitempty"`
}

// SelectReviewer chooses an eligible, read-only-capable reviewer provider.
// It preserves read-only restrictions, prefers a provider different from the
// implementation provider, and explains whenever a fallback or rejection occurs.
func SelectReviewer(in ReviewerInput) (ReviewerDecision, error) {
	cfg := in.Config
	if cfg == nil {
		cfg = config.Default()
	}
	ps := cfg.Router.ProviderSelection
	priority := effectivePriority(ps.Priority, in.Providers)

	availByName := map[string]Availability{}
	for _, a := range in.Providers {
		availByName[a.Name] = a
	}
	ordered := make([]string, 0, len(priority))
	for _, n := range priority {
		if _, ok := availByName[n]; ok {
			ordered = append(ordered, n)
		}
	}
	if in.Explicit != "" {
		if _, ok := availByName[in.Explicit]; !ok {
			availByName[in.Explicit] = Availability{Name: in.Explicit}
			ordered = append(ordered, in.Explicit)
		}
	}

	report := &ProviderDecisionReport{
		TaskLabel:       "Independent Review",
		TaskType:        TypeReview,
		Profile:         ProfileNormal,
		Complexity:      Medium,
		Risk:            Low,
		Strategy:        "Independent Review (read-only)",
		DecisionSources: []string{"Read-only capability verification", "Provider availability & auth", "User configuration"},
	}

	evals := make([]CandidateEval, 0, len(ordered))
	byName := map[string]CandidateEval{}
	for _, name := range ordered {
		ev := evaluateCandidate(availByName[name], evalOptions{
			Permission: provider.PermReadOnly,
			Explicit:   in.Explicit == name,
		}, cfg)
		evals = append(evals, ev)
		byName[name] = ev
	}
	report.Candidates = evals

	// Explicit --agent override for review.
	if in.Explicit != "" {
		ev := byName[in.Explicit]
		if !ev.Eligible {
			return ReviewerDecision{Report: report}, fmt.Errorf("%w: reviewer %s is ineligible for read-only review (%s)",
				ErrNoProvider, in.Explicit, strings.Join(ev.IneligibleWhy, "; "))
		}
		report.Strategy = "Explicit Reviewer Override"
		report.SelectedProvider = in.Explicit
		reason := fmt.Sprintf("reviewer %s selected explicitly (read-only verified)", in.Explicit)
		report.SelectionReasons = []string{reason}
		return ReviewerDecision{
			Reviewer:     in.Explicit,
			CrossAgent:   in.Primary != "" && in.Explicit != in.Primary,
			FallbackSame: in.Primary != "" && in.Explicit == in.Primary,
			Reason:       reason,
			Report:       report,
		}, nil
	}

	// Gather eligible read-only candidates, split into different-from-primary vs primary.
	var diffEligible []CandidateEval
	var primaryEval *CandidateEval
	var diffIneligible []string
	for _, ev := range evals {
		if ev.Provider == in.Primary && in.Primary != "" {
			cp := ev
			primaryEval = &cp
			continue
		}
		if ev.Eligible {
			diffEligible = append(diffEligible, ev)
		} else {
			diffIneligible = append(diffIneligible, fmt.Sprintf("%s: %s", ev.Provider, strings.Join(ev.IneligibleWhy, ", ")))
		}
	}

	// Honor configured review.reviewer if set and eligible (unless RequireDifferent forbids it).
	if pref := cfg.Review.Reviewer; pref != "" && pref != "auto" {
		if ev, ok := byName[pref]; ok && ev.Eligible && (!in.RequireDifferent || pref != in.Primary) {
			report.SelectedProvider = pref
			cross := in.Primary != "" && pref != in.Primary
			reason := fmt.Sprintf("reviewer %s selected via review.reviewer configuration (read-only verified)", pref)
			if !cross && in.Primary != "" {
				reason += " in a fresh, read-only session"
			}
			report.SelectionReasons = []string{reason}
			return ReviewerDecision{
				Reviewer:     pref,
				CrossAgent:   cross,
				FallbackSame: in.Primary != "" && pref == in.Primary,
				Reason:       reason,
				Report:       report,
			}, nil
		}
	}

	// Prefer an eligible provider different from the implementation provider.
	if len(diffEligible) > 0 {
		// Rank eligible different providers using review task preference, then priority.
		reviewPref := ps.TaskPreferences[TypeReview]
		prioRank := map[string]int{}
		for i, n := range priority {
			prioRank[n] = i
		}
		sort.SliceStable(diffEligible, func(i, j int) bool {
			a, b := diffEligible[i], diffEligible[j]
			if reviewPref != "" && reviewPref != "auto" {
				if (a.Provider == reviewPref) != (b.Provider == reviewPref) {
					return a.Provider == reviewPref
				}
			}
			if prioRank[a.Provider] != prioRank[b.Provider] {
				return prioRank[a.Provider] < prioRank[b.Provider]
			}
			return a.Provider < b.Provider
		})
		chosen := diffEligible[0].Provider
		report.SelectedProvider = chosen
		for _, alt := range diffEligible[1:] {
			report.Alternatives = append(report.Alternatives, alt.Provider)
		}
		reason := fmt.Sprintf("independent read-only reviewer %s selected (different from implementation provider %s)", chosen, in.Primary)
		if in.Primary == "" {
			reason = fmt.Sprintf("read-only reviewer %s selected", chosen)
		}
		if reviewPref == chosen {
			reason += "; matches configured review preference"
		}
		report.SelectionReasons = []string{reason}
		return ReviewerDecision{
			Reviewer:   chosen,
			CrossAgent: in.Primary != "" && chosen != in.Primary,
			Reason:     reason,
			Report:     report,
		}, nil
	}

	// No different eligible provider exists.
	if in.RequireDifferent || !in.AllowSameProviderFallback {
		detail := "no other provider is eligible for read-only review"
		if len(diffIneligible) > 0 {
			detail = strings.Join(diffIneligible, "; ")
		}
		if in.Primary != "" {
			return ReviewerDecision{Report: report}, fmt.Errorf("%w: cross-agent review needs an eligible read-only provider other than %s (%s)", ErrNoProvider, in.Primary, detail)
		}
		return ReviewerDecision{Report: report}, fmt.Errorf("%w: no eligible read-only reviewer (%s)", ErrNoProvider, detail)
	}

	if primaryEval != nil && primaryEval.Eligible {
		report.SelectedProvider = primaryEval.Provider
		whyOther := "no other provider is eligible for read-only review"
		if len(diffIneligible) > 0 {
			whyOther = strings.Join(diffIneligible, "; ")
		}
		reason := fmt.Sprintf("reviewer uses the same provider (%s) in a fresh, read-only session (%s)", primaryEval.Provider, whyOther)
		report.SelectionReasons = []string{reason}
		return ReviewerDecision{
			Reviewer:     primaryEval.Provider,
			CrossAgent:   false,
			FallbackSame: true,
			Reason:       reason,
			Report:       report,
		}, nil
	}

	var allWhy []string
	for _, ev := range evals {
		if len(ev.IneligibleWhy) > 0 {
			allWhy = append(allWhy, fmt.Sprintf("%s: %s", ev.Provider, strings.Join(ev.IneligibleWhy, ", ")))
		}
	}
	return ReviewerDecision{Report: report}, fmt.Errorf("%w: no provider supports read-only review (%s)", ErrNoProvider, strings.Join(allWhy, "; "))
}
