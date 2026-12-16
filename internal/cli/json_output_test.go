package cli

import (
	"context"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/config"
)

// With --json, stdout must hold exactly one JSON document.
func TestInitJSONKeepsStdoutClean(t *testing.T) {
	p := newProject(t, "success")
	r := p.rorch(t, "init", "--json")
	if r.code != ExitOK {
		t.Fatalf("init --json: %+v", r)
	}
	m := decode(t, r)
	if m["root"] == nil || m["index"] == nil {
		t.Fatalf("init --json payload: %v", m)
	}
	if !strings.Contains(r.stderr, "Index") {
		t.Fatalf("progress should go to stderr, got %q", r.stderr)
	}
}

func TestAccountsRemoveJSONKeepsStdoutClean(t *testing.T) {
	p := newProject(t, "success")
	r := p.rorch(t, "accounts", "add", "claude", "claude-x", "--no-login", "--yes")
	if r.code != ExitOK {
		t.Fatalf("add: %+v", r)
	}
	r = p.rorch(t, "accounts", "remove", "claude-x", "--yes", "--json")
	if r.code != ExitOK {
		t.Fatalf("remove --json: %+v", r)
	}
	decode(t, r)
	// Without --yes off a terminal: usage error, nothing on stdout.
	r = p.rorch(t, "accounts", "add", "claude", "claude-y", "--no-login", "--yes")
	if r.code != ExitOK {
		t.Fatalf("add: %+v", r)
	}
	r = p.rorch(t, "accounts", "remove", "claude-y", "--json")
	if r.code != ExitUsage || strings.TrimSpace(r.stdout) != "" {
		t.Fatalf("remove --json without --yes: %+v", r)
	}
}

// doctor's status board and exit code must agree.
func TestDoctorStatusMatchesExitCode(t *testing.T) {
	p := newProject(t, "success")
	if err := os.MkdirAll(filepath.Join(p.root, ".rorch"), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(p.root, ".rorch", "config.toml"), []byte("[general\nbroken = \n"), 0o644); err != nil {
		t.Fatal(err)
	}
	r := p.rorch(t, "doctor")
	if r.code == ExitOK {
		t.Fatalf("doctor with a broken config must fail: %+v", r)
	}
	if !strings.Contains(r.stdout, "NOT READY") || strings.Contains(strings.ReplaceAll(r.stdout, "NOT READY", ""), "READY") {
		t.Fatalf("doctor exited %d but the board says:\n%s", r.code, r.stdout)
	}
}

// The engine an interactive /doctor creates is closed when it returns.
func TestCloseEnginesFrom(t *testing.T) {
	t.Setenv("RORCH_CONFIG_DIR", t.TempDir())
	t.Setenv("RORCH_STATE_DIR", t.TempDir())
	root := t.TempDir()
	a := &App{}
	ctx := context.Background()
	keep := a.newEngine(ctx, root, config.Default(), nil)
	n := len(a.engines)
	a.newEngine(ctx, root, config.Default(), nil)
	a.newEngine(ctx, root, config.Default(), nil)
	a.closeEnginesFrom(n)
	if len(a.engines) != 1 || a.engines[0] != keep {
		t.Fatalf("engines after closeEnginesFrom(%d): %d", n, len(a.engines))
	}
	a.closeEngines()
	if a.engines != nil {
		t.Fatal("closeEngines must close everything")
	}
}
