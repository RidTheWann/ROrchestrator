package orchestrator

import (
	"context"
	"errors"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/config"
)

// noGit turns the test project into a plain folder, as a local game project
// without version control would be.
func noGit(t *testing.T, e *env) {
	t.Helper()
	if err := os.RemoveAll(filepath.Join(e.root, ".git")); err != nil {
		t.Fatal(err)
	}
	for rel, content := range map[string]string{
		"assets/hero.png": "\x89PNG\x00sprite",
		".env":            "API_KEY=never-copy-this\n",
	} {
		writeFile(t, filepath.Join(e.root, rel), content)
	}
}

func writeFile(t *testing.T, full, content string) {
	t.Helper()
	if err := os.MkdirAll(filepath.Dir(full), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(full, []byte(content), 0o644); err != nil {
		t.Fatal(err)
	}
}

func within(root, p string) bool {
	rel, err := filepath.Rel(root, p)
	return err == nil && rel != ".." && !strings.HasPrefix(rel, ".."+string(filepath.Separator))
}

func TestCompeteWithoutGitUsesCopies(t *testing.T) {
	e := setup(t, "edit")
	noGit(t, e)
	eng := e.engine(t)
	if eng.Git != nil {
		t.Fatal("project still has git")
	}
	rep, err := eng.Compete(context.Background(), CompeteOptions{Task: "add a helper", KeepWorktrees: true})
	if err != nil {
		t.Fatal(err)
	}
	defer eng.CleanupCompete(context.Background(), rep)
	if rep.Isolation != config.ArenaCopy || len(rep.Candidates) != 2 {
		t.Fatalf("isolation %q, candidates %d", rep.Isolation, len(rep.Candidates))
	}
	for _, c := range rep.Candidates {
		if strings.Join(c.ChangedFiles, ",") != "calc/extra.go" {
			t.Fatalf("%s changed %v (%s)", c.Provider, c.ChangedFiles, c.Error)
		}
		if within(e.root, c.WorkDir) {
			t.Fatalf("sandbox %s is inside the project", c.WorkDir)
		}
		if _, err := os.Stat(filepath.Join(c.WorkDir, ".env")); err == nil {
			t.Fatal("secret file copied into a sandbox")
		}
		if b, err := os.ReadFile(filepath.Join(c.WorkDir, "assets/hero.png")); err != nil || string(b) != "\x89PNG\x00sprite" {
			t.Fatalf("asset not copied: %v", err)
		}
		if !strings.Contains(c.Diff, "new file\n--- /dev/null\n+++ b/calc/extra.go") || c.DiffLines == 0 {
			t.Fatalf("%s diff:\n%s", c.Provider, c.Diff)
		}
		if c.Status != StatusSuccess || c.Verification == nil || c.Verification.Ran == 0 {
			t.Fatalf("%s status %s verification %+v", c.Provider, c.Status, c.Verification)
		}
	}
	if _, err := os.Stat(filepath.Join(e.root, "calc/extra.go")); err == nil {
		t.Fatal("project changed before apply")
	}
	if err := eng.applyArenaChoice(context.Background(), rep, "best"); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(filepath.Join(e.root, "calc/extra.go")); err != nil {
		t.Fatal("winner not applied")
	}
	if rep.Backup == nil || len(rep.Backup.Files) != 1 || rep.Backup.Files[0].Existed {
		t.Fatalf("backup %+v", rep.Backup)
	}
	dirs := []string{rep.Candidates[0].WorkDir, rep.Candidates[1].WorkDir}
	eng.CleanupCompete(context.Background(), rep)
	for _, d := range dirs {
		if _, err := os.Stat(d); err == nil {
			t.Fatalf("sandbox %s not removed", d)
		}
	}
}

func TestCompeteCopyRefusesStaleApplyAndBacksUp(t *testing.T) {
	e := setup(t, "edit")
	noGit(t, e)
	t.Setenv("FAKE_WRITE", "calc/calc.go")
	eng := e.engine(t)
	original, _ := os.ReadFile(filepath.Join(e.root, "calc/calc.go"))
	rep, err := eng.Compete(context.Background(), CompeteOptions{Task: "rewrite calc", KeepWorktrees: true, NoVerify: true})
	if err != nil {
		t.Fatal(err)
	}
	defer eng.CleanupCompete(context.Background(), rep)
	cand := rep.Candidates[0]
	if strings.Join(cand.ChangedFiles, ",") != "calc/calc.go" || !strings.Contains(cand.Diff, "--- a/calc/calc.go\n+++ b/calc/calc.go") {
		t.Fatalf("candidate %+v\n%s", cand.ChangedFiles, cand.Diff)
	}

	// The user edits the same file meanwhile: refused, their edit kept.
	mine := "package calc\n\n// mine\n"
	writeFile(t, filepath.Join(e.root, "calc/calc.go"), mine)
	if err := eng.ApplyArenaCandidate(context.Background(), rep, cand); !errors.Is(err, ErrArenaStale) {
		t.Fatalf("err = %v, want ErrArenaStale", err)
	}
	if got, _ := os.ReadFile(filepath.Join(e.root, "calc/calc.go")); string(got) != mine {
		t.Fatal("user edit overwritten")
	}

	// Restored: the apply goes through and the original is backed up.
	writeFile(t, filepath.Join(e.root, "calc/calc.go"), string(original))
	if err := eng.ApplyArenaCandidate(context.Background(), rep, cand); err != nil {
		t.Fatal(err)
	}
	if rep.Backup == nil || len(rep.Backup.Files) != 1 || !rep.Backup.Files[0].Existed {
		t.Fatalf("backup %+v", rep.Backup)
	}
	saved, err := os.ReadFile(filepath.Join(rep.Backup.Dir, "calc/calc.go"))
	if err != nil || string(saved) != string(original) {
		t.Fatalf("backup content %q %v", saved, err)
	}
	if within(e.root, rep.Backup.Dir) {
		t.Fatal("backup stored inside the project")
	}
}

func TestCompeteIsolationChoiceInGitRepository(t *testing.T) {
	e := setup(t, "edit")
	eng := e.engine(t)
	// Uncommitted work: worktree isolation refuses and points to copy mode.
	writeFile(t, filepath.Join(e.root, "calc/calc.go"), "package calc\n\n// Add returns a+b.\nfunc Add(a, b int) int { return b + a }\n")
	_, err := eng.Compete(context.Background(), CompeteOptions{Task: "add a helper"})
	if err == nil || !strings.Contains(err.Error(), "--isolation copy") {
		t.Fatalf("dirty worktree arena: %v", err)
	}
	rep, err := eng.Compete(context.Background(), CompeteOptions{Task: "add a helper", Isolation: config.ArenaCopy, NoVerify: true, KeepWorktrees: true})
	if err != nil {
		t.Fatal(err)
	}
	defer eng.CleanupCompete(context.Background(), rep)
	for _, c := range rep.Candidates {
		if c.Branch != "" || within(e.root, c.WorkDir) {
			t.Fatalf("copy candidate %+v", c)
		}
		if _, err := os.Stat(filepath.Join(c.WorkDir, ".git")); err == nil {
			t.Fatal("git metadata copied into a sandbox")
		}
		b, _ := os.ReadFile(filepath.Join(c.WorkDir, "calc/calc.go"))
		if !strings.Contains(string(b), "return b + a") {
			t.Fatal("sandbox lacks the uncommitted change")
		}
	}
	if _, err := eng.Compete(context.Background(), CompeteOptions{Task: "x", Isolation: "sometimes"}); err == nil {
		t.Fatal("unknown isolation accepted")
	}
}
