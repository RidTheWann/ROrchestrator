package orchestrator

import (
	"context"
	"errors"
	"strings"
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/router"
)

// A crash of the primary CLI (here a Bun runtime panic) is reported as a
// crash, not as a task failure, and the run fails over to the other
// provider because the workspace is still unmodified.
func TestRunFailsOverWhenPrimaryCLICrashes(t *testing.T) {
	e := setup(t, "success")
	t.Setenv("FAKE_CLAUDE_CRASH", "1")
	rep, err := e.engine(t).Run(context.Background(), RunOptions{Task: "Explain what calc.Add does"})
	if err != nil {
		t.Fatalf("%v (warnings %v)", err, rep.Warnings)
	}
	if rep.Status != StatusSuccess || len(rep.Invocations) != 2 {
		t.Fatalf("status=%s invocations=%d", rep.Status, len(rep.Invocations))
	}
	first := rep.Invocations[0]
	if first.Provider != "claude" || first.FailureCategory != FailureCrash {
		t.Fatalf("first invocation %s category %q error %q", first.Provider, first.FailureCategory, first.Error)
	}
	if !strings.Contains(first.Error, "the Bun runtime inside the CLI crashed: panic: malloc") {
		t.Fatalf("crash not described: %q", first.Error)
	}
	if rep.Invocations[1].Provider != "antigravity" || rep.Invocations[1].Status != "ok" {
		t.Fatalf("failover invocation %+v", rep.Invocations[1])
	}
}

// With the provider pinned there is no failover: the error names the crash
// and a warning explains that the CLI itself crashed and what to do.
func TestRunPinnedProviderCrashExplainsIt(t *testing.T) {
	e := setup(t, "success")
	t.Setenv("FAKE_CLAUDE_CRASH", "1")
	rep, err := e.engine(t).Run(context.Background(), RunOptions{Task: "Explain what calc.Add does", Agent: "claude"})
	if err == nil || !errors.Is(err, provider.ErrCrashed) {
		t.Fatalf("want a crash error, got %v", err)
	}
	if rep.FailureCategory != FailureCrash {
		t.Fatalf("category %q", rep.FailureCategory)
	}
	warned := strings.Join(rep.Warnings, "\n")
	if !strings.Contains(warned, "the claude CLI program itself crashed; this is not an ROrchestrator error") ||
		!strings.Contains(warned, "--agent antigravity") {
		t.Fatalf("warnings %q", warned)
	}
}

func TestCrashHintSkipsProvidersThatCrashed(t *testing.T) {
	caps := &provider.CapabilityProfile{Detected: true, Headless: true}
	avail := []router.Availability{
		{Name: "claude", Enabled: true, Installed: true, Auth: provider.AuthOK, Capabilities: caps},
		{Name: "antigravity", Enabled: true, Installed: true, Auth: provider.AuthOK, Capabilities: caps},
	}
	if h := crashHint("antigravity", avail); !strings.Contains(h, "use claude meanwhile") {
		t.Fatalf("hint should suggest claude: %s", h)
	}
	invs := []Invocation{{Provider: "claude", FailureCategory: FailureCrash}, {Provider: "antigravity", FailureCategory: FailureCrash}}
	if h := crashHint("antigravity", avail, crashedProviders(invs)...); strings.Contains(h, "meanwhile") {
		t.Fatalf("hint suggests a provider that crashed: %s", h)
	}
}
