package orchestrator

import (
	"context"
	"errors"
	"github.com/RidTheWann/ROrchestrator/internal/account"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync"
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/config"
	"github.com/RidTheWann/ROrchestrator/internal/memory"
	"github.com/RidTheWann/ROrchestrator/internal/metrics"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/provider/providertest"
	"github.com/RidTheWann/ROrchestrator/internal/router"
	"github.com/RidTheWann/ROrchestrator/internal/session"
)

func TestMain(m *testing.M) {
	providertest.Run()
	os.Exit(m.Run())
}

type env struct {
	root, rec string
	cfg       *config.Config
}

func git(t *testing.T, dir string, args ...string) {
	t.Helper()
	cmd := exec.Command("git", args...)
	cmd.Dir = dir
	if out, err := cmd.CombinedOutput(); err != nil {
		t.Fatalf("git %v: %v %s", args, err, out)
	}
}

func setup(t *testing.T, scenario string) *env {
	t.Helper()
	for _, bin := range []string{"git", "go"} {
		if _, err := exec.LookPath(bin); err != nil {
			t.Skip(bin + " not installed")
		}
	}
	provider.ResetCache()
	t.Setenv("RORCH_CONFIG_DIR", t.TempDir())
	t.Setenv("RORCH_STATE_DIR", t.TempDir())
	cp, ap := providertest.Install(t)
	root := t.TempDir()
	files := map[string]string{
		"go.mod":            "module example.com/demo\n\ngo 1.22\n",
		"main.go":           "package main\n\nimport \"example.com/demo/calc\"\n\nfunc main() { println(calc.Add(1, 2)) }\n",
		"calc/calc.go":      "package calc\n\n// Add returns a+b.\nfunc Add(a, b int) int { return a + b }\n",
		"calc/calc_test.go": "package calc\n\nimport \"testing\"\n\nfunc TestAdd(t *testing.T) {\n\tif Add(1, 2) != 3 {\n\t\tt.Fatal(\"bad\")\n\t}\n}\n",
		"auth/login.go":     "package auth\n\n// CheckPassword compares passwords.\nfunc CheckPassword(a, b string) bool { return a == b }\n",
	}
	for p, c := range files {
		full := filepath.Join(root, p)
		os.MkdirAll(filepath.Dir(full), 0o755)
		os.WriteFile(full, []byte(c), 0o644)
	}
	git(t, root, "init", "-q")
	git(t, root, "config", "user.email", "t@example.com")
	git(t, root, "config", "user.name", "T")
	git(t, root, "config", "commit.gpgsign", "false")
	git(t, root, "add", ".")
	git(t, root, "commit", "-qm", "init")
	rec := filepath.Join(t.TempDir(), "rec.jsonl")
	t.Setenv("FAKE_SCENARIO", scenario)
	t.Setenv("FAKE_RECORD", rec)
	t.Setenv("FAKE_WRITE", "calc/extra.go")
	cfg := config.Default()
	cfg.Providers["claude"].Path = cp
	cfg.Providers["antigravity"].Path = ap
	// These tests pin the provider order: balanced routing and
	// collaboration have their own tests.
	cfg.Router.ProviderSelection.Balance = false
	cfg.Router.Collaboration = "off"
	return &env{root: root, rec: rec, cfg: cfg}
}

func (e *env) engine(t *testing.T) *Engine {
	eng := New(context.Background(), e.root, e.cfg, NopReporter{})
	// Never inherit from the personal Claude Code configuration of the
	// machine running the tests.
	home := t.TempDir()
	eng.PersonalClaude = account.PersonalClaude{ConfigDir: filepath.Join(home, ".claude"), StateFile: filepath.Join(home, ".claude.json")}
	return eng
}

func TestRunImplementVerifiedSuccess(t *testing.T) {
	e := setup(t, "edit")
	rep, err := e.engine(t).Run(context.Background(), RunOptions{Task: "Add a helper to the calc package"})
	if err != nil {
		t.Fatalf("%v (warnings %v)", err, rep.Warnings)
	}
	if rep.Status != StatusSuccess || rep.Decision.Primary != "claude" || rep.Decision.Review {
		t.Fatalf("status=%s decision=%+v", rep.Status, rep.Decision)
	}
	if len(rep.ChangedFiles) != 1 || rep.ChangedFiles[0] != "calc/extra.go" {
		t.Fatalf("changed %v", rep.ChangedFiles)
	}
	if rep.Verification == nil || !rep.Verification.Passed() {
		t.Fatalf("verification %+v", rep.Verification)
	}
	var cmds []string
	for _, r := range rep.Verification.Results {
		cmds = append(cmds, r.Check.String()+"="+r.Status)
	}
	joined := strings.Join(cmds, ",")
	if !strings.Contains(joined, "go test ./calc=passed") || strings.Contains(joined, "go test ./...") {
		t.Fatalf("tests must be targeted to the changed package: %s", joined)
	}
	if !rep.Reported.Reported || rep.Reported.InputTokens != 100 || rep.Estimated.PromptTokens == 0 {
		t.Fatalf("usage %+v est %+v", rep.Reported, rep.Estimated)
	}
	recs := providertest.ReadRecords(t, e.rec)
	if len(recs) != 1 {
		t.Fatalf("expected exactly one provider call, got %d", len(recs))
	}
	prompt := recs[0].Stdin
	for _, want := range []string{"<task>", "calc/calc.go", "## Verification", "go test"} {
		if !strings.Contains(prompt, want) {
			t.Errorf("prompt missing %q", want)
		}
	}
	if strings.Contains(prompt, "auth/login.go lines") {
		t.Error("irrelevant auth file included in context")
	}
	ms, _ := metrics.Load(e.root)
	if len(ms) != 1 || ms[0].Provider != "claude" || !ms[0].Reported.Reported {
		t.Fatalf("metrics %+v", ms)
	}
	sessions, _ := session.Open(e.root).List()
	if len(sessions) != 1 || sessions[0].ProviderSessionID == "" || len(sessions[0].SentChunks) == 0 {
		t.Fatalf("session %+v", sessions)
	}
	mem, _ := memory.Load(e.root)
	if len(mem.Items) != 1 || !mem.Items[0].Summary {
		t.Fatalf("memory %+v", mem.Items)
	}
	if rep.LogDir == "" {
		t.Fatal("logs not kept")
	}
	if _, err := os.Stat(filepath.Join(rep.LogDir, "prompt-1-implement.md")); err != nil {
		t.Fatal(err)
	}
}

func TestRunTargetedFixLoop(t *testing.T) {
	e := setup(t, "fail_then_fix")
	rep, err := e.engine(t).Run(context.Background(), RunOptions{Task: "Add a helper to the calc package"})
	if err != nil {
		t.Fatalf("%v status=%s warnings=%v", err, rep.Status, rep.Warnings)
	}
	if rep.Status != StatusSuccess || rep.FixAttempts != 1 {
		t.Fatalf("status=%s attempts=%d", rep.Status, rep.FixAttempts)
	}
	recs := providertest.ReadRecords(t, e.rec)
	if len(recs) != 2 {
		t.Fatalf("calls = %d", len(recs))
	}
	fixArgs := strings.Join(recs[1].Args, " ")
	if !strings.Contains(fixArgs, "--resume 11111111-2222-3333-4444-555555555555") {
		t.Fatalf("fix must resume the same session: %s", fixArgs)
	}
	fix := recs[1].Stdin
	if !strings.Contains(fix, "Failing checks") || !strings.Contains(fix, "extra.go") {
		t.Fatalf("fix prompt lacks failure context:\n%s", fix)
	}
	if len(fix) >= len(recs[0].Stdin)*2 {
		t.Fatalf("fix prompt unexpectedly large: %d vs %d", len(fix), len(recs[0].Stdin))
	}
	if !strings.Contains(fix, "Unchanged since provided earlier") && !strings.Contains(fix, "Project overview unchanged") {
		t.Errorf("session dedup not applied in fix prompt:\n%s", fix)
	}
}

func TestRunVerificationFailureReported(t *testing.T) {
	e := setup(t, "fail_then_fix")
	e.cfg.Quality.MaxFixAttempts = 0
	rep, err := e.engine(t).Run(context.Background(), RunOptions{Task: "Add a helper to the calc package"})
	if !errors.Is(err, ErrVerificationFailed) || rep.Status != StatusVerificationFailed {
		t.Fatalf("err=%v status=%s", err, rep.Status)
	}
}

func TestRunSecurityTaskGetsCrossReview(t *testing.T) {
	e := setup(t, "edit")
	rep, err := e.engine(t).Run(context.Background(), RunOptions{Task: "Fix password comparison in CheckPassword to be constant time"})
	if err != nil {
		t.Fatalf("%v %v", err, rep.Warnings)
	}
	if !rep.Decision.Review || rep.ReviewProvider != "antigravity" || rep.ReviewText == "" {
		t.Fatalf("review missing: %+v", rep)
	}
	recs := providertest.ReadRecords(t, e.rec)
	last := recs[len(recs)-1]
	args := strings.Join(last.Args, " ")
	if !strings.Contains(args, "--mode plan") || strings.Contains(args, "--conversation") {
		t.Fatalf("reviewer must be read-only in a fresh session: %s", args)
	}
	if !strings.Contains(last.Stdin, "Changes under review") || !strings.Contains(last.Stdin, "+func AgyAdded") && !strings.Contains(last.Stdin, "extra.go") {
		t.Fatalf("review prompt lacks diff:\n%s", last.Stdin)
	}
}

func TestRunQuestionReadOnlyNoVerify(t *testing.T) {
	e := setup(t, "success")
	rep, err := e.engine(t).Run(context.Background(), RunOptions{Task: "Where is Add implemented?"})
	if err != nil {
		t.Fatal(err)
	}
	if rep.Decision.Permission != provider.PermReadOnly || rep.Verification != nil || rep.Status != StatusSuccess {
		t.Fatalf("%+v", rep)
	}
	args := strings.Join(providertest.ReadRecords(t, e.rec)[0].Args, " ")
	if !strings.Contains(args, "--permission-mode dontAsk") {
		t.Fatalf("args %s", args)
	}
}

func TestDryRunDoesNotInvoke(t *testing.T) {
	e := setup(t, "success")
	rep, err := e.engine(t).Run(context.Background(), RunOptions{Task: "Add a Subtract function to calc", DryRun: true})
	if err != nil || rep.Status != StatusDryRun || !strings.Contains(rep.Prompt, "calc/calc.go") {
		t.Fatalf("%v %+v", err, rep.Status)
	}
	if _, err := os.Stat(e.rec); !os.IsNotExist(err) {
		t.Fatal("dry run invoked the provider")
	}
	if rep.Timings.Prepare <= 0 || rep.Timings.Agent != 0 {
		t.Fatalf("dry run timings: %+v (prepare must be measured, agent must be 0)", rep.Timings)
	}
}

func TestContinueSessionDedup(t *testing.T) {
	e := setup(t, "success")
	eng := e.engine(t)
	if _, err := eng.Run(context.Background(), RunOptions{Task: "Explain how Add works in calc.go?"}); err != nil {
		t.Fatal(err)
	}
	rep, err := eng.Run(context.Background(), RunOptions{Task: "Explain how Add in calc.go handles overflow?", Continue: true})
	if err != nil {
		t.Fatal(err)
	}
	recs := providertest.ReadRecords(t, e.rec)
	if len(recs) != 2 || !strings.Contains(strings.Join(recs[1].Args, " "), "--resume") {
		t.Fatalf("second call did not resume: %+v", recs)
	}
	if rep.Invocations[0].Pack.DedupRemovedTokens <= 0 {
		t.Fatalf("no dedup on resumed turn: %+v", rep.Invocations[0].Pack)
	}
}

func TestNoProviderAvailable(t *testing.T) {
	e := setup(t, "logged_out")
	_, err := e.engine(t).Run(context.Background(), RunOptions{Task: "Add a helper"})
	if !errors.Is(err, router.ErrNoProvider) {
		t.Fatalf("err=%v", err)
	}
}

func TestFullPermissionNeedsConfirmation(t *testing.T) {
	e := setup(t, "edit")
	_, err := e.engine(t).Run(context.Background(), RunOptions{Task: "Add a helper", Permission: provider.PermFull})
	if !errors.Is(err, ErrNeedsConfirmation) {
		t.Fatalf("err=%v", err)
	}
}

func TestUltraBypassDropsDenyRules(t *testing.T) {
	e := setup(t, "edit")
	if _, err := e.engine(t).Run(context.Background(), RunOptions{Task: "Add a helper", Permission: provider.PermUltra}); !errors.Is(err, ErrNeedsConfirmation) {
		t.Fatalf("ultra without confirmation: %v", err)
	}
	if _, err := e.engine(t).Run(context.Background(), RunOptions{Task: "Add a helper to the calc package", Agent: "claude",
		Permission: provider.PermUltra, ConfirmFull: true}); err != nil {
		t.Fatal(err)
	}
	args := strings.Join(taskRecord(t, e.rec).Args, " ")
	if !strings.Contains(args, "--permission-mode bypassPermissions") || strings.Contains(args, "--disallowedTools") {
		t.Fatalf("args %q", args)
	}
}

func TestAutoPermissionMode(t *testing.T) {
	e := setup(t, "edit")
	if _, err := e.engine(t).Run(context.Background(), RunOptions{Task: "Add a helper to the calc package", Agent: "claude",
		Permission: provider.PermAuto}); err != nil {
		t.Fatal(err)
	}
	if args := strings.Join(taskRecord(t, e.rec).Args, " "); !strings.Contains(args, "--permission-mode auto") {
		t.Fatalf("args %q", args)
	}
}

func TestReviewCommandCrossAgent(t *testing.T) {
	e := setup(t, "edit")
	eng := e.engine(t)
	if _, err := eng.Run(context.Background(), RunOptions{Task: "Add a helper to the calc package", Agent: "claude"}); err != nil {
		t.Fatal(err)
	}
	rep, err := eng.Review(context.Background(), ReviewOptions{CrossMode: true})
	if err != nil {
		t.Fatal(err)
	}
	if rep.ReviewProvider != "antigravity" || rep.ReviewText == "" {
		t.Fatalf("%+v", rep)
	}
}

func TestWorktreeIsolation(t *testing.T) {
	e := setup(t, "edit")
	// .rorch must be ignored for the clean-tree check to pass after first use.
	rep, err := e.engine(t).Run(context.Background(), RunOptions{Task: "Add a helper to the calc package", Isolate: true})
	if err != nil {
		t.Fatalf("%v %v", err, rep.Warnings)
	}
	if rep.WorktreeBranch == "" || !strings.Contains(rep.WorkDir, "worktrees") {
		t.Fatalf("%+v", rep)
	}
	if _, err := os.Stat(filepath.Join(e.root, "calc/extra.go")); !os.IsNotExist(err) {
		t.Fatal("isolated run modified the main working tree")
	}
	if _, err := os.Stat(filepath.Join(rep.WorkDir, "calc/extra.go")); err != nil {
		t.Fatal("change missing in worktree")
	}
}

func TestMemorySummaryIsFactual(t *testing.T) {
	e := setup(t, "edit")
	t.Setenv("FAKE_WRITE", "notes/scratch.txt") // the fake ignores read-only mode; keep it out of the build
	if _, err := e.engine(t).Run(context.Background(), RunOptions{Task: "Where is Add implemented?"}); err != nil {
		t.Fatal(err)
	}
	m, err := memory.Load(e.root)
	if err != nil {
		t.Fatal(err)
	}
	if len(m.Items) != 0 {
		t.Fatalf("question answers must not be stored as memory: %+v", m.Items)
	}
	t.Setenv("FAKE_WRITE", "calc/helper.go")
	if _, err := e.engine(t).Run(context.Background(), RunOptions{Task: "Add a helper to the calc package", NewSession: true}); err != nil {
		t.Fatal(err)
	}
	m, _ = memory.Load(e.root)
	if len(m.Items) != 1 {
		t.Fatalf("want one summary, got %+v", m.Items)
	}
	txt := m.Items[0].Text
	if !strings.Contains(txt, "calc/helper.go") || !strings.Contains(txt, "verified by ROrchestrator") || !strings.Contains(txt, "go test") {
		t.Fatalf("summary not factual: %q", txt)
	}
}

// invocationRecorder records InvocationReporter calls.
type invocationRecorder struct {
	NopReporter
	mu    sync.Mutex
	infos []InvocationInfo
}

func (r *invocationRecorder) Invocation(i InvocationInfo) {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.infos = append(r.infos, i)
}

func TestReporterLearnsEachInvocation(t *testing.T) {
	e := setup(t, "edit")
	eng := e.engine(t)
	rec := &invocationRecorder{}
	eng.Out = rec
	if _, err := eng.Run(context.Background(), RunOptions{Task: "Add a helper to the calc package"}); err != nil {
		t.Fatal(err)
	}
	if len(rec.infos) == 0 || rec.infos[0].Provider != "claude" || rec.infos[0].Role != "implement" {
		t.Fatalf("invocations %+v", rec.infos)
	}
}
