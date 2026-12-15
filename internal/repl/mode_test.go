package repl

import (
	"bytes"
	"context"
	"runtime"
	"strings"
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/config"
	"github.com/RidTheWann/ROrchestrator/internal/provider/providertest"
)

func TestShellCommandAndModeCycle(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("uses sh")
	}
	root, _ := newTestRepo(t, "success")
	cfg := config.Default()
	cfg.Review.CrossReview = "off"
	script := "!echo hello from the shell\n!exit 3\n/computer on\n/computer\n/exit\n"
	var stdout, stderr bytes.Buffer
	r := New(context.Background(), Options{Root: root, Cfg: cfg, Stdin: strings.NewReader(script),
		Stdout: &stdout, Stderr: &stderr, ColorMode: "never"})
	if err := r.Run(context.Background()); err != nil {
		t.Fatal(err)
	}
	out := stdout.String() + stderr.String()
	for _, want := range []string{"hello from the shell", "exit code 3", "Browser", "Claude in Chrome"} {
		if !strings.Contains(out, want) {
			t.Fatalf("output missing %q:\n%s", want, out)
		}
	}
	if !cfg.Computer.Browser {
		t.Fatal("/computer on did not turn the browser on")
	}

	if r.mode() != config.PolicyEdit || !strings.Contains(r.modeLabel(), "edits on") {
		t.Fatalf("mode %q", r.mode())
	}
	// Shift+Tab: manual → auto → read-only → manual. The bypass modes are
	// not offered until chosen with /mode.
	for _, want := range []string{config.PolicyAuto, config.PolicyReadOnly, config.PolicyEdit} {
		r.cycleMode()
		if r.mode() != want {
			t.Fatalf("after Shift+Tab: %q, want %q", r.mode(), want)
		}
	}
	if r.permOverride != "" || !strings.Contains(r.modeLabel(), "manual") {
		t.Fatalf("cycle did not wrap: %q %q", r.mode(), r.permOverride)
	}
	r.cmdMode([]string{"ultra", "bypass"})
	if r.mode() != config.PolicyUltra || !strings.Contains(r.modeLabel(), "ultra bypass") {
		t.Fatalf("/mode ultra bypass: %q", r.mode())
	}
	if got := strings.Join(r.modes(), ","); got != "edit,auto,read-only,ultra" {
		t.Fatalf("modes %s", got)
	}
	r.cycleMode()
	if r.mode() != config.PolicyEdit {
		t.Fatalf("after ultra: %q", r.mode())
	}
}

func TestBypassModeRunsWithoutYes(t *testing.T) {
	root, rec := newTestRepo(t, "edit")
	cfg := config.Default()
	cfg.Review.CrossReview = "off"
	cfg.Router.Collaboration = "off"
	script := "/mode bypass\n/provider claude\nAdd a Sub function to calc.go next to Add\n/exit\n"
	var stdout, stderr bytes.Buffer
	r := New(context.Background(), Options{Root: root, Cfg: cfg, Stdin: strings.NewReader(script),
		Stdout: &stdout, Stderr: &stderr, ColorMode: "never"})
	if err := r.Run(context.Background()); err != nil {
		t.Fatal(err)
	}
	out := stdout.String() + stderr.String()
	if strings.Contains(out, "--yes") || !strings.Contains(out, "bypass permissions") {
		t.Fatalf("bypass mode did not run the task:\n%s", out)
	}
	ran := false
	for _, r := range providertest.ReadRecords(t, rec) {
		if strings.Contains(strings.Join(r.Args, " "), "--permission-mode bypassPermissions") {
			ran = true
		}
	}
	if !ran {
		t.Fatal("no Claude Code run with bypassPermissions")
	}
}
