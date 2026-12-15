package repl

import (
	"bytes"
	"context"
	"runtime"
	"strings"
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/config"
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
	r.cycleMode()
	if r.mode() != config.PolicyReadOnly || r.permOverride != config.PolicyReadOnly || !strings.Contains(r.modeLabel(), "read-only") {
		t.Fatalf("after Shift+Tab: %q", r.mode())
	}
	r.cycleMode()
	if r.mode() != config.PolicyEdit || r.permOverride != "" {
		t.Fatalf("cycle did not wrap: %q %q", r.mode(), r.permOverride)
	}
}
