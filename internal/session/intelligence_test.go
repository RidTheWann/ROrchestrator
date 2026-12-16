package session

import (
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/fsutil"
)

func saved(t *testing.T, st *Store, s *Session) *Session {
	t.Helper()
	if err := st.Save(s); err != nil {
		t.Fatal(err)
	}
	return s
}

func TestMigrateV3RecordAndRewriteAsV4(t *testing.T) {
	root := t.TempDir()
	st := Open(root)
	// A v0.8 (schema v3) record written by the previous release.
	v3 := map[string]any{
		"id": "s-20261201-100000-aaaaaa", "provider": "claude", "account_id": "work", "provider_session_id": "native-1",
		"model": "opus", "project_root": root, "fingerprint": "fp", "work_dir": root,
		"created_at": "2026-12-01T10:00:00Z", "updated_at": "2026-12-01T10:05:00Z",
		"turns":       []map[string]any{{"at": "2026-12-01T10:05:00Z", "run_id": "run-1", "role": "implement", "task": "add x", "status": "ok"}},
		"sent_chunks": nil, "state": map[string]any{"task": "add x"},
	}
	if err := fsutil.WriteVersionedJSON(filepath.Join(st.dir, "s-20261201-100000-aaaaaa.json"), schemaName, 3, v3); err != nil {
		t.Fatal(err)
	}
	s, err := st.Get("s-20261201-100000-aaaaaa")
	if err != nil {
		t.Fatal(err)
	}
	if s.Status != StatusActive || s.ContextVersion != 1 || s.AccountID != "work" || s.SentChunks == nil || s.Model != "opus" {
		t.Fatalf("migrated: %+v", s)
	}
	// Session IDs and native IDs are preserved; lookups keep working.
	if g, err := st.Get("native-1"); err != nil || g.ID != s.ID {
		t.Fatalf("lookup by native id: %v", err)
	}
	saved(t, st, s)
	var env fsutil.Envelope
	b, _ := os.ReadFile(st.path(s.ID))
	if err := jsonUnmarshal(b, &env); err != nil || env.Version != schemaVersion || env.Checksum == "" {
		t.Fatalf("not rewritten as checksummed v%d: v%d %q", schemaVersion, env.Version, env.Checksum)
	}
}

func TestCorruptionDetected(t *testing.T) {
	root := t.TempDir()
	st := Open(root)
	s := New("claude", root, "fp", "main", root)
	s.ProviderSessionID = "n1"
	s.State.Task = "fix <html> & \"quotes\" – ünïcode"
	saved(t, st, s)
	if g, err := st.Get(s.ID); err != nil || g.State.Task != s.State.Task {
		t.Fatalf("round trip with escapes: %v", err)
	}
	b, _ := os.ReadFile(st.path(s.ID))
	tampered := strings.Replace(string(b), `"n1"`, `"n2"`, 1)
	if err := os.WriteFile(st.path(s.ID), []byte(tampered), 0o600); err != nil {
		t.Fatal(err)
	}
	// Truncated (interrupted non-atomic write by another tool).
	if err := os.WriteFile(filepath.Join(st.dir, "s-broken.json"), b[:len(b)/2], 0o600); err != nil {
		t.Fatal(err)
	}
	all, probs, err := st.Scan()
	if err != nil || len(all) != 0 || len(probs) != 2 {
		t.Fatalf("scan: %d sessions, problems %+v, %v", len(all), probs, err)
	}
	for _, p := range probs {
		if !p.Corrupt {
			t.Fatalf("not flagged corrupt: %+v", p)
		}
	}
	// A corrupt record must not load, and must not be reported as missing.
	if _, err := st.Get(s.ID); !errors.Is(err, ErrCorrupt) || errors.Is(err, ErrNotFound) {
		t.Fatalf("corrupt record: %v", err)
	}
	if _, err := st.Get("s-broken"); !errors.Is(err, ErrCorrupt) {
		t.Fatalf("truncated record: %v", err)
	}
	if _, err := st.Get("s-bro"); !errors.Is(err, ErrCorrupt) {
		t.Fatalf("truncated record by prefix: %v", err)
	}
	if _, err := st.Update(s.ID, func(*Session) error { return nil }); !errors.Is(err, ErrCorrupt) {
		t.Fatalf("update of corrupt record: %v", err)
	}
}

func TestGetNewerSchemaIsNotNotFound(t *testing.T) {
	root := t.TempDir()
	st := Open(root)
	id := "s-20991231-000000-ffffff"
	if err := fsutil.WriteVersionedJSONSum(st.path(id), schemaName, schemaVersion+1, map[string]any{"id": id}); err != nil {
		t.Fatal(err)
	}
	_, err := st.Get(id)
	if !errors.Is(err, ErrUnsupportedVersion) || !errors.Is(err, fsutil.ErrSchemaMismatch) || errors.Is(err, ErrNotFound) || errors.Is(err, ErrCorrupt) {
		t.Fatalf("newer record: %v", err)
	}
	if _, err := st.Get("s-missing"); !errors.Is(err, ErrNotFound) {
		t.Fatalf("missing record: %v", err)
	}
	_, probs, _ := st.Scan()
	if len(probs) != 1 || probs[0].Corrupt {
		t.Fatalf("newer record flagged corrupt: %+v", probs)
	}
}

// A long-running execution on this machine stays running while its process
// lives, however old it is: staleAfter only bounds trust in other machines.
func TestRecoverInterruptedKeepsLongRunningLocalExecutions(t *testing.T) {
	root := t.TempDir()
	st := Open(root)
	old := time.Now().Add(-48 * time.Hour)
	for _, pid := range []int{os.Getpid(), os.Getppid()} {
		s := New("claude", root, "fp", "main", root)
		s.ProviderSessionID = fmt.Sprintf("n-%d", pid)
		s.Status = StatusRunning
		s.LastExecution = &Execution{RunID: "r", StartedAt: old, PID: pid, Host: hostID()}
		saved(t, st, s)
	}
	if marked := st.RecoverInterrupted(time.Minute); len(marked) != 0 {
		t.Fatalf("live local executions marked interrupted: %+v", marked[0].LastExecution)
	}
	// The same age on another machine is stale.
	s := New("claude", root, "fp", "main", root)
	s.ProviderSessionID = "n-remote"
	s.Status = StatusRunning
	s.LastExecution = &Execution{RunID: "r", StartedAt: old, PID: os.Getpid(), Host: "elsewhere"}
	saved(t, st, s)
	if marked := st.RecoverInterrupted(time.Minute); len(marked) != 1 || marked[0].ID != s.ID {
		t.Fatalf("stale remote execution: %d marked", len(marked))
	}
}

func TestLifecycleOperations(t *testing.T) {
	root := t.TempDir()
	st := Open(root)
	s := New("claude", root, "fp", "main", root)
	s.ProviderSessionID = "n1"
	saved(t, st, s)
	if g, err := st.Rename(s.ID, "  Auth refactor  "); err != nil || g.Title != "Auth refactor" || g.DisplayTitle() != "Auth refactor" {
		t.Fatalf("rename: %+v %v", g, err)
	}
	if g, err := st.AddDecision(s.ID, "use JWT, not sessions"); err != nil || len(g.State.Decisions) != 1 || g.ContextVersion != 1 {
		t.Fatalf("decision: %+v %v", g, err)
	}
	_, _ = st.AddDecision(s.ID, "use JWT, not sessions") // duplicate ignored
	if g, _ := st.Get(s.ID); len(g.State.Decisions) != 1 {
		t.Fatal("duplicate decision recorded")
	}
	if g, err := st.Archive(s.ID, true); err != nil || g.Status != StatusArchived || g.ArchivedAt == nil {
		t.Fatalf("archive: %+v %v", g, err)
	}
	if _, err := CheckCompatible(mustGet(t, st, s.ID), "fp", "main"); err == nil {
		t.Fatal("archived session must not resume")
	}
	if r, _ := st.FindReusable("claude", "fp", "main", time.Hour); r != nil {
		t.Fatal("archived session auto-reused")
	}
	if n, _ := st.Prune(0); n != 0 {
		t.Fatal("prune(0)")
	}
	if c, _ := st.Current("fp"); c != nil {
		t.Fatal("archived session reported as current")
	}
	if g, err := st.Archive(s.ID, false); err != nil || g.Status != StatusActive {
		t.Fatalf("unarchive: %+v %v", g, err)
	}
	if c, _ := st.Current("fp"); c == nil || c.ID != s.ID {
		t.Fatal("current session")
	}
	if err := st.Delete(s.ID); err != nil {
		t.Fatal(err)
	}
	if _, err := st.Get(s.ID); !errors.Is(err, ErrNotFound) {
		t.Fatal("deleted session still found")
	}
}

func mustGet(t *testing.T, st *Store, id string) *Session {
	t.Helper()
	s, err := st.Get(id)
	if err != nil {
		t.Fatal(err)
	}
	return s
}

func TestPruneKeepsArchivedAndRetention(t *testing.T) {
	root := t.TempDir()
	st := Open(root)
	var ids []string
	for i := 0; i < 4; i++ {
		s := New("claude", root, "fp", "", root)
		s.ID = fmt.Sprintf("s-%d", i)
		saved(t, st, s)
		ids = append(ids, s.ID)
		time.Sleep(5 * time.Millisecond)
	}
	if _, err := st.Archive(ids[0], true); err != nil { // oldest, archived
		t.Fatal(err)
	}
	if n, _ := st.Prune(2); n != 1 {
		t.Fatalf("prune count %d", n)
	}
	if _, err := st.Get(ids[0]); err != nil {
		t.Fatal("archived session pruned")
	}
	// Retention: age everything, archived stays.
	for _, id := range []string{ids[0], ids[2], ids[3]} {
		p := st.path(id)
		var s Session
		_, _ = fsutil.ReadVersionedJSON(p, schemaName, schemaVersion, &s)
		s.UpdatedAt = time.Now().Add(-48 * time.Hour)
		_ = fsutil.WriteVersionedJSONSum(p, schemaName, schemaVersion, s)
	}
	if n, _ := st.PruneOlderThan(1); n != 2 {
		t.Fatalf("retention pruned %d", n)
	}
	if n, _ := st.PruneOlderThan(0); n != 0 {
		t.Fatal("retention 0 must keep everything")
	}
}

func TestInterruptedExecutionRecovery(t *testing.T) {
	root := t.TempDir()
	st := Open(root)
	s := New("claude", root, "fp", "main", root)
	s.ProviderSessionID = "n1"
	saved(t, st, s)

	// This process starts an execution: not interrupted, not "elsewhere".
	st.BeginExecution(s, "run-1", "implement")
	if g := mustGet(t, st, s.ID); g.Status != StatusRunning || g.RunningElsewhere(time.Hour) {
		t.Fatalf("running in this process: %+v", g.LastExecution)
	}
	if n := len(st.RecoverInterrupted(time.Hour)); n != 0 {
		t.Fatal("live execution of this process marked interrupted")
	}
	// Simulate a crash: the recorded process no longer exists.
	_, _ = st.Update(s.ID, func(x *Session) error { x.LastExecution.PID = deadPID(); return nil })
	marked := st.RecoverInterrupted(time.Hour)
	if len(marked) != 1 || marked[0].Status != StatusInterrupted || !marked[0].LastExecution.Interrupted {
		t.Fatalf("crash not detected: %+v", marked)
	}
	if r, _ := st.FindReusable("claude", "fp", "main", time.Hour); r != nil {
		t.Fatal("interrupted session auto-reused")
	}
	// An execution on another machine is trusted until staleAfter.
	_, _ = st.Update(s.ID, func(x *Session) error {
		x.Status, x.LastExecution = StatusRunning, &Execution{StartedAt: time.Now(), Host: "other", PID: 1}
		return nil
	})
	if g := mustGet(t, st, s.ID); !g.RunningElsewhere(time.Hour) || g.RunningElsewhere(0) {
		t.Fatal("remote execution liveness")
	}
	// Finishing clears the state.
	g := mustGet(t, st, s.ID)
	FinishExecution(g, "ok")
	if g.Status != StatusActive || g.LastExecution.FinishedAt.IsZero() {
		t.Fatalf("finish: %+v", g)
	}
	// Stale temp files from interrupted writes are removed.
	tmp := filepath.Join(st.dir, "."+s.ID+".json.tmp-123")
	_ = os.WriteFile(tmp, []byte("{"), 0o600)
	old := time.Now().Add(-2 * time.Hour)
	_ = os.Chtimes(tmp, old, old)
	st.RecoverInterrupted(time.Hour)
	if _, err := os.Stat(tmp); !os.IsNotExist(err) {
		t.Fatal("stale temp file kept")
	}
}

// deadPID returns a PID that is very unlikely to be alive.
func deadPID() int { return 1<<22 - 7 }

func TestConcurrentUpdatesAreNotLost(t *testing.T) {
	root := t.TempDir()
	st := Open(root)
	s := New("claude", root, "fp", "main", root)
	s.ProviderSessionID = "n1"
	saved(t, st, s)
	var wg sync.WaitGroup
	for i := 0; i < 12; i++ {
		wg.Add(1)
		go func(i int) {
			defer wg.Done()
			// Separate Store values model separate processes.
			if _, err := Open(root).AddDecision(s.ID, fmt.Sprintf("decision %02d", i)); err != nil {
				t.Error(err)
			}
		}(i)
	}
	wg.Wait()
	if g := mustGet(t, st, s.ID); len(g.State.Decisions) != 12 || g.ContextVersion != 12 {
		t.Fatalf("lost updates: %d decisions, context v%d", len(g.State.Decisions), g.ContextVersion)
	}
}

func TestTransferAndBrief(t *testing.T) {
	root := t.TempDir()
	st := Open(root)
	src := New("claude", root, "fp", "main", filepath.Join(root, ".rorch", "worktrees", "run-1"))
	src.ProviderSessionID, src.Model, src.AccountID, src.Title = "native-claude", "opus", "work", "Auth"
	src.State = State{Task: "refactor the auth middleware", FilesTouched: []string{"auth/mw.go", "auth/mw_test.go"},
		Decisions: []string{"keep the public API"}, PendingWork: []string{"update docs"},
		Verification:      &Verification{Ran: 2, Failed: 1, Failing: []string{"go test ./auth"}},
		OutstandingErrors: []string{"verification failed: go test ./auth"}, LastResult: "Refactored mw.go"}
	src.AddTurn(Turn{At: time.Now(), RunID: "run-1", Role: "implement", Task: "refactor", Status: "ok", Model: "opus"})
	saved(t, st, src)

	dst := NewTransfer(src, "antigravity", "", "claude quota exhausted")
	if dst.WorkDir != src.WorkDir {
		t.Fatalf("work dir %q, want %q", dst.WorkDir, src.WorkDir)
	}
	if dst.Provider != "antigravity" || dst.ProviderSessionID != "" || dst.ParentSessionID != src.ID || !dst.PendingTransfer() {
		t.Fatalf("transfer: %+v", dst)
	}
	if len(dst.SentChunks) != 0 || len(dst.Turns) != 0 || dst.Model != "" {
		t.Fatal("native state must not be copied")
	}
	if len(dst.ProviderChanges) != 1 || dst.ProviderChanges[0].From != "claude/work" || dst.ProviderChanges[0].To != "antigravity/default" {
		t.Fatalf("provider change: %+v", dst.ProviderChanges)
	}
	saved(t, st, dst)
	RecordTransfer(src, dst, "claude quota exhausted")
	saved(t, st, src)
	if src.Provider != "claude" || src.ProviderSessionID != "native-claude" {
		t.Fatal("source ownership changed")
	}
	// A pending transfer may be resumed explicitly although it has no
	// native session yet; it is never auto-reused.
	if _, err := CheckCompatible(dst, "fp", "main"); err != nil {
		t.Fatalf("pending transfer not resumable: %v", err)
	}
	if r, _ := st.FindReusable("antigravity", "fp", "main", time.Hour); r != nil {
		t.Fatal("pending transfer auto-reused")
	}

	b := BuildBrief(dst, BriefOptions{Task: "fix the failing auth tests", IncludedFiles: []string{"auth/mw.go"}})
	for _, want := range []string{"previously run by claude (model opus)", "refactor the auth middleware", "keep the public API",
		"update docs", "2 checks ran, 1 failed", "auth/mw.go (current content included below)", "auth/mw_test.go", "implement: ok"} {
		if !strings.Contains(b.Text, want) {
			t.Fatalf("brief lacks %q:\n%s", want, b.Text)
		}
	}
	if strings.Count(b.Text, "go test ./auth") != 1 {
		t.Fatalf("duplicate fact not removed:\n%s", b.Text)
	}
	if again := BuildBrief(dst, BriefOptions{Task: "fix the failing auth tests", IncludedFiles: []string{"auth/mw.go"}}); again.Hash != b.Hash {
		t.Fatal("brief is not deterministic")
	}
	// Compaction keeps the highest-priority facts within the budget.
	small := BuildBrief(dst, BriefOptions{Task: "x", BudgetTokens: 60})
	if small.Dropped == 0 || small.Tokens > 90 || !strings.Contains(small.Text, "Continues ROrchestrator session") {
		t.Fatalf("compaction: %+v\n%s", small, small.Text)
	}
	if strings.Contains(small.Text, "Refactored mw.go") {
		t.Fatal("lowest-priority item kept over higher ones")
	}
}

func TestBeginExecutionSkipsUnpersistedSessions(t *testing.T) {
	root := t.TempDir()
	st := Open(root)
	s := New("claude", root, "fp", "main", root)
	st.BeginExecution(s, "run-1", "implement")
	if all, _ := st.List(); len(all) != 0 {
		t.Fatal("a session without a native session must not be written")
	}
}

func jsonUnmarshal(b []byte, v any) error { return json.Unmarshal(b, v) }
