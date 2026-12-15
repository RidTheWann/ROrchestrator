package modelroute

import (
	"context"
	"errors"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/config"
	"github.com/RidTheWann/ROrchestrator/internal/provider/antigravity"
	"github.com/RidTheWann/ROrchestrator/internal/router"
)

func classify(task string, files int) Classification {
	return Classify(task, router.Classify(task, files), files, config.Default().Router)
}

func TestClassifySimpleTaskLowEffort(t *testing.T) {
	c := classify("what does the parseArgs function return?", 0)
	if c.TaskCategory != CatSimpleQA {
		t.Fatalf("category = %s, want simple_qa (%+v)", c.TaskCategory, c)
	}
	if c.RecommendedEffort != "low" || c.RecommendedModelTier != config.TierFast {
		t.Fatalf("simple question: effort %s tier %s, want low/fast", c.RecommendedEffort, c.RecommendedModelTier)
	}
}

func TestClassifyComplexTaskHighEffort(t *testing.T) {
	c := classify("debug the intermittent race condition in the worker pool that corrupts the job queue under load", 3)
	if c.TaskCategory != CatComplexDebugging {
		t.Fatalf("category = %s, want complex_debugging (%+v)", c.TaskCategory, c)
	}
	if c.RecommendedEffort != "high" && c.RecommendedEffort != "xhigh" {
		t.Fatalf("complex debugging effort = %s, want high or above", c.RecommendedEffort)
	}
	if c.RecommendedModelTier != config.TierReasoning {
		t.Fatalf("tier = %s, want reasoning", c.RecommendedModelTier)
	}
	a := classify("design the system architecture for a multi-region event sourcing platform", 0)
	if a.RecommendedEffort != "xhigh" && a.RecommendedEffort != "max" {
		t.Fatalf("architecture effort = %s (%+v), want xhigh", a.RecommendedEffort, a)
	}
}

func TestClassifyAmbiguous(t *testing.T) {
	c := classify("hmm", 0)
	if !c.Ambiguous {
		t.Fatalf("one-word prompt should be ambiguous: %+v", c)
	}
	d, err := Route(Input{Provider: "claude", Mode: config.RouteAuto, Class: c, ModelAuto: true, EffortAuto: true, ModelEnabled: true,
		Pinned: "sonnet", DefaultEffort: "medium", Caps: Caps{ModelFlag: true, EffortFlag: true, EffortLevels: []string{"low", "medium", "high"}}})
	if err != nil {
		t.Fatal(err)
	}
	if d.Model != "sonnet" || d.Effort != "medium" || d.EffortSource != "default" {
		t.Fatalf("ambiguous decision = %+v, want default model and effort", d)
	}
}

func agyCatalog() *Catalog {
	return &Catalog{Key: "antigravity/default", Source: "agy models", Models: []Model{
		{ID: "gemini-3-pro", Tier: config.TierReasoning, Efforts: []string{"low", "high"}},
		{ID: "gemini-3-flash", Tier: config.TierFast, Efforts: []string{"low", "medium"}},
		{ID: "claude-sonnet-4-5", Tier: config.TierBalanced},
	}}
}

func agyCaps() Caps {
	return Caps{ModelFlag: true, ModelList: true, EffortFlag: true, EffortLevels: []string{"low", "medium", "high", "xhigh", "max"}, EffortPerModel: true, Scope: "invocation"}
}

func autoInput(class Classification) Input {
	return Input{Provider: "antigravity", Mode: config.RouteAuto, Class: class, Caps: agyCaps(), Catalog: agyCatalog(),
		ModelAuto: true, EffortAuto: true, ModelEnabled: true, DefaultEffort: "medium"}
}

func TestRouteAutoPicksTierAndEffort(t *testing.T) {
	d, err := Route(autoInput(Classification{TaskCategory: CatComplexDebugging, RecommendedModelTier: config.TierReasoning, RecommendedEffort: "high", Reason: "complex debugging"}))
	if err != nil {
		t.Fatal(err)
	}
	if d.Model != "gemini-3-pro" || d.ModelSource != "auto" || d.Effort != "high" || d.EffortSource != "auto" {
		t.Fatalf("decision = %+v", d)
	}
	sum := strings.Join(d.Summary(), "\n")
	for _, want := range []string{"Task       : Complex Debugging", "Model      : gemini-3-pro (auto)", "Effort     : High (auto)", "Routing    : AUTO", "Reason     : complex debugging"} {
		if !strings.Contains(sum, want) {
			t.Errorf("summary missing %q:\n%s", want, sum)
		}
	}
}

func TestRouteModelOverride(t *testing.T) {
	in := autoInput(Classification{RecommendedModelTier: config.TierReasoning, RecommendedEffort: "high"})
	in.Override = "gemini-3-flash"
	d, err := Route(in)
	if err != nil {
		t.Fatal(err)
	}
	if d.Model != "gemini-3-flash" || d.ModelSource != "override" {
		t.Fatalf("override ignored: %+v", d)
	}
	// high is not a flash level: lowered to the nearest supported one.
	if d.Effort != "medium" {
		t.Fatalf("effort = %q, want medium (nearest supported)", d.Effort)
	}
}

func TestRouteModelNotAvailable(t *testing.T) {
	in := autoInput(Classification{RecommendedModelTier: config.TierBalanced, RecommendedEffort: "medium"})
	in.Override = "gemini-9-ultra"
	_, err := Route(in)
	if !errors.Is(err, ErrNoModelAvailable) || !strings.Contains(err.Error(), "gemini-9-ultra") {
		t.Fatalf("unlisted override: err = %v", err)
	}
}

func TestRouteEffortOverride(t *testing.T) {
	in := autoInput(Classification{RecommendedModelTier: config.TierReasoning, RecommendedEffort: "high"})
	in.EffortOverride = "low"
	d, err := Route(in)
	if err != nil {
		t.Fatal(err)
	}
	if d.Effort != "low" || d.EffortSource != "override" {
		t.Fatalf("effort override ignored: %+v", d)
	}
}

func TestRouteEffortUnsupported(t *testing.T) {
	// Override above what the model supports: lowered, never sent as is.
	in := autoInput(Classification{RecommendedModelTier: config.TierReasoning, RecommendedEffort: "high"})
	in.EffortOverride = "max"
	d, err := Route(in)
	if err != nil {
		t.Fatal(err)
	}
	if d.Effort != "high" || len(d.Notes) == 0 {
		t.Fatalf("max on a low/high model: %+v, want high with a note", d)
	}
	// Model without reported levels on a per-model CLI: no auto effort.
	in = autoInput(Classification{RecommendedModelTier: config.TierBalanced, RecommendedEffort: "medium"})
	d, err = Route(in)
	if err != nil {
		t.Fatal(err)
	}
	if d.Model != "claude-sonnet-4-5" || d.Effort != "" || d.EffortSource != "none" {
		t.Fatalf("unknown per-model levels: %+v, want no effort", d)
	}
	// CLI without --effort: runs normally without effort.
	in = autoInput(Classification{RecommendedModelTier: config.TierReasoning, RecommendedEffort: "high"})
	in.Caps.EffortFlag, in.Caps.EffortLevels = false, nil
	in.EffortOverride = "high"
	d, err = Route(in)
	if err != nil {
		t.Fatal(err)
	}
	if d.Effort != "" || d.Model != "gemini-3-pro" {
		t.Fatalf("no --effort support: %+v", d)
	}
}

func TestRouteExhaustedModelAlternative(t *testing.T) {
	in := autoInput(Classification{RecommendedModelTier: config.TierReasoning, RecommendedEffort: "high"})
	in.QuotaLevel = func(m string) string {
		if m == "gemini-3-pro" {
			return QuotaExhausted
		}
		return "AVAILABLE"
	}
	d, err := Route(in)
	if err != nil {
		t.Fatal(err)
	}
	if d.Model != "claude-sonnet-4-5" {
		t.Fatalf("model = %s, want the balanced fallback", d.Model)
	}
	note := strings.Join(d.Notes, " | ")
	if !strings.Contains(note, "gemini-3-pro") || !strings.Contains(note, "exhausted") {
		t.Fatalf("fallback not explained: %q", note)
	}
}

func TestRouteNoAlternative(t *testing.T) {
	in := autoInput(Classification{RecommendedModelTier: config.TierReasoning, RecommendedEffort: "high"})
	in.QuotaLevel = func(string) string { return QuotaExhausted }
	_, err := Route(in)
	if !errors.Is(err, ErrNoModelAvailable) || !strings.Contains(err.Error(), "exhausted") {
		t.Fatalf("all exhausted: err = %v", err)
	}
}

func TestRouteResumedSessionKeepsModel(t *testing.T) {
	in := autoInput(Classification{RecommendedModelTier: config.TierFast, RecommendedEffort: "low"})
	in.Resumed, in.SessionModel = true, "gemini-3-pro"
	d, err := Route(in)
	if err != nil {
		t.Fatal(err)
	}
	if d.Model != "gemini-3-pro" || d.ModelSource != "session" {
		t.Fatalf("resumed conversation switched model: %+v", d)
	}
	// The conversation's model ran out: stop, do not switch silently.
	in.QuotaLevel = func(m string) string { return QuotaExhausted }
	if _, err := Route(in); !errors.Is(err, ErrNoModelAvailable) {
		t.Fatalf("exhausted session model: err = %v", err)
	}
	// Removed from the account's list.
	in.QuotaLevel = nil
	in.SessionModel = "gemini-2-old"
	if _, err := Route(in); !errors.Is(err, ErrNoModelAvailable) {
		t.Fatalf("delisted session model: err = %v", err)
	}
}

func TestRouteManualMode(t *testing.T) {
	in := autoInput(Classification{RecommendedModelTier: config.TierReasoning, RecommendedEffort: "high"})
	in.Mode, in.ModelAuto, in.EffortAuto, in.Pinned = config.RouteManual, false, false, "gemini-3-flash"
	d, err := Route(in)
	if err != nil {
		t.Fatal(err)
	}
	if d.Model != "gemini-3-flash" || d.ModelSource != "pinned" || d.Effort != "" {
		t.Fatalf("manual mode: %+v", d)
	}
}

func TestRouteClaudeUniformEffort(t *testing.T) {
	// Claude: no model list, effort levels documented for the CLI as a whole.
	d, err := Route(Input{Provider: "claude", Mode: config.RouteAuto, Class: Classification{RecommendedModelTier: config.TierReasoning, RecommendedEffort: "xhigh"},
		Caps: Caps{ModelFlag: true, EffortFlag: true, EffortLevels: []string{"low", "medium", "high", "xhigh", "max"}}, ModelAuto: true, EffortAuto: true, ModelEnabled: true})
	if err != nil {
		t.Fatal(err)
	}
	if d.Model != "" || d.ModelSource != "default" || d.Effort != "xhigh" {
		t.Fatalf("claude decision: %+v", d)
	}
	// A tier pin is the only automatic model choice without a model list.
	d, _ = Route(Input{Provider: "claude", Mode: config.RouteAuto, Class: Classification{RecommendedModelTier: config.TierFast, RecommendedEffort: "low"},
		Caps: Caps{ModelFlag: true}, TierPins: map[string]string{config.TierFast: "haiku"}, ModelAuto: true, EffortAuto: true, ModelEnabled: true})
	if d.Model != "haiku" || d.Effort != "" {
		t.Fatalf("pinned tier: %+v", d)
	}
}

func TestDiscovery(t *testing.T) {
	path := filepath.Join(t.TempDir(), "models.json")
	s := OpenStore(path)
	now := time.Date(2026, 12, 1, 10, 0, 0, 0, time.UTC)
	s.Now = func() time.Time { return now }
	list := []antigravity.Model{{ID: "gemini-3-pro"}, {ID: "gemini-3-flash"}}
	calls := 0
	var fail error
	s.Lister = func(context.Context, string, []string) ([]antigravity.Model, error) {
		calls++
		if fail != nil {
			return nil, fail
		}
		return list, nil
	}
	ctx := context.Background()
	c, err := s.DiscoverAntigravity(ctx, "antigravity/default", "agy", nil, time.Hour, false, nil)
	if err != nil || len(c.Models) != 2 || c.Find("gemini-3-flash").Tier != config.TierFast || c.Find("gemini-3-pro").Tier != config.TierReasoning {
		t.Fatalf("discovery: %+v err %v", c, err)
	}
	// Cached within the TTL: no second command.
	if _, err := s.DiscoverAntigravity(ctx, "antigravity/default", "agy", nil, time.Hour, false, nil); err != nil || calls != 1 {
		t.Fatalf("cache not used: calls=%d err=%v", calls, err)
	}
	// Persisted.
	if c := OpenStore(path).Cached("antigravity/default", time.Hour); c == nil || len(c.Models) != 2 {
		t.Fatalf("not persisted: %+v", c)
	}
	// A model disappears and one is added.
	list = []antigravity.Model{{ID: "gemini-3-pro"}, {ID: "gemini-3-ultra"}}
	now = now.Add(2 * time.Hour)
	c, err = s.DiscoverAntigravity(ctx, "antigravity/default", "agy", nil, time.Hour, false, nil)
	if err != nil || strings.Join(c.Removed, ",") != "gemini-3-flash" || strings.Join(c.Added, ",") != "gemini-3-ultra" || c.Has("gemini-3-flash") {
		t.Fatalf("change detection: %+v err %v", c, err)
	}
	// Failure keeps the previous list, marked stale; nothing is invented.
	fail = errors.New("agy models: unexpected output")
	c, err = s.DiscoverAntigravity(ctx, "antigravity/default", "agy", nil, time.Hour, true, nil)
	if err == nil || !c.Stale || c.Error == "" || len(c.Models) != 2 {
		t.Fatalf("failed discovery: %+v err %v", c, err)
	}
	// First discovery failing: empty catalog, error reported.
	c, err = s.DiscoverAntigravity(ctx, "antigravity/other", "agy", nil, time.Hour, false, nil)
	if err == nil || len(c.Models) != 0 {
		t.Fatalf("first failure: %+v err %v", c, err)
	}
	// Stale by age.
	now = now.Add(3 * time.Hour)
	if c := s.Cached("antigravity/default", time.Hour); c == nil || !c.Stale {
		t.Fatalf("expected stale cache: %+v", c)
	}
}

func TestParseModelsFixtures(t *testing.T) {
	plain := "Available models:\n  gemini-3-pro        Gemini 3 Pro (default)\n  gemini-3-flash      Gemini 3 Flash\n"
	ms, err := antigravity.ParseModels([]byte(plain))
	if err != nil || len(ms) != 2 || ms[0].ID != "gemini-3-pro" || !ms[0].Default {
		t.Fatalf("plain list: %+v err %v", ms, err)
	}
	js := `{"models":[{"id":"gemini-3-pro","displayName":"Gemini 3 Pro","supportedEfforts":["low","high"]},{"id":"gemini-3-flash"}]}`
	ms, err = antigravity.ParseModels([]byte(js))
	if err != nil || len(ms) != 2 || strings.Join(ms[0].Efforts, ",") != "low,high" {
		t.Fatalf("json list: %+v err %v", ms, err)
	}
	for _, bad := range []string{"", "{}", `{"unexpected":true}`, "Error: something went wrong!!!\n"} {
		if ms, err := antigravity.ParseModels([]byte(bad)); err == nil {
			t.Errorf("ParseModels(%q) = %+v, want an error (never invent models)", bad, ms)
		}
	}
}

func TestCapabilityAwareSelectionAndEvidence(t *testing.T) {
	cat := &Catalog{Source: "agy models", Models: []Model{
		{ID: "r-one", Tier: config.TierReasoning, TierSource: "heuristic", Efforts: []string{"low", "medium"}},
		{ID: "r-two", Tier: config.TierReasoning, TierSource: "heuristic", Efforts: []string{"low", "medium", "high"}},
		{ID: "r-three", Tier: config.TierReasoning, TierSource: "heuristic"},
	}}
	in := Input{Provider: "antigravity", Mode: config.RouteAuto,
		Class:   Classification{RecommendedModelTier: config.TierReasoning, RecommendedEffort: "high", Complexity: "high"},
		Caps:    Caps{ModelFlag: true, ModelList: true, EffortFlag: true, EffortPerModel: true, EffortLevels: []string{"low", "medium", "high"}},
		Catalog: cat, ModelAuto: true, EffortAuto: true, ModelEnabled: true}
	d, err := Route(in)
	if err != nil {
		t.Fatal(err)
	}
	// The model reporting support for the recommended effort is preferred
	// within the tier, and the effort is sent unchanged.
	if d.Model != "r-two" || d.Effort != "high" {
		t.Fatalf("capability-aware pick: %+v", d)
	}
	ev := strings.Join(d.Evidence, " | ")
	for _, want := range []string{"r-two is listed by `agy models`", "tier reasoning (heuristic)", "effort high is reported for r-two"} {
		if !strings.Contains(ev, want) {
			t.Fatalf("evidence %q missing in %q", want, ev)
		}
	}
	if !strings.Contains(strings.Join(d.Summary(), "\n"), "Evidence   : ") {
		t.Fatal("evidence not in summary")
	}

	// When no model reports levels, listing order decides (unknown is never
	// ranked above a known match, nor treated as unsupported).
	for i := range cat.Models {
		cat.Models[i].Efforts = nil
	}
	if d, _ = Route(in); d.Model != "r-one" || d.Effort != "" {
		t.Fatalf("unknown efforts: %+v", d)
	}

	// Without a model list, the evidence says the CLI default applies.
	in.Catalog, in.Caps = nil, Caps{ModelFlag: true, EffortFlag: true, EffortLevels: []string{"low", "high"}}
	in.Provider = "claude"
	d, _ = Route(in)
	if d.Model != "" || !strings.Contains(strings.Join(d.Evidence, " "), "no account-scoped model list") || !strings.Contains(strings.Join(d.Evidence, " "), "documented for --effort") {
		t.Fatalf("no-catalog evidence: %+v", d)
	}
}

func TestTierOfFamilyBeforeVariant(t *testing.T) {
	for id, want := range map[string]string{
		"gemini-3-flash":             config.TierFast,
		"gemini-3-flash-thinking":    config.TierFast,
		"claude-haiku-4-5":           config.TierFast,
		"claude-sonnet-4-5":          config.TierBalanced,
		"claude-sonnet-4-5-thinking": config.TierBalanced,
		"gemini-3-pro-low":           config.TierBalanced,
		"gemini-3-pro-high":          config.TierReasoning,
		"gemini-3-pro":               config.TierReasoning,
		"claude-opus-4-5-thinking":   config.TierReasoning,
		"gpt-oss-120b-medium":        config.TierBalanced,
		"some-model-thinking":        config.TierReasoning,
	} {
		if got := TierOf(id, "", nil); got != want {
			t.Errorf("TierOf(%q) = %s, want %s", id, got, want)
		}
	}
}

func TestTierCandidatesPreferMatchingVariant(t *testing.T) {
	cat := &Catalog{Models: []Model{
		{ID: "x-pro", Tier: config.TierReasoning},
		{ID: "x-pro-high", Tier: config.TierReasoning},
		{ID: "x-opus-thinking", Tier: config.TierReasoning},
	}}
	if got := tierCandidates(cat, config.TierReasoning, "xhigh"); got[0] != "x-pro-high" || got[2] != "x-pro" {
		t.Fatalf("xhigh: %v", got)
	}
	// Listing order holds between equally close variants and without an effort.
	if got := tierCandidates(cat, config.TierReasoning, "medium"); got[0] != "x-pro" {
		t.Fatalf("medium: %v", got)
	}
	if got := tierCandidates(cat, config.TierReasoning, ""); got[0] != "x-pro" {
		t.Fatalf("no effort: %v", got)
	}
	// A model reporting the effort still comes first.
	cat.Models[0].Efforts = []string{"xhigh"}
	if got := tierCandidates(cat, config.TierReasoning, "xhigh"); got[0] != "x-pro" {
		t.Fatalf("reported effort: %v", got)
	}
}

func TestResumedConversationMovesUpNeverDown(t *testing.T) {
	cat := &Catalog{Source: "agy models", Models: []Model{
		{ID: "m-flash", Tier: config.TierFast}, {ID: "m-pro", Tier: config.TierReasoning},
	}}
	in := Input{Provider: "antigravity", Mode: config.RouteAuto, Resumed: true, SessionModel: "m-flash", Catalog: cat,
		Caps: Caps{ModelFlag: true}, ModelAuto: true, ModelEnabled: true,
		Class: Classification{TaskCategory: CatComplexDebugging, RecommendedModelTier: config.TierReasoning, Confidence: 0.8}}
	d, err := Route(in)
	if err != nil || d.Model != "m-pro" || d.ModelSource != "auto" {
		t.Fatalf("up: %+v %v", d, err)
	}
	in.SessionModel = "m-pro"
	in.Class.RecommendedModelTier = config.TierFast
	if d, _ := Route(in); d.Model != "m-pro" || d.ModelSource != "session" {
		t.Fatalf("down: %+v", d)
	}
	// Manual model routing never moves a conversation.
	in.SessionModel, in.ModelAuto = "m-flash", false
	in.Class.RecommendedModelTier = config.TierReasoning
	if d, _ := Route(in); d.Model != "m-flash" {
		t.Fatalf("manual: %+v", d)
	}
}
