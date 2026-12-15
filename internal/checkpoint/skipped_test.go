package checkpoint

import (
	"bytes"
	"context"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/gitx"
)

func newRepo(t *testing.T, tracked map[string][]byte) (string, *gitx.Git) {
	t.Helper()
	if _, err := exec.LookPath("git"); err != nil {
		t.Skip("git not installed")
	}
	root := t.TempDir()
	run := func(args ...string) {
		t.Helper()
		cmd := exec.Command("git", args...)
		cmd.Dir = root
		if out, err := cmd.CombinedOutput(); err != nil {
			t.Fatalf("git %v: %v %s", args, err, out)
		}
	}
	run("init", "-q")
	run("config", "user.email", "t@example.com")
	run("config", "user.name", "T")
	run("config", "commit.gpgsign", "false")
	for p, c := range tracked {
		writeFile(t, root, p, c)
		run("add", p)
	}
	run("commit", "-qm", "init", "--allow-empty")
	g, err := gitx.Open(context.Background(), root)
	if err != nil {
		t.Fatal(err)
	}
	return root, g
}

func writeFile(t *testing.T, root, rel string, c []byte) {
	t.Helper()
	p := filepath.Join(root, rel)
	if err := os.MkdirAll(filepath.Dir(p), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(p, c, 0o644); err != nil {
		t.Fatal(err)
	}
}

// Files too large to snapshot must be left exactly as they are on restore.
// Before the fix, an untracked large file present at checkpoint time was
// deleted, and a large tracked file's edits were reverted to HEAD.
func TestRestoreLeavesSkippedLargeFilesUntouched(t *testing.T) {
	big := bytes.Repeat([]byte("x"), maxCheckpointFileBytes+1)
	root, g := newRepo(t, map[string][]byte{"tracked.rbxl": []byte("v0"), "app.luau": []byte("v0")})
	ctx := context.Background()
	s := Open(root)

	writeFile(t, root, "place.rbxl", big)                                 // untracked, large
	writeFile(t, root, "tracked.rbxl", append([]byte("edited "), big...)) // tracked, large edit
	writeFile(t, root, "app.luau", []byte("v1"))
	cp, err := s.Create(ctx, g, "before")
	if err != nil {
		t.Fatal(err)
	}
	if len(cp.Skipped) != 2 {
		t.Fatalf("skipped = %v, want both large files", cp.Skipped)
	}

	writeFile(t, root, "app.luau", []byte("v2"))
	res, err := s.Restore(ctx, g, cp)
	if err != nil {
		t.Fatal(err)
	}
	if b, err := os.ReadFile(filepath.Join(root, "place.rbxl")); err != nil || len(b) != len(big) {
		t.Fatalf("untracked large file was not preserved (err %v)", err)
	}
	if b, _ := os.ReadFile(filepath.Join(root, "tracked.rbxl")); !bytes.HasPrefix(b, []byte("edited ")) {
		t.Fatal("edits to a large tracked file were reverted")
	}
	if b, _ := os.ReadFile(filepath.Join(root, "app.luau")); string(b) != "v1" {
		t.Fatalf("app.luau = %q, want v1", b)
	}
	if len(res.Kept) != 2 {
		t.Errorf("Kept = %v, want the two large files reported", res.Kept)
	}
	for _, p := range res.Removed {
		if p == "place.rbxl" {
			t.Error("large file reported as removed")
		}
	}
}

// A symlink must not be followed: neither read through on create nor
// written through on restore (it could point outside the repository).
func TestCheckpointDoesNotFollowSymlinks(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("symlinks need privileges on Windows")
	}
	outside := filepath.Join(t.TempDir(), "outside.txt")
	if err := os.WriteFile(outside, []byte("outside-original"), 0o644); err != nil {
		t.Fatal(err)
	}
	root, g := newRepo(t, nil)
	ctx := context.Background()
	if err := os.Symlink(outside, filepath.Join(root, "link.txt")); err != nil {
		t.Fatal(err)
	}
	s := Open(root)
	cp, err := s.Create(ctx, g, "")
	if err != nil {
		t.Fatal(err)
	}
	if _, saved := cp.Files["link.txt"]; saved {
		t.Fatal("symlink target content was captured into the checkpoint")
	}
	if _, err := s.Restore(ctx, g, cp); err != nil {
		t.Fatal(err)
	}
	if b, _ := os.ReadFile(outside); string(b) != "outside-original" {
		t.Fatalf("file outside the repository changed: %q", b)
	}
	if _, err := os.Lstat(filepath.Join(root, "link.txt")); err != nil {
		t.Errorf("symlink present at checkpoint time was removed: %v", err)
	}
}
