package repl

import (
	"context"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/gitx"
)

// undoRepo makes a git repository with one committed file per name.
func undoRepo(t *testing.T, files ...string) (string, *gitx.Git, func(args ...string) string) {
	t.Helper()
	if _, err := exec.LookPath("git"); err != nil {
		t.Skip("git not installed")
	}
	root := t.TempDir()
	git := func(args ...string) string {
		t.Helper()
		cmd := exec.Command("git", args...)
		cmd.Dir = root
		out, err := cmd.CombinedOutput()
		if err != nil {
			t.Fatalf("git %v: %v %s", args, err, out)
		}
		return string(out)
	}
	for _, f := range files {
		if err := os.WriteFile(filepath.Join(root, f), []byte("v0"), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	git("init", "-q")
	git("config", "user.email", "t@example.com")
	git("config", "user.name", "T")
	git("config", "commit.gpgsign", "false")
	git("add", ".")
	git("commit", "-qm", "init")
	g, err := gitx.Open(context.Background(), root)
	if err != nil {
		t.Fatal(err)
	}
	return root, g, git
}

// /undo of a file the user had already edited must keep its executable bit.
func TestUndoKeepsFileMode(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("no executable bit on Windows")
	}
	root, g, _ := undoRepo(t, "run.sh")
	ctx := context.Background()
	p := filepath.Join(root, "run.sh")
	if err := os.WriteFile(p, []byte("#!/bin/sh\necho user\n"), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.Chmod(p, 0o755); err != nil {
		t.Fatal(err)
	}
	pre := capturePreTurn(ctx, g)
	if err := os.WriteFile(p, []byte("agent"), 0o644); err != nil {
		t.Fatal(err)
	}
	if err := os.Chmod(p, 0o644); err != nil {
		t.Fatal(err)
	}
	u := buildTurnUndo(ctx, g, pre, "task", []string{"run.sh"})
	if _, _, err := applyTurnUndo(ctx, g, u); err != nil {
		t.Fatal(err)
	}
	fi, err := os.Stat(p)
	if err != nil {
		t.Fatal(err)
	}
	if fi.Mode().Perm() != 0o755 {
		t.Fatalf("mode = %v, want 0755", fi.Mode().Perm())
	}
	if b, _ := os.ReadFile(p); string(b) != "#!/bin/sh\necho user\n" {
		t.Fatalf("content = %q", b)
	}
}

// When the turn replaced a backed-up file with a symbolic link, /undo must
// replace the link and never write the backup through it.
func TestUndoDoesNotWriteThroughSymlink(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("symbolic links need privileges on Windows")
	}
	root, g, _ := undoRepo(t, "a.txt")
	ctx := context.Background()
	p := filepath.Join(root, "a.txt")
	if err := os.WriteFile(p, []byte("user edit"), 0o644); err != nil {
		t.Fatal(err)
	}
	pre := capturePreTurn(ctx, g)
	outside := filepath.Join(t.TempDir(), "victim")
	if err := os.WriteFile(outside, []byte("keep me"), 0o644); err != nil {
		t.Fatal(err)
	}
	if err := os.Remove(p); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(outside, p); err != nil {
		t.Fatal(err)
	}
	u := buildTurnUndo(ctx, g, pre, "task", []string{"a.txt"})
	if _, _, err := applyTurnUndo(ctx, g, u); err != nil {
		t.Fatal(err)
	}
	if b, _ := os.ReadFile(outside); string(b) != "keep me" {
		t.Fatalf("undo wrote through the link: %q", b)
	}
	fi, err := os.Lstat(p)
	if err != nil || fi.Mode()&os.ModeSymlink != 0 {
		t.Fatalf("a.txt should be a regular file again: %v %v", fi, err)
	}
	if b, _ := os.ReadFile(p); string(b) != "user edit" {
		t.Fatalf("a.txt = %q", b)
	}
}

// A file the agent created and staged (git add) has no HEAD copy: /undo
// removes it and drops it from the index instead of failing on checkout.
func TestUndoRemovesStagedNewFile(t *testing.T) {
	root, g, git := undoRepo(t, "a.txt")
	ctx := context.Background()
	pre := capturePreTurn(ctx, g)
	if err := os.WriteFile(filepath.Join(root, "new.go"), []byte("package x"), 0o644); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(root, "a.txt"), []byte("agent"), 0o644); err != nil {
		t.Fatal(err)
	}
	git("add", "new.go")
	u := buildTurnUndo(ctx, g, pre, "task", []string{"new.go", "a.txt"})
	restored, removed, err := applyTurnUndo(ctx, g, u)
	if err != nil {
		t.Fatalf("undo failed: %v", err)
	}
	if strings.Join(removed, ",") != "new.go" || strings.Join(restored, ",") != "a.txt" {
		t.Fatalf("restored=%v removed=%v", restored, removed)
	}
	if _, err := os.Stat(filepath.Join(root, "new.go")); !os.IsNotExist(err) {
		t.Fatalf("new.go still exists: %v", err)
	}
	if st := git("status", "--porcelain"); strings.TrimSpace(st) != "" {
		t.Fatalf("status not clean after undo: %q", st)
	}
}
