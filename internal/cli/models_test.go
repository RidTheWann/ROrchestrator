package cli

import (
	"strings"
	"testing"
)

func TestModelsCommandAndRouterFlags(t *testing.T) {
	p := newProject(t, "success")

	r := p.rorch(t, "models", "--json")
	if r.code != ExitOK {
		t.Fatalf("models --json: %+v", r)
	}
	var mv struct {
		Mode      string `json:"routing_mode"`
		Providers []struct {
			Provider string `json:"provider"`
			Caps     struct {
				EffortFlag bool     `json:"effort_flag"`
				Levels     []string `json:"effort_levels"`
				ModelList  bool     `json:"model_list"`
			} `json:"capabilities"`
			Catalog *struct {
				Models []struct {
					ID   string `json:"id"`
					Tier string `json:"tier"`
				} `json:"models"`
			} `json:"catalog"`
			Note string `json:"note"`
		} `json:"providers"`
	}
	decodeAny(t, r, &mv)
	if mv.Mode != "auto" || len(mv.Providers) != 2 {
		t.Fatalf("models view: %+v", mv)
	}
	for _, pv := range mv.Providers {
		switch pv.Provider {
		case "claude":
			if !pv.Caps.EffortFlag || pv.Caps.ModelList || !strings.Contains(pv.Note, "no command that lists models") {
				t.Fatalf("claude caps: %+v", pv)
			}
		case "antigravity":
			if !pv.Caps.ModelList || pv.Catalog == nil || len(pv.Catalog.Models) != 3 {
				t.Fatalf("antigravity catalog: %+v", pv)
			}
		}
	}
	r = p.rorch(t, "models", "--provider", "antigravity")
	if r.code != ExitOK || !strings.Contains(r.stdout, "gemini-3-flash") || !strings.Contains(r.stdout, "last checked") {
		t.Fatalf("models human output: %+v", r)
	}

	// Flag validation.
	for _, args := range [][]string{
		{"run", "--effort", "extreme", "explain calc"},
		{"run", "--routing", "sometimes", "explain calc"},
		{"run", "--model", "opus", "explain calc"},
	} {
		if r := p.rorch(t, args...); r.code != ExitUsage {
			t.Fatalf("%v: code %d, want usage error\n%s", args, r.code, r.stderr)
		}
	}

	// Dry run shows the router decision without calling a provider.
	r = p.rorch(t, "run", "--dry-run", "--agent", "claude", "--effort", "high", "Explain how Add works in calc.go?")
	if r.code != ExitOK || !strings.Contains(r.stdout, "[RO ROUTER]") || !strings.Contains(r.stdout, "Effort     : High (override)") {
		t.Fatalf("dry run router block: %+v", r)
	}
	// Effort levels are case-insensitive and trimmed.
	for _, eff := range []string{"High", " HIGH "} {
		r = p.rorch(t, "run", "--dry-run", "--agent", "claude", "--effort", eff, "Explain how Add works in calc.go?")
		if r.code != ExitOK || !strings.Contains(r.stdout, "Effort     : High (override)") {
			t.Fatalf("--effort %q: %+v", eff, r)
		}
	}
	r = p.rorch(t, "run", "--agent", "claude", "--model", "sonnet", "--routing", "manual", "Explain how Add works in calc.go?")
	if r.code != ExitOK || !strings.Contains(r.stdout, "sonnet (override)") {
		t.Fatalf("run with model: %+v", r)
	}
}
