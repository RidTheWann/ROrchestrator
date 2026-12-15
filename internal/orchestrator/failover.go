package orchestrator

import (
	"errors"
	"fmt"
	"slices"
	"strings"

	"github.com/RidTheWann/ROrchestrator/internal/config"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/router"
)

// FailureCategory classifies why a provider invocation or verification failed
// so failover, metrics, and user reports never treat distinct failure classes
// as interchangeable.
type FailureCategory string

// Failure categories.
const (
	FailureNone                  FailureCategory = ""
	FailureUnavailableBeforeExec FailureCategory = "provider_unavailable"
	FailureAuth                  FailureCategory = "auth_failure"
	FailureTemporary             FailureCategory = "temporary_error"
	FailureRateLimitOrQuota      FailureCategory = "rate_limit_or_quota"
	FailureTaskExecution         FailureCategory = "execution_failure"
	FailureVerification          FailureCategory = "verification_failure"
	FailureCanceled              FailureCategory = "canceled"
	// FailureCrash is a crash of the provider CLI program itself (a runtime
	// panic or a fatal signal), before it produced a result.
	FailureCrash FailureCategory = "provider_crash"
)

// ClassifyFailure maps an invocation failure into a FailureCategory and a
// concise, user-facing explanation.
func ClassifyFailure(inv Invocation, ctxErr error) (FailureCategory, string) {
	if inv.Status == "ok" {
		return FailureNone, ""
	}
	if ctxErr != nil || inv.Status == "canceled" {
		return FailureCanceled, "execution canceled"
	}
	if inv.err != nil {
		switch {
		case errors.Is(inv.err, provider.ErrCrashed):
			return FailureCrash, "the provider CLI crashed"
		case errors.Is(inv.err, provider.ErrNotInstalled):
			return FailureUnavailableBeforeExec, "provider CLI is not installed"
		case errors.Is(inv.err, provider.ErrUnsupported):
			return FailureUnavailableBeforeExec, "provider CLI lacks a required capability"
		case errors.Is(inv.err, provider.ErrAuth), errors.Is(inv.err, provider.ErrNotIsolated):
			return FailureAuth, "provider authentication failure"
		}
	}
	low := strings.ToLower(inv.Error)
	for _, kw := range []string{
		"not logged in", "please log in", "authentication required",
		"invalid api key", "unauthorized", "401", "login required",
		"oauth token has expired", "not authenticated",
	} {
		if strings.Contains(low, kw) {
			return FailureAuth, "provider authentication failure"
		}
	}
	for _, kw := range []string{
		"rate limit", "rate_limit", "too many requests", "429",
		"quota exceeded", "usage limit", "exhausted its reported quota",
	} {
		if strings.Contains(low, kw) {
			return FailureRateLimitOrQuota, "rate-limit or quota restriction"
		}
	}
	if inv.err != nil && errors.Is(inv.err, provider.ErrUnavailable) {
		return FailureTemporary, "temporary provider unavailability"
	}
	for _, kw := range []string{
		"overloaded", "529", "service unavailable", "503", "502", "504",
		"capacity", "temporarily unavailable", "connection refused",
		"econnrefused", "network error", "timed out",
	} {
		if strings.Contains(low, kw) {
			return FailureTemporary, "temporary provider error"
		}
	}
	return FailureTaskExecution, "task execution failure"
}

// isFailoverEligibleCategory reports whether automatic provider failover is
// permitted for cat. Auth failures, generic execution failures, verification
// failures, and cancellations never trigger silent provider switching. A
// crash of the provider CLI program is eligible: it says nothing about the
// task, and failover still requires an unmodified workspace.
func isFailoverEligibleCategory(cat FailureCategory) bool {
	switch cat {
	case FailureUnavailableBeforeExec, FailureTemporary, FailureRateLimitOrQuota, FailureCrash:
		return true
	}
	return false
}

// pickFailoverProvider selects an alternate usable provider when the primary
// fails due to temporary unavailability, rate limits, or quota exhaustion.
// Never overrides an explicitly pinned provider (--agent, --account, or
// non-auto mode).
func (e *Engine) pickFailoverProvider(inv Invocation, opts RunOptions, avail []router.Availability, primary string) string {
	backup, _, _ := e.selectFailover(inv, opts, router.Decision{}, avail, primary, false, nil)
	return backup
}

// selectFailover evaluates whether automatic cross-provider failover is
// allowed and returns the highest-ranked eligible backup provider, the
// classified failure category, and a human-readable explanation.
func (e *Engine) selectFailover(
	inv Invocation,
	opts RunOptions,
	decision router.Decision,
	avail []router.Availability,
	primary string,
	resumed bool,
	attempted map[string]bool,
) (backup string, cat FailureCategory, reason string) {
	cat, catDesc := ClassifyFailure(inv, nil)
	if !e.Cfg.General.AutoFailover {
		return "", cat, "auto_failover is disabled"
	}
	if opts.Agent != "" || opts.Account != "" {
		return "", cat, "provider/account was explicitly selected"
	}
	if resumed || opts.SessionID != "" {
		return "", cat, "preserving session continuity (never switching providers on a resumed session)"
	}
	mode := opts.Mode
	if mode == "" {
		mode = e.Cfg.General.RoutingMode
	}
	switch mode {
	case "", config.ModeAuto, config.ModeCrossReview, "cross-agent":
	default:
		return "", cat, "routing mode " + mode + " does not permit automatic failover"
	}
	if !isFailoverEligibleCategory(cat) {
		return "", cat, fmt.Sprintf("%s does not trigger automatic failover", catDesc)
	}

	availByName := map[string]router.Availability{}
	for _, a := range avail {
		availByName[a.Name] = a
	}

	eligibleBackup := func(name string) bool {
		if name == "" || name == primary || attempted[name] {
			return false
		}
		a, ok := availByName[name]
		if !ok || !a.Usable() {
			return false
		}
		if decision.Permission != "" && a.Capabilities != nil && !a.Capabilities.SupportsPermission(decision.Permission) {
			return false
		}
		if e.Cfg.ProviderConfig(name).QuotaAwareRouting && a.QuotaLevel == router.QuotaExhausted {
			return false
		}
		return true
	}

	// Prefer ranked alternatives from the ProviderDecisionReport first.
	if decision.ProviderReport != nil {
		for _, alt := range decision.ProviderReport.Alternatives {
			if eligibleBackup(alt) {
				return alt, cat, fmt.Sprintf("%s on %s", catDesc, primary)
			}
		}
	}
	for _, a := range avail {
		if eligibleBackup(a.Name) {
			return a.Name, cat, fmt.Sprintf("%s on %s", catDesc, primary)
		}
	}
	return "", cat, "no eligible backup provider available"
}

// crashHint explains a crash of a provider CLI and how to continue.
func crashHint(name string, avail []router.Availability, crashed ...string) string {
	msg := fmt.Sprintf("the %s CLI program itself crashed; this is not an ROrchestrator error. Run that CLI directly (its --version, then a one-line headless prompt) to reproduce, and update or reinstall it", name)
	for _, a := range avail {
		if a.Name != name && a.Usable() && !slices.Contains(crashed, a.Name) {
			msg += fmt.Sprintf(", or use %s meanwhile (--agent %s, or /provider %s in interactive mode)", a.Name, a.Name, a.Name)
			break
		}
	}
	return msg
}

// crashedProviders lists the providers whose CLI crashed during the run, so
// a hint never suggests one of them as the alternative.
func crashedProviders(invs []Invocation) []string {
	var out []string
	for _, inv := range invs {
		if inv.FailureCategory == FailureCrash && !slices.Contains(out, inv.Provider) {
			out = append(out, inv.Provider)
		}
	}
	return out
}
