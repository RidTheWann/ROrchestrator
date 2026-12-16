package cli

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestCompeteWithoutGitCLI(t *testing.T) {
	p := newProject(t, "edit")
	if err := os.RemoveAll(filepath.Join(p.root, ".git")); err != nil {
		t.Fatal(err)
	}
	r := p.rorch(t, "compete", "--no-verify", "--apply", "claude", "Add a helper to the calc package")
	if r.code != ExitOK {
		t.Fatalf("compete: %+v", r)
	}
	for _, want := range []string{"Isolation: copies of the project folder (no git)", "Applied claude solution", "Originals of the replaced files were saved in"} {
		if !strings.Contains(r.stdout, want) {
			t.Errorf("output missing %q:\n%s", want, r.stdout)
		}
	}
	if _, err := os.Stat(filepath.Join(p.root, "calc/extra.go")); err != nil {
		t.Fatal("solution not applied")
	}

	r = p.rorch(t, "--json", "compete", "--copy", "--no-verify", "Add a helper to the calc package")
	if r.code != ExitOK {
		t.Fatalf("compete --copy --json: %+v", r)
	}
	if m := decode(t, r); m["isolation"] != "copy" {
		t.Fatalf("isolation %v", m["isolation"])
	}
	if r := p.rorch(t, "compete", "--isolation", "worktree", "x"); r.code == ExitOK || !strings.Contains(r.stderr, "--isolation copy") {
		t.Fatalf("worktree without git: %+v", r)
	}
	for _, args := range [][]string{{"compete", "--isolation", "sometimes", "x"}, {"compete", "--copy", "--isolation", "worktree", "x"}} {
		if r := p.rorch(t, args...); r.code != ExitUsage {
			t.Fatalf("%v: %+v", args, r)
		}
	}
	if r := p.rorch(t, "config", "set", "arena.isolation", "copy"); r.code != ExitOK {
		t.Fatalf("config set: %+v", r)
	}
	if r := p.rorch(t, "config", "set", "arena.isolation", "sometimes"); r.code == ExitOK {
		t.Fatal("invalid arena.isolation accepted")
	}
}

// Under a bypass policy compete needs --yes off a terminal, as run does.
func TestCompeteBypassNeedsConfirmation(t *testing.T) {
	p := newProject(t, "edit")
	if r := p.rorch(t, "config", "set", "permissions.policy", "full"); r.code != ExitOK {
		t.Fatalf("config set: %+v", r)
	}
	r := p.rorch(t, "compete", "--copy", "--no-verify", "Add a helper to the calc package")
	if r.code != ExitNeedsConfirmation {
		t.Fatalf("compete under bypass without --yes: exit %d, want %d: %+v", r.code, ExitNeedsConfirmation, r)
	}
	r = p.rorch(t, "compete", "--copy", "--no-verify", "--yes", "Add a helper to the calc package")
	if r.code != ExitOK {
		t.Fatalf("compete --yes under bypass: %+v", r)
	}
}
