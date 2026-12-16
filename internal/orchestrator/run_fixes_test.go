package orchestrator

import (
	"context"
	"errors"
	"strings"
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/metrics"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/provider/providertest"
	"github.com/RidTheWann/ROrchestrator/internal/router"
	"github.com/RidTheWann/ROrchestrator/internal/session"
)

// A failed call of a resumed conversation must not mark its context as
// sent: the provider may never have received it.
func TestFailedResumedCallKeepsDedupState(t *testing.T) {
	e := setup(t, "success")
	e.cfg.General.AutoFailover = false
	eng := e.engine(t)
	if _, err := eng.Run(context.Background(), RunOptions{Task: "Explain how Add works in calc.go?", Agent: "claude"}); err != nil {
		t.Fatal(err)
	}
	before := onlySession(t, e.root)
	if len(before.SentChunks) == 0 {
		t.Fatal("first turn recorded no sent chunks")
	}

	t.Setenv("FAKE_SCENARIO", "error_result")
	rep, err := eng.Run(context.Background(), RunOptions{Task: "Explain how CheckPassword in auth/login.go compares passwords?", Agent: "claude", Continue: true})
	if err == nil {
		t.Fatalf("failing call succeeded: %+v", rep.Status)
	}
	if len(rep.Invocations) == 0 || !rep.Invocations[0].Resumed || rep.Invocations[0].Pack.ChunksIncluded == 0 {
		t.Fatalf("second turn did not resume with new context: %+v", rep.Invocations)
	}
	after := onlySession(t, e.root)
	if len(after.SentChunks) != len(before.SentChunks) || after.ProjectMapHash != before.ProjectMapHash || after.PrefixHash != before.PrefixHash {
		t.Fatalf("dedup state changed by a failed call: %d -> %d chunks, map %q -> %q",
			len(before.SentChunks), len(after.SentChunks), before.ProjectMapHash, after.ProjectMapHash)
	}
	for k, v := range after.SentChunks {
		if before.SentChunks[k] != v {
			t.Fatalf("chunk %s changed by a failed call", k)
		}
	}
	if n := len(after.Turns); n == 0 || after.Turns[n-1].Status != "error" {
		t.Fatalf("failed turn not recorded: %+v", after.Turns)
	}
}

// A call that did nothing because an action was denied is recorded as
// failed everywhere: in the report, the session and the metrics.
func TestDeniedActionRecordedAsFailure(t *testing.T) {
	e := setup(t, "denied")
	rep, err := e.engine(t).Run(context.Background(), RunOptions{Task: "list the files in this folder and add a README", Agent: "antigravity"})
	if err == nil || rep.Status != StatusProviderError || rep.FailureCategory != FailureTaskExecution {
		t.Fatalf("status %s (%s), err %v", rep.Status, rep.FailureCategory, err)
	}
	ms, err := metrics.Load(e.root)
	if err != nil || len(ms) == 0 {
		t.Fatalf("metrics %v %+v", err, ms)
	}
	if last := ms[len(ms)-1]; last.Status != "error" || last.ErrorCategory != string(FailureTaskExecution) {
		t.Fatalf("metrics recorded %q/%q, want error/%s", last.Status, last.ErrorCategory, FailureTaskExecution)
	}
	ss, _ := session.Open(e.root).List()
	for _, s := range ss {
		if n := len(s.Turns); n > 0 && s.Turns[n-1].Status != "error" {
			t.Fatalf("session turn recorded %q", s.Turns[n-1].Status)
		}
		if s.LastExecution != nil && s.LastExecution.Status != "error" {
			t.Fatalf("session execution recorded %q", s.LastExecution.Status)
		}
		if len(s.SentChunks) != 0 {
			t.Fatal("a call that did nothing marked its context as sent")
		}
	}
}

// When the backup provider cannot be set up, the failure stays the
// primary's: the decision, the report and the error name the primary.
func TestFailoverSetupFailureKeepsPrimary(t *testing.T) {
	e := setup(t, "error_result")
	eng := e.engine(t)
	ctx := context.Background()
	// A cached model list for agy, so an unknown model override fails
	// agy's model routing.
	var found bool
	for _, s := range eng.DetectProviders(ctx, true) {
		if s.Name == "antigravity" {
			found = true
			cat, err := eng.ModelCatalog(ctx, "antigravity", nil, s.Installation.Capabilities, true, true)
			if err != nil || cat == nil || len(cat.Models) == 0 {
				t.Skipf("no agy model catalog (%v)", err)
			}
		}
	}
	if !found {
		t.Fatal("antigravity not detected")
	}
	rep, err := eng.Run(ctx, RunOptions{Task: "Add a helper to the calc package",
		ModelOverrides: map[string]string{"antigravity": "no-such-model"}})
	if err == nil {
		t.Fatal("run succeeded")
	}
	if rep.Decision.Primary != "claude" || rep.FailoverFrom != "" {
		t.Fatalf("primary %q, failover from %q: the switch was committed although the backup could not be set up", rep.Decision.Primary, rep.FailoverFrom)
	}
	if !strings.HasPrefix(err.Error(), "claude:") {
		t.Fatalf("error attributed to the wrong provider: %v", err)
	}
	if rep.Route == nil || rep.Route.Provider != "claude" {
		t.Fatalf("route %+v", rep.Route)
	}
	warned := false
	for _, w := range rep.Warnings {
		if strings.Contains(w, "failover to antigravity not possible") {
			warned = true
		}
		if strings.Contains(w, "automatically failing over") {
			t.Fatalf("reported a failover that did not happen: %q", w)
		}
	}
	if !warned {
		t.Fatalf("missing warning: %v", rep.Warnings)
	}
	for _, inv := range rep.Invocations {
		if inv.Provider != "claude" {
			t.Fatalf("backup invoked: %+v", rep.Invocations)
		}
	}
}

// A bypass policy needs confirmation in the arena too, and a provider
// named twice competes once.
func TestCompeteConfirmationAndDuplicateProviders(t *testing.T) {
	e := setup(t, "edit")
	for _, perm := range []string{provider.PermFull, provider.PermUltra} {
		e.cfg.Permissions.Policy = perm
		_, err := e.engine(t).Compete(context.Background(), CompeteOptions{Task: "add a helper"})
		if !errors.Is(err, ErrNeedsConfirmation) {
			t.Fatalf("%s: err = %v, want ErrNeedsConfirmation", perm, err)
		}
	}
	if recs := providertest.ReadRecords(t, e.rec); len(executions(recs)) != 0 {
		for _, r := range recs {
			if len(r.Args) > 0 && r.Args[0] != "auth" && r.Args[0] != "models" {
				t.Fatalf("a provider ran without confirmation: %+v", r.Args)
			}
		}
	}
	e.cfg.Permissions.Policy = provider.PermEdit
	rep, err := e.engine(t).Compete(context.Background(), CompeteOptions{Task: "add a helper", Providers: []string{"claude", "claude"}})
	if !errors.Is(err, router.ErrNoProvider) {
		t.Fatalf("duplicate providers: err = %v, candidates %d", err, len(rep.Candidates))
	}
}

// When git cannot say what the agent changed, the run is not reported as
// "no changes" and verification still runs.
func TestUnknownChangesAreNotNoChanges(t *testing.T) {
	e := setup(t, "edit")
	// The agent corrupts git's index: git can no longer list changes.
	t.Setenv("FAKE_WRITE", ".git/index")
	rep, _ := e.engine(t).Run(context.Background(), RunOptions{Task: "Add a helper to the calc package", Agent: "claude"})
	if rep.Status == StatusNoChanges {
		t.Fatalf("unknown changes reported as no changes (warnings %v)", rep.Warnings)
	}
	if !strings.Contains(strings.Join(rep.Warnings, "\n"), "could not inspect changes") {
		t.Fatalf("no warning about the failed inspection: %v", rep.Warnings)
	}
	if rep.Verification == nil || rep.Verification.Ran == 0 {
		t.Fatalf("verification skipped: status %s, %+v", rep.Status, rep.Verification)
	}
}

// An arena competitor whose changes cannot be inspected is an error, not a
// candidate without changes.
func TestCompeteUnknownChangesAreAnError(t *testing.T) {
	e := setup(t, "edit")
	// In a worktree .git is a file pointing at the repository: the agent
	// overwrites it, so git no longer works there.
	t.Setenv("FAKE_WRITE", ".git")
	rep, err := e.engine(t).Compete(context.Background(), CompeteOptions{Task: "add a helper", NoVerify: true})
	if err != nil {
		t.Fatal(err)
	}
	for _, c := range rep.Candidates {
		if c.Status != StatusProviderError || !strings.Contains(c.Error, "could not inspect") {
			t.Fatalf("%s: status %s error %q", c.Provider, c.Status, c.Error)
		}
	}
	if rep.Winner != "" {
		t.Fatalf("winner %q chosen without known changes", rep.Winner)
	}
}

// In worktree isolation the fix loop reads the code the agent wrote in the
// worktree, not the unchanged project.
func TestWorktreeFixLoopReadsWorktree(t *testing.T) {
	e := setup(t, "fail_then_fix")
	rep, err := e.engine(t).Run(context.Background(), RunOptions{Task: "Add a helper to the calc package", Agent: "claude", Isolate: true})
	if err != nil {
		t.Fatalf("%v status=%s warnings=%v", err, rep.Status, rep.Warnings)
	}
	if rep.FixAttempts != 1 || !strings.Contains(rep.WorkDir, "worktrees") {
		t.Fatalf("attempts %d workdir %s", rep.FixAttempts, rep.WorkDir)
	}
	var fix string
	for _, r := range providertest.ReadRecords(t, e.rec) {
		if strings.Contains(r.Stdin, "Failing checks") {
			fix = r.Stdin
		}
	}
	if !strings.Contains(fix, "func Broken") {
		t.Fatalf("fix prompt lacks the worktree's code:\n%s", fix)
	}
}

func TestRecordChangesChecksEveryFix(t *testing.T) {
	eng := &Engine{Root: t.TempDir(), Out: NopReporter{}}
	rep := &RunReport{}
	sess := session.New("claude", eng.Root, "fp", "", eng.Root)
	eng.recordChanges(rep, sess, []string{"calc/extra.go", ".github/workflows/ci.yml"})
	eng.recordChanges(rep, sess, []string{"calc/extra.go", ".github/workflows/ci.yml", ".gitmodules"})
	if strings.Join(rep.SensitiveChanges, ",") != ".github/workflows/ci.yml,.gitmodules" {
		t.Fatalf("sensitive %v", rep.SensitiveChanges)
	}
	if n := strings.Count(strings.Join(rep.Warnings, "\n"), "ci.yml"); n != 1 {
		t.Fatalf("ci.yml warned %d times", n)
	}
	if strings.Join(sess.State.FilesTouched, ",") != ".github/workflows/ci.yml,.gitmodules,calc/extra.go" {
		t.Fatalf("files touched %v", sess.State.FilesTouched)
	}
}
