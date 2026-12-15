package orchestrator

import (
	"context"
	"os"
	"path/filepath"
	"testing"
)

// Resuming a session that ran in an isolated worktree continues in that
// worktree and sees the agent's new edits.
func TestResumeIsolatedSessionKeepsWorktree(t *testing.T) {
	e := setup(t, "edit")
	first, err := e.engine(t).Run(context.Background(), RunOptions{Task: "Add a helper to the calc package", Isolate: true})
	if err != nil {
		t.Fatalf("%v %v", err, first.Warnings)
	}
	t.Setenv("FAKE_WRITE", "util/more.go")
	second, err := e.engine(t).Run(context.Background(), RunOptions{Task: "Add another helper to the calc package", Isolate: true, SessionID: first.Session})
	if err != nil {
		t.Fatalf("%v %v", err, second.Warnings)
	}
	if second.WorkDir != first.WorkDir {
		t.Fatalf("resumed in %s, want the session's worktree %s", second.WorkDir, first.WorkDir)
	}
	if second.Status == StatusNoChanges || len(second.ChangedFiles) == 0 {
		t.Fatalf("resumed run lost its changes: status %s, files %v", second.Status, second.ChangedFiles)
	}
	if _, err := os.Stat(filepath.Join(first.WorkDir, "util/more.go")); err != nil {
		t.Fatal("edit missing in the session's worktree")
	}
	if _, err := os.Stat(filepath.Join(e.root, "util/more.go")); !os.IsNotExist(err) {
		t.Fatal("resumed isolated run modified the main working tree")
	}
	worktrees, _ := os.ReadDir(filepath.Join(e.root, ".rorch", "worktrees"))
	if len(worktrees) != 1 {
		t.Fatalf("expected one worktree, found %d", len(worktrees))
	}
}
