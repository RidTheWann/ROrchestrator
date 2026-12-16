package orchestrator

import (
	"context"
	"errors"
	"os"
	"path/filepath"
	"testing"
	"time"
)

// An interrupted arena reports the interruption and applies nothing.
func TestCompeteCanceledAppliesNothing(t *testing.T) {
	e := setup(t, "slow")
	ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
	defer cancel()
	rep, err := e.engine(t).Compete(ctx, CompeteOptions{Task: "add a helper", Apply: "best"})
	if !errors.Is(err, context.DeadlineExceeded) {
		t.Fatalf("err = %v, want the context error", err)
	}
	if rep.Applied != "" {
		t.Fatalf("applied %q after cancellation", rep.Applied)
	}
}

// --apply best must not apply a winner whose checks failed.
func TestCompeteApplyBestRefusesFailingWinner(t *testing.T) {
	e := setup(t, "edit")
	t.Setenv("FAKE_WRITE", "calc/calc.go") // drops Add, so main.go no longer builds
	before, _ := os.ReadFile(filepath.Join(e.root, "calc/calc.go"))
	rep, err := e.engine(t).Compete(context.Background(), CompeteOptions{Task: "add a helper", Apply: "best"})
	if !errors.Is(err, ErrVerificationFailed) {
		t.Fatalf("err = %v, want ErrVerificationFailed", err)
	}
	if rep.Applied != "" {
		t.Fatalf("applied %q", rep.Applied)
	}
	after, _ := os.ReadFile(filepath.Join(e.root, "calc/calc.go"))
	if string(before) != string(after) {
		t.Fatal("project file changed although nothing should have been applied")
	}
}

// A candidate is not applied over a file edited after the arena started, but
// an unrelated edit does not block it.
func TestApplyArenaCandidateRefusesStaleFiles(t *testing.T) {
	e := setup(t, "edit")
	eng := e.engine(t)
	rep, err := eng.Compete(context.Background(), CompeteOptions{Task: "add a helper", KeepWorktrees: true})
	if err != nil {
		t.Fatal(err)
	}
	defer eng.CleanupCompete(context.Background(), rep)
	if rep.Winner == "" {
		t.Fatalf("no winner: %+v", rep.Candidates)
	}
	var win CompeteCandidate
	for _, c := range rep.Candidates {
		if c.Provider == rep.Winner {
			win = c
		}
	}

	// Unrelated edit: still applies.
	if err := os.WriteFile(filepath.Join(e.root, "README.md"), []byte("notes\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	if c, err := eng.ArenaConflicts(context.Background(), rep, win); err != nil || len(c) != 0 {
		t.Fatalf("conflicts = %v, %v; want none", c, err)
	}

	// Same file edited in the project: refused, project file kept.
	mine := "package calc\n\n// mine\n"
	if err := os.WriteFile(filepath.Join(e.root, "calc/extra.go"), []byte(mine), 0o644); err != nil {
		t.Fatal(err)
	}
	err = eng.ApplyArenaCandidate(context.Background(), rep, win)
	if !errors.Is(err, ErrArenaStale) {
		t.Fatalf("err = %v, want ErrArenaStale", err)
	}
	got, _ := os.ReadFile(filepath.Join(e.root, "calc/extra.go"))
	if string(got) != mine {
		t.Fatalf("project edit overwritten: %q", got)
	}
}

// A candidate's symlink is copied as a link, not followed; a link that
// leads outside the project is refused and nothing is applied.
func TestApplyCompeteCandidateKeepsSymlinks(t *testing.T) {
	root, work := t.TempDir(), t.TempDir()
	secret := filepath.Join(t.TempDir(), "id_rsa")
	if err := os.WriteFile(secret, []byte("PRIVATE"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(work, "target.txt"), []byte("hi"), 0o644); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink("target.txt", filepath.Join(work, "link.txt")); err != nil {
		t.Skip("symlinks unavailable")
	}
	eng := &Engine{Root: root}
	if err := eng.ApplyCompeteCandidate(context.Background(), CompeteCandidate{Provider: "x", WorkDir: work, ChangedFiles: []string{"link.txt", "target.txt"}}); err != nil {
		t.Fatal(err)
	}
	fi, err := os.Lstat(filepath.Join(root, "link.txt"))
	if err != nil || fi.Mode()&os.ModeSymlink == 0 {
		t.Fatalf("expected a symlink, got %v %v", fi, err)
	}

	if err := os.Symlink(secret, filepath.Join(work, "leak.txt")); err != nil {
		t.Fatal(err)
	}
	err = eng.ApplyCompeteCandidate(context.Background(), CompeteCandidate{Provider: "x", WorkDir: work, ChangedFiles: []string{"leak.txt"}})
	if err == nil {
		t.Fatal("a link to a file outside the project was applied")
	}
	if _, err := os.Lstat(filepath.Join(root, "leak.txt")); !os.IsNotExist(err) {
		t.Fatalf("refused link left in the project: %v", err)
	}
}
