package repl

import (
	"bytes"
	"context"
	"strings"
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/config"
	"github.com/RidTheWann/ROrchestrator/internal/provider/providertest"
)

func TestREPLModelsAndSessionTransfer(t *testing.T) {
	root, recPath := newTestRepo(t, "success")
	cfg := config.Default()
	cfg.Quality.RunTests, cfg.Quality.RunLint, cfg.Quality.RunBuild = false, false, false
	cfg.Review.CrossReview = "off"
	script := strings.Join([]string{
		"/provider claude",
		"Explain how calc.Add works",
		"/session note keep the public API unchanged",
		"/session rename calc walkthrough",
		"/session info",
		"/models",
		"/models capabilities",
		"/models gemini-3-flash",
		"/session transfer antigravity",
		"Continue the explanation",
		"/quit",
	}, "\n") + "\n"
	var stdout, stderr bytes.Buffer
	r := New(context.Background(), Options{Root: root, Cfg: cfg, Stdin: strings.NewReader(script), Stdout: &stdout, Stderr: &stderr, ColorMode: "never"})
	if err := r.Run(context.Background()); err != nil {
		t.Fatalf("REPL.Run: %v", err)
	}
	out := stdout.String() + stderr.String()
	for _, want := range []string{
		"calc walkthrough",
		"decision: keep the public API unchanged",
		"gemini-3-flash",
		"Unknown (not reported by the CLI; never guessed)",
		"to new session",
		"Active provider set to antigravity",
	} {
		if !strings.Contains(out, want) {
			t.Errorf("output missing %q\n--- output ---\n%s", want, out)
		}
	}
	var agy []providertest.Record
	for _, rec := range providertest.ReadRecords(t, recPath) {
		if len(rec.Args) > 0 && rec.Args[0] != "models" && rec.Args[0] != "usage" && strings.Contains(strings.Join(rec.Args, " "), "--mode") {
			agy = append(agy, rec)
		}
	}
	if len(agy) != 1 {
		t.Fatalf("antigravity executions: %d", len(agy))
	}
	if strings.Contains(strings.Join(agy[0].Args, " "), "--conversation") || !strings.Contains(agy[0].Stdin, "Session context from ROrchestrator") ||
		!strings.Contains(agy[0].Stdin, "keep the public API unchanged") {
		t.Fatalf("transferred turn must start a new native session with the context package:\nargs %v\n%s", agy[0].Args, agy[0].Stdin)
	}
}
