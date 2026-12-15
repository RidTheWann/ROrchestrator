package router

import (
	"errors"
	"strings"
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/config"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
)

func fullCaps() *provider.CapabilityProfile {
	return &provider.CapabilityProfile{
		Detected:       true,
		Headless:       true,
		StreamJSON:     true,
		ReadOnly:       true,
		Edit:           true,
		FullAccess:     true,
		Resume:         true,
		ModelSelection: true,
		Effort:         true,
	}
}

func both() []Availability {
	return []Availability{
		{Name: "claude", Installed: true, Enabled: true, Auth: provider.AuthOK, Capabilities: fullCaps()},
		{Name: "antigravity", Installed: true, Enabled: true, Auth: provider.AuthOK, Capabilities: fullCaps()},
	}
}

func TestClassify(t *testing.T) {
	cases := []struct{ task, typ, risk string }{
		{"How does the session manager persist state?", TypeQuestion, Low},
		{"Fix the crash when the config file is empty", TypeBugfix, Low},
		{"Add a --json flag to the stats command", TypeFeature, Low},
		{"Refactor the payment module into smaller packages across the codebase", TypeRefactor, High},
		{"Fix token validation in the OAuth login flow", TypeBugfix, High},
		{"Propose an architecture for plugin providers", TypeArchitecture, Low},
		{"Update the README installation section", TypeDocs, Low},
		{"Review the current changes", TypeReview, Low},
		{"Where is Add implemented?", TypeQuestion, Low},
		{"Can you add a --verbose flag?", TypeFeature, Low},
		{"How does the login token refresh work?", TypeQuestion, Low},
	}
	for _, c := range cases {
		got := Classify(c.task, 2)
		if got.Type != c.typ || got.Risk != c.risk {
			t.Errorf("Classify(%q) = %s/%s (%v), want %s/%s", c.task, got.Type, got.Risk, got.Signals, c.typ, c.risk)
		}
	}
	if Classify("add address parsing", 1).Signals[0] != `keyword "add" → feature` {
		t.Error("word boundary")
	}
	if Classify("Rewrite the entire storage layer", 20).Complexity != High {
		t.Error("complexity")
	}
	if c := Classify("How does Add work?", 1); c.Profile != ProfileSimple {
		t.Errorf("simple question profile = %q, want simple", c.Profile)
	}
	if c := Classify("Fix the intermittent race condition in cache", 2); c.Profile != ProfileComplex {
		t.Errorf("complex debugging profile = %q, want complex", c.Profile)
	}
	if c := Classify("Propose an architecture for plugin providers", 2); c.Profile != ProfileCritical {
		t.Errorf("architecture profile = %q, want critical", c.Profile)
	}
	if c := Classify("Perform an exhaustive deep-dive analysis of the storage engine", 4); c.Profile != ProfileExtreme {
		t.Errorf("extreme profile = %q, want extreme", c.Profile)
	}
	if c := Classify("Fix password hashing in the login handler", 2); !c.SecuritySensitive {
		t.Error("security-sensitive flag not set")
	}
}

func TestRouteSingleProviderByDefault(t *testing.T) {
	cfg := config.Default()
	d, err := Route(Input{Task: "Add a --json flag to the stats command", Providers: both(), Config: cfg})
	if err != nil {
		t.Fatal(err)
	}
	if d.Primary != "claude" || d.Review || d.Permission != provider.PermEdit || d.Role != "implement" {
		t.Fatalf("%+v", d)
	}
	if d.BudgetTokens >= cfg.Context.BudgetTokens {
		t.Fatalf("low complexity should use a reduced budget: %d", d.BudgetTokens)
	}
	if d.ProviderReport == nil || d.ProviderReport.SelectedProvider != "claude" || len(d.ProviderReport.Alternatives) != 1 || d.ProviderReport.Alternatives[0] != "antigravity" {
		t.Fatalf("provider report = %+v", d.ProviderReport)
	}
	summary := strings.Join(d.ProviderReport.Summary(), "\n")
	for _, want := range []string{"Strategy      : Intelligent Auto", "ELIGIBLE", "Selected Provider : claude", "Alternative:"} {
		if !strings.Contains(summary, want) {
			t.Errorf("summary missing %q:\n%s", want, summary)
		}
	}
}

func TestRouteSecurityAddsCrossReview(t *testing.T) {
	d, err := Route(Input{Task: "Fix password hashing in the login handler", Providers: both(), Config: config.Default()})
	if err != nil {
		t.Fatal(err)
	}
	if !d.Review || d.Reviewer != "antigravity" || !d.SecuritySensitive {
		t.Fatalf("%+v", d)
	}
	cfg := config.Default()
	cfg.Review.CrossReview = "off"
	cfg.Router.Collaboration = "off"
	d, _ = Route(Input{Task: "Fix password hashing in the login handler", Providers: both(), Config: cfg})
	if d.Review {
		t.Fatal("review must be off when configured off")
	}
}

func TestRouteModesAndOverrides(t *testing.T) {
	cfg := config.Default()
	// 6. Explicit provider override always wins over automatic preference.
	cfg.Router.ProviderSelection.TaskPreferences = map[string]string{TypeBugfix: "claude"}
	d, err := Route(Input{Task: "fix bug", Agent: "antigravity", Providers: both(), Config: cfg})
	if err != nil || d.Primary != "antigravity" {
		t.Fatalf("%+v %v", d, err)
	}
	if d.ProviderReport == nil || d.ProviderReport.Strategy != "Explicit Override" {
		t.Fatalf("report = %+v", d.ProviderReport)
	}

	// 7. Manual routing mode must never silently select a provider.
	if _, err := Route(Input{Task: "fix bug", Mode: config.ModeManual, Providers: both(), Config: cfg}); err == nil {
		t.Fatal("manual without agent must fail")
	}

	// Cross-review picks the other eligible provider.
	d, err = Route(Input{Task: "fix bug", Mode: config.ModeCrossReview, Providers: both(), Config: cfg})
	if err != nil || !d.Review || d.Reviewer != "antigravity" {
		t.Fatalf("%+v %v", d, err)
	}

	// 3. Only Antigravity eligible -> primary and fallback reviewer are both antigravity with clear explanation.
	onlyAgy := []Availability{
		{Name: "antigravity", Installed: true, Enabled: true, Auth: provider.AuthOK, Capabilities: fullCaps()},
		{Name: "claude", Installed: false, Enabled: true},
	}
	d, err = Route(Input{Task: "fix bug", Mode: config.ModeCrossReview, Providers: onlyAgy, Config: cfg})
	if err != nil || d.Primary != "antigravity" || d.Reviewer != "antigravity" {
		t.Fatalf("%+v %v", d, err)
	}
	if !strings.Contains(strings.Join(d.Reasons, "\n"), "same provider") {
		t.Fatalf("expected same-provider fallback explanation: %v", d.Reasons)
	}

	// 2. Only Claude eligible.
	onlyClaude := []Availability{
		{Name: "claude", Installed: true, Enabled: true, Auth: provider.AuthOK, Capabilities: fullCaps()},
		{Name: "antigravity", Installed: true, Enabled: false, Auth: provider.AuthOK, Capabilities: fullCaps()},
	}
	d, err = Route(Input{Task: "fix bug", Providers: onlyClaude, Config: cfg})
	if err != nil || d.Primary != "claude" {
		t.Fatalf("%+v %v", d, err)
	}
	if len(d.ProviderReport.Alternatives) != 0 {
		t.Fatalf("disabled provider should not be an alternative: %+v", d.ProviderReport)
	}

	// Explicit unavailable agent fails with ErrNoProvider.
	if _, err := Route(Input{Task: "x", Agent: "claude", Providers: onlyAgy, Config: cfg}); !errors.Is(err, ErrNoProvider) {
		t.Fatalf("unavailable explicit agent must fail, got %v", err)
	}

	// 4. Both providers unavailable / unauthenticated -> ErrNoProvider.
	none := []Availability{
		{Name: "claude", Installed: true, Enabled: true, Auth: provider.AuthMissing, Capabilities: fullCaps()},
		{Name: "antigravity", Installed: false, Enabled: true},
	}
	if _, err := Route(Input{Task: "x", Providers: none, Config: cfg}); !errors.Is(err, ErrNoProvider) {
		t.Fatalf("both unavailable must fail with ErrNoProvider, got %v", err)
	}
}

func TestRouteAuthAndCapabilitiesUnknownNotEligible(t *testing.T) {
	cfg := config.Default()

	// 5. Authentication unknown must NEVER be treated as confirmed availability.
	unknownAuth := []Availability{
		{Name: "claude", Installed: true, Enabled: true, Auth: provider.AuthUnknown, Capabilities: fullCaps()},
		{Name: "antigravity", Installed: true, Enabled: true, Auth: provider.AuthOK, Capabilities: fullCaps()},
	}
	d, err := Route(Input{Task: "Add a helper", Providers: unknownAuth, Config: cfg})
	if err != nil || d.Primary != "antigravity" {
		t.Fatalf("auth-unknown claude must not be chosen over verified antigravity: d=%+v err=%v", d, err)
	}
	if d.ProviderReport.Candidates[0].Eligible || !strings.Contains(strings.Join(d.ProviderReport.Candidates[0].IneligibleWhy, ";"), "unknown") {
		t.Fatalf("expected unknown-auth rejection reason: %+v", d.ProviderReport.Candidates[0])
	}

	// If ALL providers have unknown auth, routing must fail clearly.
	allUnknown := []Availability{
		{Name: "claude", Installed: true, Enabled: true, Auth: provider.AuthUnknown, Capabilities: fullCaps()},
		{Name: "antigravity", Installed: true, Enabled: true, Auth: provider.AuthUnknown, Capabilities: fullCaps()},
	}
	if _, err := Route(Input{Task: "Add a helper", Providers: allUnknown, Config: cfg}); !errors.Is(err, ErrNoProvider) {
		t.Fatalf("all unknown auth must fail: %v", err)
	}

	// Unknown capabilities (nil or Detected=false) must NOT be treated as confirmed availability.
	unknownCaps := []Availability{
		{Name: "claude", Installed: true, Enabled: true, Auth: provider.AuthOK, Capabilities: nil},
		{Name: "antigravity", Installed: true, Enabled: true, Auth: provider.AuthOK, Capabilities: &provider.CapabilityProfile{Detected: false}},
	}
	if _, err := Route(Input{Task: "Add a helper", Providers: unknownCaps, Config: cfg}); !errors.Is(err, ErrNoProvider) {
		t.Fatalf("unknown capabilities must fail: %v", err)
	}
}

func TestRouteTaskSpecificPreferencesAndStrategies(t *testing.T) {
	// 8. Configurable task-specific and profile-specific preferences.
	cfg := config.Default()
	cfg.Router.ProviderSelection.TaskPreferences = map[string]string{
		TypeQuestion:     "antigravity",
		TypeArchitecture: "antigravity",
		ProfileComplex:   "antigravity",
		"security":       "claude",
	}

	d, err := Route(Input{Task: "How does caching work?", Providers: both(), Config: cfg})
	if err != nil || d.Primary != "antigravity" {
		t.Fatalf("simple question preference: d=%+v err=%v", d, err)
	}

	d, err = Route(Input{Task: "Propose an architecture for plugin providers", Providers: both(), Config: cfg})
	if err != nil || d.Primary != "antigravity" {
		t.Fatalf("architecture preference: d=%+v err=%v", d, err)
	}

	d, err = Route(Input{Task: "Fix the intermittent race condition in cache", Providers: both(), Config: cfg})
	if err != nil || d.Primary != "antigravity" {
		t.Fatalf("complex debugging profile preference: d=%+v err=%v", d, err)
	}

	// Security preference overrides complex profile when security-sensitive.
	d, err = Route(Input{Task: "Fix the race condition in OAuth token validation", Providers: both(), Config: cfg})
	if err != nil || d.Primary != "claude" {
		t.Fatalf("security preference: d=%+v err=%v", d, err)
	}

	// Priority strategy ignores task preferences and follows configured priority.
	cfgPrio := config.Default()
	cfgPrio.Router.ProviderSelection.Strategy = config.ProviderStrategyPriority
	cfgPrio.Router.ProviderSelection.Priority = []string{"antigravity", "claude"}
	cfgPrio.Router.ProviderSelection.TaskPreferences = map[string]string{TypeFeature: "claude"}
	d, err = Route(Input{Task: "Add a flag", Providers: both(), Config: cfgPrio})
	if err != nil || d.Primary != "antigravity" {
		t.Fatalf("priority strategy: d=%+v err=%v", d, err)
	}

	// Default strategy preserves v0.8 general.default_provider precedence.
	cfgDef := config.Default()
	cfgDef.General.DefaultProvider = "antigravity"
	cfgDef.Router.ProviderSelection.Strategy = config.ProviderStrategyDefault
	cfgDef.Router.ProviderSelection.TaskPreferences = map[string]string{TypeFeature: "claude"}
	d, err = Route(Input{Task: "Add a flag", Providers: both(), Config: cfgDef})
	if err != nil || d.Primary != "antigravity" {
		t.Fatalf("default strategy: d=%+v err=%v", d, err)
	}
}

func TestRouteRequiredCapabilityUnavailable(t *testing.T) {
	cfg := config.Default()

	// 9. Missing read-only capability excludes provider from read-only task.
	noReadOnly := fullCaps()
	noReadOnly.ReadOnly = false
	avail := []Availability{
		{Name: "claude", Installed: true, Enabled: true, Auth: provider.AuthOK, Capabilities: noReadOnly},
		{Name: "antigravity", Installed: true, Enabled: true, Auth: provider.AuthOK, Capabilities: fullCaps()},
	}
	d, err := Route(Input{Task: "How does Add work?", Providers: avail, Config: cfg})
	if err != nil || d.Primary != "antigravity" {
		t.Fatalf("provider lacking read-only must be skipped: d=%+v err=%v", d, err)
	}

	// Missing --effort excludes provider when RequireEffortFlag is set.
	noEffort := fullCaps()
	noEffort.Effort = false
	availEffort := []Availability{
		{Name: "claude", Installed: true, Enabled: true, Auth: provider.AuthOK, Capabilities: noEffort},
		{Name: "antigravity", Installed: true, Enabled: true, Auth: provider.AuthOK, Capabilities: fullCaps()},
	}
	d, err = Route(Input{
		Task:         "Add a flag",
		Providers:    availEffort,
		Config:       cfg,
		Requirements: TaskRequirements{RequireEffortFlag: true},
	})
	if err != nil || d.Primary != "antigravity" {
		t.Fatalf("provider lacking --effort must be skipped: d=%+v err=%v", d, err)
	}

	// Missing resume excludes provider when RequireResume is set.
	noResume := fullCaps()
	noResume.Resume = false
	availResume := []Availability{
		{Name: "claude", Installed: true, Enabled: true, Auth: provider.AuthOK, Capabilities: noResume},
		{Name: "antigravity", Installed: true, Enabled: true, Auth: provider.AuthOK, Capabilities: fullCaps()},
	}
	d, err = Route(Input{
		Task:         "Add a flag",
		Providers:    availResume,
		Config:       cfg,
		Requirements: TaskRequirements{RequireResume: true},
	})
	if err != nil || d.Primary != "antigravity" {
		t.Fatalf("provider lacking resume must be skipped: d=%+v err=%v", d, err)
	}

	// Configured require_capabilities = ["model_discovery"] filters to providers confirming it.
	cfgCap := config.Default()
	cfgCap.Router.ProviderSelection.RequireCapabilities = []string{"model_discovery"}
	agyCaps := fullCaps()
	agyCaps.ModelDiscovery = true
	availCap := []Availability{
		{Name: "claude", Installed: true, Enabled: true, Auth: provider.AuthOK, Capabilities: fullCaps()},
		{Name: "antigravity", Installed: true, Enabled: true, Auth: provider.AuthOK, Capabilities: agyCaps},
	}
	d, err = Route(Input{Task: "Add a flag", Providers: availCap, Config: cfgCap})
	if err != nil || d.Primary != "antigravity" {
		t.Fatalf("require_capabilities not enforced: d=%+v err=%v", d, err)
	}
}

func TestRouteQuotaUnknownAndExhausted(t *testing.T) {
	cfg := config.Default()

	// 10. Quota unknown stays neutral (never treated as exhausted or penalized vs available).
	availUnknown := []Availability{
		{Name: "claude", Installed: true, Enabled: true, Auth: provider.AuthOK, Capabilities: fullCaps(), QuotaLevel: QuotaUnknown},
		{Name: "antigravity", Installed: true, Enabled: true, Auth: provider.AuthOK, Capabilities: fullCaps(), QuotaLevel: QuotaAvailable},
	}
	d, err := Route(Input{Task: "Add a helper", Providers: availUnknown, Config: cfg})
	if err != nil || d.Primary != "claude" {
		t.Fatalf("unknown quota must stay neutral: d=%+v err=%v", d, err)
	}
	if d.ProviderReport.Candidates[0].QuotaState != "UNKNOWN" {
		t.Fatalf("expected UNKNOWN quota state: %+v", d.ProviderReport.Candidates[0])
	}

	// Stale quota also never blocks.
	availStale := []Availability{
		{Name: "claude", Installed: true, Enabled: true, Auth: provider.AuthOK, Capabilities: fullCaps(), QuotaLevel: QuotaStale},
	}
	if d, err := Route(Input{Task: "Add a helper", Providers: availStale, Config: cfg}); err != nil || d.Primary != "claude" {
		t.Fatalf("stale quota must not block: d=%+v err=%v", d, err)
	}

	// 11. Explicitly exhausted quota excludes provider in auto mode.
	availExhausted := []Availability{
		{Name: "claude", Installed: true, Enabled: true, Auth: provider.AuthOK, Capabilities: fullCaps(), QuotaLevel: QuotaExhausted, QuotaDetail: "window exhausted: five_hour"},
		{Name: "antigravity", Installed: true, Enabled: true, Auth: provider.AuthOK, Capabilities: fullCaps(), QuotaLevel: QuotaAvailable},
	}
	d, err = Route(Input{Task: "Add a helper", Providers: availExhausted, Config: cfg})
	if err != nil || d.Primary != "antigravity" {
		t.Fatalf("exhausted provider must be skipped in auto mode: d=%+v err=%v", d, err)
	}
	if d.ProviderReport.Candidates[0].Eligible {
		t.Fatalf("exhausted provider must be marked INELIGIBLE: %+v", d.ProviderReport.Candidates[0])
	}

	// All providers exhausted -> clear error in auto mode.
	allExhausted := []Availability{
		{Name: "claude", Installed: true, Enabled: true, Auth: provider.AuthOK, Capabilities: fullCaps(), QuotaLevel: QuotaExhausted},
		{Name: "antigravity", Installed: true, Enabled: true, Auth: provider.AuthOK, Capabilities: fullCaps(), QuotaLevel: QuotaExhausted},
	}
	if _, err := Route(Input{Task: "Add a helper", Providers: allExhausted, Config: cfg}); !errors.Is(err, ErrNoProvider) {
		t.Fatalf("all exhausted must fail with ErrNoProvider, got %v", err)
	}

	// Low reported quota incurs a transparent penalty so healthy alternative ranks higher.
	availLow := []Availability{
		{Name: "claude", Installed: true, Enabled: true, Auth: provider.AuthOK, Capabilities: fullCaps(), QuotaLevel: QuotaLow},
		{Name: "antigravity", Installed: true, Enabled: true, Auth: provider.AuthOK, Capabilities: fullCaps(), QuotaLevel: QuotaAvailable},
	}
	d, err = Route(Input{Task: "Add a helper", Providers: availLow, Config: cfg})
	if err != nil || d.Primary != "antigravity" {
		t.Fatalf("low quota penalty should rank healthy alternative higher: d=%+v err=%v", d, err)
	}
}

func TestRouteSessionProviderAffinity(t *testing.T) {
	cfg := config.Default()
	// 12. Session affinity locks routing to the session's owning provider even
	// when preferences or priority favor another provider.
	cfg.Router.ProviderSelection.TaskPreferences = map[string]string{TypeFeature: "claude"}
	d, err := Route(Input{
		Task:            "Add a helper",
		SessionProvider: "antigravity",
		Providers:       both(),
		Config:          cfg,
	})
	if err != nil || d.Primary != "antigravity" {
		t.Fatalf("session affinity violated: d=%+v err=%v", d, err)
	}
	if d.ProviderReport.Strategy != "Session Affinity" {
		t.Fatalf("strategy = %q", d.ProviderReport.Strategy)
	}
	// Conflicting --agent and --session must fail clearly.
	if _, err := Route(Input{
		Task:            "Add a helper",
		Agent:           "claude",
		SessionProvider: "antigravity",
		Providers:       both(),
		Config:          cfg,
	}); err == nil || !strings.Contains(err.Error(), "session belongs to provider antigravity") {
		t.Fatalf("conflicting agent/session must fail, got %v", err)
	}
	// Session owning provider lacking Resume capability must fail rather than switch.
	noResume := fullCaps()
	noResume.Resume = false
	avail := []Availability{
		{Name: "claude", Installed: true, Enabled: true, Auth: provider.AuthOK, Capabilities: fullCaps()},
		{Name: "antigravity", Installed: true, Enabled: true, Auth: provider.AuthOK, Capabilities: noResume},
	}
	if _, err := Route(Input{
		Task:            "continue",
		SessionProvider: "antigravity",
		Providers:       avail,
		Config:          cfg,
	}); !errors.Is(err, ErrNoProvider) {
		t.Fatalf("session owner without resume must fail, got %v", err)
	}
}

func TestRouteHistoricalPerformance(t *testing.T) {
	cfg := config.Default()
	cfg.Router.ProviderSelection.History.Enabled = true
	cfg.Router.ProviderSelection.History.MinObservations = 5

	// Insufficient observations (< 5): MUST NOT influence ranking and MUST explain why.
	smallSample := []Availability{
		{
			Name: "claude", Installed: true, Enabled: true, Auth: provider.AuthOK, Capabilities: fullCaps(),
			History: &ProviderHistory{Observations: 2, Successes: 0, Errors: 2, RecentFailureStreak: 2},
		},
		{
			Name: "antigravity", Installed: true, Enabled: true, Auth: provider.AuthOK, Capabilities: fullCaps(),
			History: &ProviderHistory{Observations: 2, Successes: 2, Errors: 0},
		},
	}
	d, err := Route(Input{Task: "Add a helper", Providers: smallSample, Config: cfg})
	if err != nil || d.Primary != "claude" {
		t.Fatalf("small sample must not override priority: d=%+v err=%v", d, err)
	}
	if d.ProviderReport.HistoryNote == "" || !strings.Contains(d.ProviderReport.HistoryNote, "insufficient") {
		t.Fatalf("expected insufficient-history note, got %+v", d.ProviderReport)
	}

	// Sufficient observations (>= 5): reliable local history adjusts score transparently.
	reliable := []Availability{
		{
			Name: "claude", Installed: true, Enabled: true, Auth: provider.AuthOK, Capabilities: fullCaps(),
			History: &ProviderHistory{Observations: 8, Successes: 3, Errors: 5, RecentFailureStreak: 3},
		},
		{
			Name: "antigravity", Installed: true, Enabled: true, Auth: provider.AuthOK, Capabilities: fullCaps(),
			History: &ProviderHistory{Observations: 8, Successes: 8, Errors: 0, VerifiedRuns: 6, VerificationPasses: 6},
		},
	}
	d, err = Route(Input{Task: "Add a helper", Providers: reliable, Config: cfg})
	if err != nil || d.Primary != "antigravity" {
		t.Fatalf("reliable history should prefer higher-reliability provider: d=%+v err=%v", d, err)
	}
	if !strings.Contains(strings.Join(d.ProviderReport.DecisionSources, ","), "Local historical metrics") {
		t.Fatalf("expected history in DecisionSources: %v", d.ProviderReport.DecisionSources)
	}
}

func TestSelectReviewerCrossProvider(t *testing.T) {
	cfg := config.Default()

	// 14. Prefers eligible read-only provider different from implementation provider.
	dec, err := SelectReviewer(ReviewerInput{
		Primary:                   "claude",
		Providers:                 both(),
		Config:                    cfg,
		AllowSameProviderFallback: true,
	})
	if err != nil || dec.Reviewer != "antigravity" || !dec.CrossAgent || dec.FallbackSame {
		t.Fatalf("dec=%+v err=%v", dec, err)
	}

	// Alternative lacks read-only capability -> falls back to primary with explanation.
	agyNoRO := fullCaps()
	agyNoRO.ReadOnly = false
	avail := []Availability{
		{Name: "claude", Installed: true, Enabled: true, Auth: provider.AuthOK, Capabilities: fullCaps()},
		{Name: "antigravity", Installed: true, Enabled: true, Auth: provider.AuthOK, Capabilities: agyNoRO},
	}
	dec, err = SelectReviewer(ReviewerInput{
		Primary:                   "claude",
		Providers:                 avail,
		Config:                    cfg,
		AllowSameProviderFallback: true,
	})
	if err != nil || dec.Reviewer != "claude" || !dec.FallbackSame || !strings.Contains(dec.Reason, "read-only") {
		t.Fatalf("fallback dec=%+v err=%v", dec, err)
	}

	// RequireDifferent=true (e.g. /review --cross) refuses same-provider fallback.
	if _, err := SelectReviewer(ReviewerInput{
		Primary:          "claude",
		RequireDifferent: true,
		Providers:        avail,
		Config:           cfg,
	}); !errors.Is(err, ErrNoProvider) {
		t.Fatalf("cross-review without eligible other provider must fail: %v", err)
	}
}

func TestRouteQuestionIsReadOnly(t *testing.T) {
	d, err := Route(Input{Task: "Where is the retry logic implemented?", Providers: both(), Config: config.Default()})
	if err != nil {
		t.Fatal(err)
	}
	if d.Permission != provider.PermReadOnly || d.Role != "answer" || d.Review {
		t.Fatalf("%+v", d)
	}
}
