package gitx

import (
	"context"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
)

func initRepo(t *testing.T) string {
	t.Helper()
	return initRepoFormat(t, "")
}

// initRepoFormat creates a repository with the given object format
// ("sha1", "sha256" or "" for git's default).
func initRepoFormat(t *testing.T, format string) string {
	t.Helper()
	if _, err := exec.LookPath("git"); err != nil {
		t.Skip("git not installed")
	}
	dir := t.TempDir()
	initArgs := []string{"init", "-q"}
	if format != "" {
		initArgs = append(initArgs, "--object-format="+format)
	}
	for _, args := range [][]string{
		initArgs, {"config", "user.email", "t@example.com"}, {"config", "user.name", "T"},
		{"config", "commit.gpgsign", "false"},
	} {
		cmd := exec.Command("git", args...)
		cmd.Dir = dir
		if out, err := cmd.CombinedOutput(); err != nil {
			if format != "" && args[0] == "init" {
				t.Skipf("git cannot create %s repositories: %s", format, out)
			}
			t.Fatalf("%v: %s", err, out)
		}
	}
	return dir
}

func write(t *testing.T, dir, rel, content string) {
	t.Helper()
	p := filepath.Join(dir, rel)
	os.MkdirAll(filepath.Dir(p), 0o755)
	if err := os.WriteFile(p, []byte(content), 0o644); err != nil {
		t.Fatal(err)
	}
}

func gitCmd(t *testing.T, dir string, args ...string) {
	t.Helper()
	cmd := exec.Command("git", args...)
	cmd.Dir = dir
	if out, err := cmd.CombinedOutput(); err != nil {
		t.Fatalf("%v: %s", err, out)
	}
}

// Both object formats are covered: ROrchestrator's own repository uses
// SHA-256, so nothing may assume 40-character commit IDs.
func TestListFilesAndChanges(t *testing.T) {
	for _, format := range []string{"sha1", "sha256"} {
		t.Run(format, func(t *testing.T) { testListFilesAndChanges(t, initRepoFormat(t, format)) })
	}
}

func testListFilesAndChanges(t *testing.T, dir string) {
	ctx := context.Background()
	write(t, dir, ".gitignore", "build/\n*.log\n")
	write(t, dir, "a.go", "package a\n")
	write(t, dir, "build/out.bin", "x")
	write(t, dir, "x.log", "x")
	write(t, dir, "pre.go", "package pre\n")
	gitCmd(t, dir, "add", ".gitignore", "a.go")
	gitCmd(t, dir, "commit", "-qm", "init")

	g, err := Open(ctx, filepath.Join(dir))
	if err != nil {
		t.Fatal(err)
	}
	files, err := g.ListFiles(ctx)
	if err != nil {
		t.Fatal(err)
	}
	if strings.Join(files, ",") != ".gitignore,a.go,pre.go" {
		t.Fatalf("files=%v", files)
	}
	snap, err := g.TakeSnapshot(ctx)
	if err != nil {
		t.Fatal(err)
	}
	// pre.go was already dirty (untracked) and stays unchanged; a.go is
	// modified and new.go created by the "agent".
	write(t, dir, "a.go", "package a\n\nfunc F() {}\n")
	write(t, dir, "new.go", "package a\n")
	changed, err := g.ChangedSince(ctx, snap)
	if err != nil {
		t.Fatal(err)
	}
	if strings.Join(changed, ",") != "a.go,new.go" {
		t.Fatalf("changed=%v", changed)
	}
	diff, err := g.Diff(ctx, "", []string{"a.go", "new.go"})
	if err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(diff, "+func F() {}") || !strings.Contains(diff, "+++ b/new.go") || strings.Contains(diff, "pre.go") {
		t.Fatalf("diff=%s", diff)
	}
	// Committing after the snapshot is still detected.
	gitCmd(t, dir, "add", "a.go")
	gitCmd(t, dir, "commit", "-qm", "agent commit")
	changed, _ = g.ChangedSince(ctx, snap)
	if !contains(changed, "a.go") {
		t.Fatalf("committed change missed: %v", changed)
	}
}

func TestSecretsExcludedFromDiff(t *testing.T) {
	dir := initRepo(t)
	ctx := context.Background()
	write(t, dir, "a.go", "package a\n")
	gitCmd(t, dir, "add", ".")
	gitCmd(t, dir, "commit", "-qm", "init")
	write(t, dir, ".env", "API_KEY=supersecretvalue\n")
	g, _ := Open(ctx, dir)
	diff, err := g.Diff(ctx, "", nil)
	if err != nil {
		t.Fatal(err)
	}
	if strings.Contains(diff, "supersecretvalue") {
		t.Fatal("secret file leaked into diff")
	}
}

func TestNotRepo(t *testing.T) {
	if _, err := exec.LookPath("git"); err != nil {
		t.Skip()
	}
	if _, err := Open(context.Background(), t.TempDir()); err == nil {
		t.Fatal("expected ErrNotRepo")
	}
}

func TestWorktree(t *testing.T) {
	dir := initRepo(t)
	ctx := context.Background()
	write(t, dir, "a.go", "package a\n")
	gitCmd(t, dir, "add", ".")
	gitCmd(t, dir, "commit", "-qm", "init")
	g, _ := Open(ctx, dir)
	wt := filepath.Join(t.TempDir(), "wt")
	if err := g.AddWorktree(ctx, wt, "rorch/test"); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(filepath.Join(wt, "a.go")); err != nil {
		t.Fatal(err)
	}
	if err := g.RemoveWorktree(ctx, wt); err != nil {
		t.Fatal(err)
	}
}

func contains(s []string, x string) bool {
	for _, v := range s {
		if v == x {
			return true
		}
	}
	return false
}
