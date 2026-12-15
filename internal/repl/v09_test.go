package repl

import (
	"bytes"
	"context"
	"os"
	"path/filepath"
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
		if len(rec.Args) > 0 && rec.Args[0] != "models" && rec.Args[0] != "usage" && strings.Contains(" "+strings.Join(rec.Args, " ")+" ", " --mode ") {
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

func TestREPLArenaWithoutGitApplyAndUndo(t *testing.T) {
	root, _ := newTestRepo(t, "edit")
	if err := os.RemoveAll(filepath.Join(root, ".git")); err != nil {
		t.Fatal(err)
	}
	t.Setenv("FAKE_WRITE", "calc/calc.go")
	original, _ := os.ReadFile(filepath.Join(root, "calc/calc.go"))
	cfg := config.Default()
	cfg.Quality.Enabled = false
	script := strings.Join([]string{
		"/compete rewrite the calc package",
		"/apply claude",
		"/undo",
		"/quit",
	}, "\n") + "\n"
	var stdout, stderr bytes.Buffer
	r := New(context.Background(), Options{Root: root, Cfg: cfg, Stdin: strings.NewReader(script), Stdout: &stdout, Stderr: &stderr, ColorMode: "never"})
	if err := r.Run(context.Background()); err != nil {
		t.Fatalf("REPL.Run: %v", err)
	}
	out := stdout.String() + stderr.String()
	for _, want := range []string{
		"Isolation: copies of the project folder (no git)",
		"Applied claude Arena solution (1 file(s)): calc/calc.go",
		"Reverted last turn",
		"Restored: calc/calc.go",
	} {
		if !strings.Contains(out, want) {
			t.Errorf("output missing %q\n--- output ---\n%s", want, out)
		}
	}
	if got, _ := os.ReadFile(filepath.Join(root, "calc/calc.go")); string(got) != string(original) {
		t.Fatalf("undo did not restore the original:\n%s", got)
	}
}
