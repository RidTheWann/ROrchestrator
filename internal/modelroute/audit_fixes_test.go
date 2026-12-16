package modelroute

import (
	"errors"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/config"
)

func claudeInput(tier, effort string) Input {
	return Input{Provider: "claude", Mode: config.RouteAuto, Class: Classification{RecommendedModelTier: tier, RecommendedEffort: effort},
		Caps:      Caps{ModelFlag: true, EffortFlag: true, EffortLevels: []string{"low", "medium", "high", "xhigh", "max"}},
		TierPins:  map[string]string{config.TierFast: "haiku", config.TierBalanced: "sonnet", config.TierReasoning: "opus"},
		ModelAuto: true, EffortAuto: true, ModelEnabled: true}
}

// Without a model list an exhausted pin falls back across tiers.
func TestPinnedModelFallsBackWhenExhausted(t *testing.T) {
	in := claudeInput(config.TierReasoning, "high")
	in.QuotaLevel = func(m string) string {
		if m == "opus" {
			return QuotaExhausted
		}
		return ""
	}
	d, err := Route(in)
	if err != nil {
		t.Fatal(err)
	}
	if d.Model != "sonnet" || d.ModelSource != "auto" {
		t.Fatalf("opus exhausted: model %q (%s), want sonnet", d.Model, d.ModelSource)
	}
	if !strings.Contains(strings.Join(d.Notes, ";"), "skipped opus") {
		t.Fatalf("fallback not explained: %v", d.Notes)
	}
	// Not exhausted: the pin stays.
	in.QuotaLevel = func(string) string { return "LOW" }
	if d, _ := Route(in); d.Model != "opus" {
		t.Fatalf("available opus: model %q", d.Model)
	}
	// Every pin exhausted: a clear error, no exhausted model.
	in.QuotaLevel = func(string) string { return QuotaExhausted }
	if _, err := Route(in); !errors.Is(err, ErrNoModelAvailable) {
		t.Fatalf("all pins exhausted: err = %v", err)
	}
	// A tier without a pin keeps the CLI default once the pin is exhausted.
	in = claudeInput(config.TierReasoning, "high")
	in.TierPins = map[string]string{config.TierReasoning: "opus", config.TierBalanced: ""}
	in.QuotaLevel = func(m string) string {
		if m == "opus" {
			return QuotaExhausted
		}
		return ""
	}
	if d, err := Route(in); err != nil || d.Model != "" || d.ModelSource != "default" {
		t.Fatalf("fallback to CLI default: %+v err %v", d, err)
	}
}

func TestEffortNormalization(t *testing.T) {
	for _, c := range []struct{ override, want string }{
		{"High", "high"},
		{" MAX ", "max"},
		{"Medium", "medium"},
		{"XHIGH", "xhigh"},
	} {
		in := claudeInput(config.TierBalanced, "medium")
		in.EffortOverride = c.override
		d, err := Route(in)
		if err != nil || d.Effort != c.want || d.EffortSource != "override" {
			t.Errorf("effort %q: got %q (%s) err %v, want %q", c.override, d.Effort, d.EffortSource, err, c.want)
		}
	}
	// A level the model does not list is matched case-insensitively too.
	in := autoInput(Classification{RecommendedModelTier: config.TierReasoning, RecommendedEffort: "high"})
	in.EffortOverride = "HIGH"
	if d, err := Route(in); err != nil || d.Effort != "high" {
		t.Fatalf("catalog effort: %+v err %v", d, err)
	}
}

func TestUnknownEffortNeverDowngraded(t *testing.T) {
	in := claudeInput(config.TierBalanced, "medium")
	in.EffortOverride = "extreme"
	if _, err := Route(in); !errors.Is(err, ErrUnknownEffort) {
		t.Fatalf("unknown explicit effort: err = %v", err)
	}
	// An unknown automatic level is not sent (and not lowered to "low").
	in = claudeInput(config.TierBalanced, "Turbo")
	d, err := Route(in)
	if err != nil || d.Effort != "" || d.EffortSource != "none" {
		t.Fatalf("unknown auto effort: %+v err %v", d, err)
	}
	if got := nearestLower([]string{"low", "high"}, "turbo"); got != "" {
		t.Fatalf("nearestLower(unknown) = %q, want \"\"", got)
	}
	if got := nearestLower([]string{"low", "high"}, "max"); got != "high" {
		t.Fatalf("nearestLower(max) = %q, want high", got)
	}
}

// An explicitly in-depth review, bug hunt or feature gets the extreme
// profile like an in-depth question does.
func TestClassifyExtremeForEveryType(t *testing.T) {
	for _, task := range []string{
		"do a comprehensive review of the auth module changes",
		"fix the parser bug with an exhaustive root-cause analysis across modules",
		"implement the exporter after an in-depth analysis of the formats",
		"perbaiki bug parser secara menyeluruh",
	} {
		c := classify(task, 0)
		if c.Profile != "extreme" {
			t.Errorf("%q: profile %s (%s), want extreme", task, c.Profile, c.Reason)
		}
	}
	if c := classify("fix the typo in the README", 0); c.Profile == "extreme" {
		t.Fatalf("plain fix classified extreme: %+v", c)
	}
}

func TestClassifyIndonesianBaseVerbsAreActions(t *testing.T) {
	for _, task := range []string{"buat fungsi login baru", "tulis handler export", "refaktor modul router", "modifikasi validasi input"} {
		if !actionHint(task) {
			t.Errorf("%q: no action hint", task)
		}
	}
}

// Store.syncClock must not race with readers of the registry's clock.
func TestStoreClockNoRace(t *testing.T) {
	s := OpenStore("")
	now := time.Date(2026, 12, 1, 10, 0, 0, 0, time.UTC)
	s.Now = func() time.Time { return now }
	var wg sync.WaitGroup
	for i := 0; i < 8; i++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			for j := 0; j < 50; j++ {
				_ = s.Cached("claude/default", time.Hour)
				_ = s.Registry().Snapshot("claude/default", time.Hour)
			}
		}()
	}
	wg.Wait()
}
