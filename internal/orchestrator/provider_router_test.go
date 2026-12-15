package orchestrator

import (
	"context"
	"strings"
	"testing"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/metrics"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/quota"
	"github.com/RidTheWann/ROrchestrator/internal/router"
)

func TestProviderRouterTaskPreferencesAndSeparation(t *testing.T) {
	e := setup(t, "success")
	e.cfg.Router.ProviderSelection.TaskPreferences = map[string]string{
		router.TypeArchitecture: "antigravity",
		router.TypeQuestion:     "claude",
	}
	eng := e.engine(t)

	// Architecture task routes to Antigravity; model router still picks model independently.
	rep, err := eng.Run(context.Background(), RunOptions{Task: "Propose an architecture for plugin providers"})
	if err != nil {
		t.Fatalf("%v (warnings %v)", err, rep.Warnings)
	}
	if rep.Decision.Primary != "antigravity" {
		t.Fatalf("primary = %q, want antigravity (report %+v)", rep.Decision.Primary, rep.Decision.ProviderReport)
	}
	if rep.Decision.ProviderReport == nil || rep.Decision.ProviderReport.Strategy != "Intelligent Auto" {
		t.Fatalf("provider report = %+v", rep.Decision.ProviderReport)
	}
	if rep.Route == nil || rep.Route.Provider != "antigravity" || rep.Route.Model == "" {
		t.Fatalf("model router did not run independently for selected provider: %+v", rep.Route)
	}

	// Simple question routes to Claude.
	rep2, err := eng.Run(context.Background(), RunOptions{Task: "Explain how Add works in calc.go?"})
	if err != nil {
		t.Fatalf("%v", err)
	}
	if rep2.Decision.Primary != "claude" {
		t.Fatalf("primary = %q, want claude", rep2.Decision.Primary)
	}
}

func TestProviderRouterSessionAffinityEndToEnd(t *testing.T) {
	e := setup(t, "success")
	e.cfg.Router.ProviderSelection.TaskPreferences = map[string]string{
		router.TypeQuestion: "claude",
	}
	eng := e.engine(t)

	// Start a session explicitly on antigravity.
	rep1, err := eng.Run(context.Background(), RunOptions{
		Task:  "Explain how Add works in calc.go?",
		Agent: "antigravity",
	})
	if err != nil {
		t.Fatalf("%v", err)
	}
	if rep1.Session == "" || rep1.Decision.Primary != "antigravity" {
		t.Fatalf("rep1 = %+v", rep1)
	}

	// Resume by SessionID WITHOUT --agent: router must preserve antigravity
	// session affinity even though task preference favors claude.
	rep2, err := eng.Run(context.Background(), RunOptions{
		Task:      "Explain how Add in calc.go handles overflow?",
		SessionID: rep1.Session,
	})
	if err != nil {
		t.Fatalf("resume by SessionID failed: %v", err)
	}
	if rep2.Decision.Primary != "antigravity" || rep2.Session != rep1.Session {
		t.Fatalf("session affinity broken: primary=%q session=%q (want antigravity / %q)", rep2.Decision.Primary, rep2.Session, rep1.Session)
	}
	if rep2.Decision.ProviderReport == nil || rep2.Decision.ProviderReport.Strategy != "Session Affinity" {
		t.Fatalf("provider report = %+v", rep2.Decision.ProviderReport)
	}

	// Conflicting --agent with --session must be refused cleanly.
	if _, err := eng.Run(context.Background(), RunOptions{
		Task:      "Explain more?",
		SessionID: rep1.Session,
		Agent:     "claude",
	}); err == nil || !strings.Contains(err.Error(), "antigravity") {
		t.Fatalf("expected cross-provider resume refusal, got %v", err)
	}
}

func TestProviderRouterQuotaExhaustedAndUnknownAuthEndToEnd(t *testing.T) {
	e := setup(t, "success")
	t.Setenv("FAKE_AGY_VERSION", "1.5.22")
	// Prefer antigravity, but report all Antigravity pools as exhausted.
	e.cfg.Router.ProviderSelection.TaskPreferences = map[string]string{
		router.TypeQuestion: "antigravity",
	}
	t.Setenv("FAKE_AGY_USAGE", `{"quotas":[{"modelGroup":"All","models":["gemini-3-pro","gemini-3-flash","claude-sonnet-4-5"],"remainingFraction":0,"resetTime":"2030-01-01T05:00:00Z"}]}`)
	eng := e.engine(t)
	if v := eng.Quota.Refresh(context.Background(), []quota.Target{{Provider: "antigravity"}}); len(v[0].Snapshots) == 0 {
		t.Fatalf("quota fixture not loaded: %+v", v)
	}

	// Auto mode must skip quota-exhausted Antigravity and choose Claude.
	rep, err := eng.Run(context.Background(), RunOptions{Task: "Explain how Add works in calc.go?"})
	if err != nil {
		t.Fatalf("auto routing with exhausted preferred provider failed: %v", err)
	}
	if rep.Decision.Primary != "claude" {
		t.Fatalf("primary = %q, want claude when antigravity quota is exhausted", rep.Decision.Primary)
	}
	var agyCand *router.CandidateEval
	for i := range rep.Decision.ProviderReport.Candidates {
		c := &rep.Decision.ProviderReport.Candidates[i]
		if c.Provider == "antigravity" {
			agyCand = c
		}
	}
	if agyCand == nil || agyCand.Eligible || !strings.Contains(strings.Join(agyCand.IneligibleWhy, ";"), "exhausted") {
		t.Fatalf("antigravity candidate = %+v", agyCand)
	}
}

func TestProviderRouterUnknownAuthRejectedEndToEnd(t *testing.T) {
	e := setup(t, "unverifiable_auth")
	e.cfg.Router.ProviderSelection.TaskPreferences = map[string]string{
		router.TypeQuestion: "antigravity",
	}
	eng := e.engine(t)
	// Fake agy exits 7 on `login --status` -> AuthUnknown -> must NOT be chosen.
	rep, err := eng.Run(context.Background(), RunOptions{Task: "Explain how Add works in calc.go?"})
	if err != nil {
		t.Fatalf("unexpected error: %v", err)
	}
	if rep.Decision.Primary != "claude" {
		t.Fatalf("primary = %q, want claude when antigravity auth is unknown", rep.Decision.Primary)
	}
}

func TestProviderRouterLocalHistoryEndToEnd(t *testing.T) {
	e := setup(t, "success")
	e.cfg.Router.ProviderSelection.History.Enabled = true
	e.cfg.Router.ProviderSelection.History.MinObservations = 5
	now := time.Now().UTC()
	// Seed 6 local historical runs: claude failing reliably, antigravity succeeding reliably.
	for i := 0; i < 6; i++ {
		_ = metrics.Append(e.root, metrics.Record{
			Time: now.Add(-time.Duration(6-i) * time.Minute), RunID: "hc" + string(rune('0'+i)),
			Provider: "claude", Role: "implement", TaskType: "question", Status: "error", ErrorCategory: "temporary_error",
		})
		_ = metrics.Append(e.root, metrics.Record{
			Time: now.Add(-time.Duration(6-i) * time.Minute), RunID: "ha" + string(rune('0'+i)),
			Provider: "antigravity", Role: "implement", TaskType: "question", Status: "ok", DurationMS: 500,
		})
	}
	eng := e.engine(t)
	rep, err := eng.Run(context.Background(), RunOptions{Task: "Explain how Add works in calc.go?", DryRun: true})
	if err != nil {
		t.Fatalf("%v", err)
	}
	if rep.Decision.Primary != "antigravity" {
		t.Fatalf("primary = %q, want antigravity based on reliable local history (report: %+v)", rep.Decision.Primary, rep.Decision.ProviderReport)
	}
	// Verify capability profiles were detected for both providers.
	for _, s := range eng.DetectProviders(context.Background(), true) {
		if !s.CapProfile.Detected || !s.CapProfile.SupportsPermission(provider.PermReadOnly) {
			t.Fatalf("expected detected capabilities for %s: %+v", s.Name, s.CapProfile)
		}
	}
}
