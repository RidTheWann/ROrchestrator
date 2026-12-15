package orchestrator

import (
	"context"
	"errors"
	"strings"
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/checkpoint"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/provider/providertest"
	"github.com/RidTheWann/ROrchestrator/internal/session"
)

const sessionContextLabel = "Session context from ROrchestrator"

func onlySession(t *testing.T, root string) *session.Session {
	t.Helper()
	ss, err := session.Open(root).List()
	if err != nil || len(ss) != 1 {
		t.Fatalf("sessions %v %+v", err, ss)
	}
	return ss[0]
}

// executions drops model-listing calls (agy models) from recorded calls.
func executions(recs []providertest.Record) []providertest.Record {
	var out []providertest.Record
	for _, r := range recs {
		if len(r.Args) > 0 && r.Args[0] == "models" {
			continue
		}
		out = append(out, r)
	}
	return out
}

func TestTransferSessionEndToEnd(t *testing.T) {
	e := setup(t, "edit")
	e.cfg.General.AutoFailover = false
	eng := e.engine(t)
	if _, err := eng.Run(context.Background(), RunOptions{Task: "Add a helper to the calc package", Agent: "claude", NoVerify: true, NoReview: true}); err != nil {
		t.Fatal(err)
	}
	src := onlySession(t, e.root)
	if src.Provider != "claude" || src.ProviderSessionID == "" || src.Routing == nil || src.LastExecution == nil || src.LastExecution.Status != "ok" {
		t.Fatalf("source session %+v", src)
	}

	if _, err := eng.TransferSession(TransferOptions{SessionID: src.ID, To: "nope"}); err == nil {
		t.Fatal("unknown target provider accepted")
	}
	if _, err := eng.TransferSession(TransferOptions{SessionID: src.ID, To: "claude"}); err == nil {
		t.Fatal("transfer to the same identity accepted")
	}

	dst, err := eng.TransferSession(TransferOptions{SessionID: src.ID, To: "antigravity", Reason: "claude quota low"})
	if err != nil {
		t.Fatal(err)
	}
	if dst.Provider != "antigravity" || dst.ProviderSessionID != "" || dst.ParentSessionID != src.ID || !dst.PendingTransfer() {
		t.Fatalf("transfer session %+v", dst)
	}
	if len(dst.Turns) != 0 || len(dst.SentChunks) != 0 || dst.State.Task != src.State.Task {
		t.Fatalf("transfer must copy structured state only: %+v", dst)
	}
	srcAfter, err := session.Open(e.root).Get(src.ID)
	if err != nil {
		t.Fatal(err)
	}
	if n := len(srcAfter.ProviderChanges); n != 1 || !strings.HasPrefix(srcAfter.ProviderChanges[0].To, "antigravity") || srcAfter.ProviderChanges[0].ToSession != dst.ID {
		t.Fatalf("source does not record the transfer: %+v", srcAfter.ProviderChanges)
	}
	if srcAfter.ProviderSessionID != src.ProviderSessionID {
		t.Fatal("source native session changed")
	}

	before := len(providertest.ReadRecords(t, e.rec))
	if _, err := eng.Run(context.Background(), RunOptions{Task: "Continue: add a test for the helper", Agent: "antigravity", SessionID: dst.ID, NoVerify: true, NoReview: true}); err != nil {
		t.Fatal(err)
	}
	recs := executions(providertest.ReadRecords(t, e.rec)[before:])
	if len(recs) != 1 {
		t.Fatalf("executions %d", len(recs))
	}
	args := strings.Join(recs[0].Args, " ")
	if strings.Contains(args, "--conversation") || strings.Contains(args, src.ProviderSessionID) || strings.Contains(recs[0].Stdin, src.ProviderSessionID) {
		t.Fatalf("native session identity leaked into the transfer: %s", args)
	}
	for _, want := range []string{sessionContextLabel, "Add a helper to the calc package", "Origin", "claude"} {
		if !strings.Contains(recs[0].Stdin, want) {
			t.Errorf("transfer prompt missing %q", want)
		}
	}
	dstAfter, err := session.Open(e.root).Get(dst.ID)
	if err != nil {
		t.Fatal(err)
	}
	if dstAfter.ProviderSessionID == "" || dstAfter.PendingTransfer() || dstAfter.Transfer == nil || !dstAfter.Transfer.Delivered {
		t.Fatalf("transfer not marked delivered: %+v", dstAfter.Transfer)
	}

	// The next turn resumes the new native session; the package is not
	// sent again.
	if _, err := eng.Run(context.Background(), RunOptions{Task: "One more change", Agent: "antigravity", SessionID: dst.ID, NoVerify: true, NoReview: true}); err != nil {
		t.Fatal(err)
	}
	recs = providertest.ReadRecords(t, e.rec)
	last := recs[len(recs)-1]
	if !strings.Contains(strings.Join(last.Args, " "), "--conversation "+dstAfter.ProviderSessionID) || strings.Contains(last.Stdin, sessionContextLabel) {
		t.Fatalf("second turn must resume natively without the package: %v", last.Args)
	}
}

func TestNativeSessionMissingContinuesWithContextPackage(t *testing.T) {
	e := setup(t, "edit")
	e.cfg.General.AutoFailover = false
	eng := e.engine(t)
	if _, err := eng.Run(context.Background(), RunOptions{Task: "Add a helper to the calc package", Agent: "claude", NoVerify: true, NoReview: true}); err != nil {
		t.Fatal(err)
	}
	s := onlySession(t, e.root)

	t.Setenv("FAKE_RESUME_MISSING", "1")
	if _, err := eng.Run(context.Background(), RunOptions{Task: "Continue the helper", Agent: "claude", SessionID: s.ID, NoVerify: true, NoReview: true}); err == nil {
		t.Fatal("run against a missing native session succeeded")
	}
	got, err := session.Open(e.root).Get(s.ID)
	if err != nil {
		t.Fatal(err)
	}
	if got.Status != session.StatusNativeMissing {
		t.Fatalf("status %q, want native_missing", got.Status)
	}

	t.Setenv("FAKE_RESUME_MISSING", "")
	if _, err := eng.Run(context.Background(), RunOptions{Task: "Continue the helper", Agent: "claude", SessionID: s.ID, NoVerify: true, NoReview: true}); err != nil {
		t.Fatal(err)
	}
	recs := providertest.ReadRecords(t, e.rec)
	last := recs[len(recs)-1]
	if strings.Contains(strings.Join(last.Args, " "), "--resume") || !strings.Contains(last.Stdin, sessionContextLabel) {
		t.Fatalf("expected a new native session with a context package: %v", last.Args)
	}
	got, _ = session.Open(e.root).Get(s.ID)
	if got.Status == session.StatusNativeMissing || got.ProviderSessionID == "" {
		t.Fatalf("session not recovered: %+v", got)
	}
}

func TestInterruptedExecutionRecoveredOnNextRun(t *testing.T) {
	e := setup(t, "edit")
	eng := e.engine(t)
	if _, err := eng.Run(context.Background(), RunOptions{Task: "Add a helper to the calc package", Agent: "claude", NoVerify: true, NoReview: true}); err != nil {
		t.Fatal(err)
	}
	s := onlySession(t, e.root)
	// Simulate a crash: an execution recorded by a process that no longer
	// exists and never finished.
	st := session.Open(e.root)
	st.BeginExecution(s, "run-crashed", "implement")
	if _, err := st.Update(s.ID, func(x *session.Session) error {
		if x.Status != session.StatusRunning {
			t.Fatalf("not running: %q", x.Status)
		}
		x.LastExecution.PID = 0x7ffffffe
		return nil
	}); err != nil {
		t.Fatal(err)
	}
	if _, err := eng.Run(context.Background(), RunOptions{Task: "Explain what main.go does", Agent: "antigravity", NoVerify: true, NoReview: true}); err != nil {
		t.Fatal(err)
	}
	got, err := session.Open(e.root).Get(s.ID)
	if err != nil {
		t.Fatal(err)
	}
	if got.Status != session.StatusInterrupted || got.LastExecution == nil || !got.LastExecution.Interrupted {
		t.Fatalf("crashed execution not recovered: status=%q exec=%+v", got.Status, got.LastExecution)
	}
}

func TestCheckpointLinksSession(t *testing.T) {
	e := setup(t, "edit")
	eng := e.engine(t)
	if _, err := eng.Run(context.Background(), RunOptions{Task: "Add a helper to the calc package", Agent: "claude", NoVerify: true, NoReview: true}); err != nil {
		t.Fatal(err)
	}
	s := onlySession(t, e.root)
	cp, err := eng.CreateCheckpoint(context.Background(), "before-refactor", s)
	if err != nil {
		t.Fatal(err)
	}
	if cp.Session == nil || cp.Session.SessionID != s.ID || cp.Session.Provider != "claude" || cp.Session.Task == "" {
		t.Fatalf("checkpoint session ref %+v", cp.Session)
	}
	list, err := checkpoint.Open(e.root).List()
	if err != nil || len(list) != 1 || list[0].Session == nil || list[0].Session.SessionID != s.ID {
		t.Fatalf("persisted checkpoint %v %+v", err, list)
	}
	got, _ := session.Open(e.root).Get(s.ID)
	if got.LastCheckpoint != cp.ID {
		t.Fatalf("session does not reference checkpoint: %q vs %q", got.LastCheckpoint, cp.ID)
	}
}

func TestAdapterInitFailureMakesProviderUnusable(t *testing.T) {
	e := setup(t, "edit")
	eng := e.engine(t)
	eng.initErrs = map[string]error{"claude": errors.New("profile store unavailable")}
	for _, st := range eng.DetectProviders(context.Background(), true) {
		switch st.Name {
		case "claude":
			if !strings.Contains(st.Error, "adapter initialization failed") || st.Installed || st.Auth.State == provider.AuthOK {
				t.Fatalf("claude status %+v", st)
			}
		case "antigravity":
			if st.Error != "" || !st.Installed {
				t.Fatalf("antigravity affected: %+v", st)
			}
		}
	}
}
