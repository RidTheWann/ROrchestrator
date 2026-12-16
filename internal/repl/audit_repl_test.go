package repl

import (
	"bytes"
	"context"
	"os"
	"strings"
	"testing"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/config"
	"github.com/RidTheWann/ROrchestrator/internal/index"
	"github.com/RidTheWann/ROrchestrator/internal/orchestrator"
)

func newQuietREPL(t *testing.T, cfg *config.Config) (*REPL, *bytes.Buffer) {
	t.Helper()
	root, _ := newTestRepo(t, "success")
	if cfg == nil {
		cfg = config.Default()
	}
	var out bytes.Buffer
	r := New(context.Background(), Options{Root: root, Cfg: cfg, Stdin: strings.NewReader(""),
		Stdout: &out, Stderr: &out, ColorMode: "never"})
	t.Cleanup(func() { _ = r.engine.Close() })
	return r, &out
}

// In manual routing mode "manual" is not a provider: /model must infer the
// provider from the name and the status bar must show both providers.
func TestManualModeModelAndStatusLine(t *testing.T) {
	cfg := config.Default()
	cfg.General.RoutingMode = config.ModeManual
	r, out := newQuietREPL(t, cfg)
	if r.providerMode != "manual" {
		t.Fatalf("providerMode = %q", r.providerMode)
	}
	r.cmdModel([]string{"sonnet"})
	if _, bad := r.modelOverrides["manual"]; bad {
		t.Fatalf("override stored under \"manual\": %v", r.modelOverrides)
	}
	if r.modelOverrides["claude"] != "sonnet" {
		t.Fatalf("overrides = %v\n%s", r.modelOverrides, out)
	}
	line := r.statusLine()
	if !strings.HasPrefix(line, "MANUAL") || !strings.Contains(line, "claude") || !strings.Contains(line, "antigravity") || strings.Contains(line, "manual:") {
		t.Fatalf("status line = %q", line)
	}
	r.cmdModel([]string{"default"})
	if len(r.modelOverrides) != 0 {
		t.Fatalf("reset left %v", r.modelOverrides)
	}
}

// A plan whose run is stopped stays pending, so /execute can be retried.
func TestExecutePlanKeptWhenRunStopped(t *testing.T) {
	r, _ := newQuietREPL(t, nil)
	plan := &orchestrator.PlanReport{CombinedPrompt: "implement the plan"}
	r.pendingPlan = plan
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	r.cmdExecutePlan(ctx)
	if r.pendingPlan != plan {
		t.Fatal("a stopped /execute dropped the pending plan")
	}
}

// @file completion reads index.json once and again only when it changes.
func TestCompletionIndexCached(t *testing.T) {
	r, _ := newQuietREPL(t, nil)
	save := func(files ...string) {
		t.Helper()
		idx := &index.Index{Root: r.root, Files: map[string]*index.FileEntry{}}
		for _, f := range files {
			idx.Files[f] = &index.FileEntry{}
		}
		if err := idx.Save(); err != nil {
			t.Fatal(err)
		}
	}
	save("a.go", "b.go")
	if got := strings.Join(r.completionFiles(), ","); got != "a.go,b.go" {
		t.Fatalf("files = %q", got)
	}
	// Unchanged index.json: the cached list is used (no reload).
	r.idxCache.files = []string{"cached.go"}
	if got := strings.Join(r.completionFiles(), ","); got != "cached.go" {
		t.Fatalf("cache not used: %q", got)
	}
	// A changed index.json is read again.
	save("a.go", "b.go", "c.go")
	later := time.Now().Add(2 * time.Second)
	if err := os.Chtimes(index.Path(r.root), later, later); err != nil {
		t.Fatal(err)
	}
	if got := strings.Join(r.completionFiles(), ","); got != "a.go,b.go,c.go" {
		t.Fatalf("changed index not reloaded: %q", got)
	}
}
