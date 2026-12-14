package cli

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestPowerSuperpowersCompetePlanRulesCheckpoint(t *testing.T) {
	p := newProject(t, "edit")

	// 1. Unified project rules (RO.md) are discovered and injected into prompts
	// for BOTH Claude Code and Antigravity.
	if err := os.WriteFile(filepath.Join(p.root, "RO.md"), []byte("Always keep calc helpers pure functions.\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	gitCmd(t, p.root, "add", "RO.md")
	gitCmd(t, p.root, "commit", "-qm", "add RO.md")

	r := p.roWithInput(t, "", "rules", "--json")
	if r.code != ExitOK {
		t.Fatalf("RO rules --json: %+v", r)
	}
	rm := decode(t, r)
	loaded, _ := rm["loaded"].([]any)
	if len(loaded) != 1 {
		t.Fatalf("expected 1 loaded rule file, got %v", rm)
	}
	for _, ag := range []string{"claude", "antigravity"} {
		dr := p.rorch(t, "--json", "run", "--agent", ag, "--dry-run", "Explain calc.Add")
		if dr.code != ExitOK || !strings.Contains(dr.stdout, "Always keep calc helpers pure functions.") {
			t.Fatalf("unified RO.md rule missing from %s prompt: %+v", ag, dr)
		}
	}

	// 2. Plan + cross-provider critique (read-only: zero files modified).
	t.Setenv("FAKE_SCENARIO", "success")
	r = p.roWithInput(t, "", "plan", "--critique", "--json", "Add Subtract helper to calc")
	if r.code != ExitOK {
		t.Fatalf("RO plan --critique: %+v", r)
	}
	pm := decode(t, r)
	if pm["planner"] == "" || pm["critic"] == "" || pm["planner"] == pm["critic"] {
		t.Fatalf("expected two distinct providers for planner & critic, got %v", pm)
	}
	if pm["plan"] == "" || pm["critique"] == "" {
		t.Fatalf("expected non-empty plan & critique: %v", pm)
	}

	// 3. Dual-Agent Arena (`RO compete --apply best`) runs both providers in
	// parallel isolated worktrees, scores them, applies the winner, and cleans up.
	t.Setenv("FAKE_SCENARIO", "edit")
	r = p.roWithInput(t, "", "compete", "--apply", "best", "--json", "Add a helper to calc")
	if r.code != ExitOK {
		t.Fatalf("RO compete: %+v", r)
	}
	cm := decode(t, r)
	cands, _ := cm["candidates"].([]any)
	if len(cands) != 2 {
		t.Fatalf("expected 2 arena candidates, got %v", cm)
	}
	if cm["winner"] == "" || cm["applied"] != cm["winner"] {
		t.Fatalf("expected winner to be applied: %v", cm)
	}
	if _, err := os.Stat(filepath.Join(p.root, "calc", "extra.go")); err != nil {
		t.Fatalf("applied arena winner should have created calc/extra.go: %v", err)
	}

	// 4. Named workspace checkpoints: create -> mutate -> list -> restore.
	r = p.roWithInput(t, "", "checkpoint", "create", "after-arena", "--json")
	if r.code != ExitOK {
		t.Fatalf("checkpoint create: %+v", r)
	}
	if err := os.WriteFile(filepath.Join(p.root, "calc", "extra.go"), []byte("package calc\n// broken\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(p.root, "junk.go"), []byte("package main\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	r = p.roWithInput(t, "", "checkpoint", "list", "--json")
	if r.code != ExitOK || !strings.Contains(r.stdout, "after-arena") {
		t.Fatalf("checkpoint list: %+v", r)
	}
	r = p.roWithInput(t, "", "checkpoint", "restore", "after-arena", "--json")
	if r.code != ExitOK {
		t.Fatalf("checkpoint restore: %+v", r)
	}
	if _, err := os.Stat(filepath.Join(p.root, "junk.go")); !os.IsNotExist(err) {
		t.Fatalf("junk.go should have been removed by checkpoint restore")
	}
	restoredBody, err := os.ReadFile(filepath.Join(p.root, "calc", "extra.go"))
	if err != nil || strings.Contains(string(restoredBody), "broken") {
		t.Fatalf("calc/extra.go should have been restored to pre-mutation content: %q", string(restoredBody))
	}
}
