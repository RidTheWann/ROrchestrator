package cli

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
)

// A task whose edits have nothing to check finishes like any coding CLI:
// "DONE" with a plain note, exit 0. It must never claim SUCCESS, and the
// machine-readable status stays "unverified" for scripts.
func TestRunWithoutChecksEndsDone(t *testing.T) {
	p := newProject(t, "edit")
	t.Setenv("FAKE_WRITE", "notes/plan.txt") // no Go change: no Go checks apply

	r := p.rorch(t, "run", "Write a plan in notes")
	if r.code != ExitOK {
		t.Fatalf("exit %d\n%s\n%s", r.code, r.stdout, r.stderr)
	}
	out := r.stdout + r.stderr
	for _, want := range []string{"DONE", "not checked (no tests or linters found for these files)"} {
		if !strings.Contains(out, want) {
			t.Errorf("output missing %q:\n%s", want, out)
		}
	}
	for _, bad := range []string{"UNVERIFIED", "SUCCESS", "configure [quality.commands]", "warning"} {
		if strings.Contains(out, bad) {
			t.Errorf("output must not contain %q:\n%s", bad, out)
		}
	}
	if n := strings.Count(out, "not checked"); n != 1 {
		t.Errorf("note printed %d times, want once (in the summary):\n%s", n, out)
	}

	t.Setenv("FAKE_WRITE", "notes/plan2.txt")
	r = p.rorch(t, "--json", "run", "Write another plan in notes")
	if r.code != ExitOK {
		t.Fatalf("json exit %d\n%s\n%s", r.code, r.stdout, r.stderr)
	}
	if m := decode(t, r); m["status"] != "unverified" {
		t.Errorf("JSON status %v, want unverified (scripts rely on it)", m["status"])
	}
}

func TestRunNoVerifyEndsDone(t *testing.T) {
	p := newProject(t, "edit")
	r := p.rorch(t, "run", "--no-verify", "Add a helper to the calc package")
	if r.code != ExitOK {
		t.Fatalf("exit %d\n%s\n%s", r.code, r.stdout, r.stderr)
	}
	if !strings.Contains(r.stdout, "DONE") || !strings.Contains(r.stdout, "not checked (verification disabled)") {
		t.Errorf("output:\n%s", r.stdout)
	}
}

// A linter the project configures but this machine lacks is named, so the
// user knows what would enable checking; the run still finishes as DONE.
func TestRunMissingLinterEndsDoneWithReason(t *testing.T) {
	p := newProject(t, "edit")
	if err := os.WriteFile(filepath.Join(p.root, "selene.toml"), []byte("std = \"roblox\"\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	gitCmd(t, p.root, "add", "selene.toml")
	gitCmd(t, p.root, "commit", "-qm", "selene")
	t.Setenv("FAKE_WRITE", "src/Inventory.luau")

	r := p.rorch(t, "run", "Add an inventory module")
	if r.code != ExitOK {
		t.Fatalf("exit %d\n%s\n%s", r.code, r.stdout, r.stderr)
	}
	if !strings.Contains(r.stdout, "DONE") || !strings.Contains(r.stdout, "not checked (selene not found on PATH)") {
		t.Errorf("output:\n%s", r.stdout)
	}
	if strings.Contains(r.stdout, "0 ran") {
		t.Errorf("raw counts shown instead of the reason:\n%s", r.stdout)
	}
}
