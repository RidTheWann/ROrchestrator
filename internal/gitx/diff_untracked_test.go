package gitx

import (
	"context"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"testing"
)

func newTestRepo(t *testing.T, initArgs ...string) (string, func(...string)) {
	t.Helper()
	if _, err := exec.LookPath("git"); err != nil {
		t.Skip("git not installed")
	}
	root := t.TempDir()
	git := func(args ...string) {
		t.Helper()
		cmd := exec.Command("git", args...)
		cmd.Dir = root
		if out, err := cmd.CombinedOutput(); err != nil {
			t.Fatalf("git %v: %v %s", args, err, out)
		}
	}
	git(append([]string{"init", "-q"}, initArgs...)...)
	git("config", "user.email", "t@example.com")
	git("config", "user.name", "T")
	git("config", "commit.gpgsign", "false")
	return root, git
}

// An untracked symlink to a secret file must not put the secret in the diff.
func TestDiffSkipsUntrackedSymlinkTarget(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("symlinks need privileges on Windows")
	}
	root, git := newTestRepo(t)
	if err := os.WriteFile(filepath.Join(root, "a.txt"), []byte("one\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	git("add", ".")
	git("commit", "-qm", "init")
	if err := os.WriteFile(filepath.Join(root, ".env"), []byte("SUPER_SECRET_VALUE_42\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(".env", filepath.Join(root, "notes.txt")); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(root, "new.txt"), []byte("hello\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	ctx := context.Background()
	g, err := Open(ctx, root)
	if err != nil {
		t.Fatal(err)
	}
	diff, err := g.Diff(ctx, "", nil)
	if err != nil {
		t.Fatal(err)
	}
	if strings.Contains(diff, "SUPER_SECRET_VALUE_42") {
		t.Fatalf("diff leaked the symlink target:\n%s", diff)
	}
	if !strings.Contains(diff, "+hello") {
		t.Fatalf("regular untracked file missing from diff:\n%s", diff)
	}
	if !strings.Contains(diff, "notes.txt") {
		t.Fatalf("symlink should still be listed:\n%s", diff)
	}
}

// A repository with no commits diffs against the empty tree of its own object
// format.
func TestDiffNoCommitsSHA256(t *testing.T) {
	root, git := newTestRepo(t, "--object-format=sha256")
	if err := os.WriteFile(filepath.Join(root, "a.txt"), []byte("one\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	git("add", "a.txt")
	ctx := context.Background()
	g, err := Open(ctx, root)
	if err != nil {
		t.Fatal(err)
	}
	diff, err := g.Diff(ctx, "", nil)
	if err != nil {
		t.Fatalf("diff in a sha256 repo with no commits: %v", err)
	}
	if !strings.Contains(diff, "+one") {
		t.Fatalf("staged file missing from diff:\n%s", diff)
	}
}

// A rename counts both paths as changed, so applying it removes the old file.
func TestChangedSinceReportsBothSidesOfRename(t *testing.T) {
	root, git := newTestRepo(t)
	if err := os.WriteFile(filepath.Join(root, "old.txt"), []byte("one\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	git("add", ".")
	git("commit", "-qm", "init")
	ctx := context.Background()
	g, err := Open(ctx, root)
	if err != nil {
		t.Fatal(err)
	}
	snap, err := g.TakeSnapshot(ctx)
	if err != nil {
		t.Fatal(err)
	}
	git("mv", "old.txt", "new.txt")
	check := func(stage string) {
		t.Helper()
		changed, err := g.ChangedSince(ctx, snap)
		if err != nil {
			t.Fatal(err)
		}
		got := strings.Join(changed, ",")
		if got != "new.txt,old.txt" {
			t.Fatalf("%s: changed = %q, want both paths", stage, got)
		}
	}
	check("staged rename")
	git("commit", "-qm", "rename")
	check("committed rename")
}
