package cli

import (
	"bytes"
	"strings"
	"testing"
)

func TestROGlobalAgentFlagAndProviderRouterDryRun(t *testing.T) {
	p := newProject(t, "success")

	// `RO --agent antigravity "task" --dry-run` works with global --agent flag
	// and renders both [RO PROVIDER ROUTER] and [RO ROUTER] blocks.
	var out, errBuf bytes.Buffer
	app := &App{Stdout: &out, Stderr: &errBuf, ROMode: true}
	code := app.Run([]string{"-C", p.root, "--no-color", "--agent", "antigravity", "Explain how Add works in calc.go?", "--dry-run"})
	if code != ExitOK {
		t.Fatalf("exit=%d stdout=%s stderr=%s", code, out.String(), errBuf.String())
	}
	got := out.String()
	for _, want := range []string{
		"[RO PROVIDER ROUTER]",
		"Strategy      : Explicit Override",
		"Selected Provider : antigravity",
		"[RO ROUTER]",
	} {
		if !strings.Contains(got, want) {
			t.Errorf("dry-run output missing %q:\n%s", want, got)
		}
	}

	// Automatic routing dry-run shows Intelligent Auto and candidate evaluations.
	out.Reset()
	errBuf.Reset()
	app2 := &App{Stdout: &out, Stderr: &errBuf, ROMode: true}
	code = app2.Run([]string{"-C", p.root, "--no-color", "Explain how Add works in calc.go?", "--dry-run"})
	if code != ExitOK {
		t.Fatalf("auto dry-run exit=%d stdout=%s stderr=%s", code, out.String(), errBuf.String())
	}
	got = out.String()
	for _, want := range []string{
		"[RO PROVIDER ROUTER]",
		"Strategy      : Intelligent Auto",
		"Candidates:",
		"ELIGIBLE",
		"Selected Provider : antigravity", // balanced routing: questions go to agy
		"balanced routing: question tasks go to antigravity",
		"Alternative:",
		"Decision Source:",
		"[RO ROUTER]",
	} {
		if !strings.Contains(got, want) {
			t.Errorf("auto dry-run output missing %q:\n%s", want, got)
		}
	}
}
