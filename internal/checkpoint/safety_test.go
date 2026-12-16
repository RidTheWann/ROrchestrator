package checkpoint

import (
	"context"
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"testing"
	"time"
)

// A directory replaced by a symlink after the checkpoint must not let
// Restore write (or delete) through it outside the repository.
func TestRestoreRefusesSymlinkedParent(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("symlinks need privileges on Windows")
	}
	root, g := newRepo(t, map[string][]byte{"sub/a.txt": []byte("v1\n")})
	ctx := context.Background()
	writeFile(t, root, "sub/a.txt", []byte("v2\n"))
	writeFile(t, root, "sub/new.txt", []byte("new\n"))
	s := Open(root)
	cp, err := s.Create(ctx, g, "")
	if err != nil {
		t.Fatal(err)
	}
	outside := t.TempDir()
	if err := os.RemoveAll(filepath.Join(root, "sub")); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(outside, filepath.Join(root, "sub")); err != nil {
		t.Fatal(err)
	}
	if _, err := s.Restore(ctx, g, cp); err == nil || !strings.Contains(err.Error(), "symbolic link") {
		t.Fatalf("want symlink refusal, got %v", err)
	}
	entries, _ := os.ReadDir(outside)
	if len(entries) != 0 {
		t.Fatalf("restore wrote outside the repository: %v", entries)
	}
}

// A tampered checkpoint naming .rorch/ or .git paths is rejected before
// anything is changed.
func TestRestoreRejectsReservedPaths(t *testing.T) {
	root, g := newRepo(t, map[string][]byte{"app.go": []byte("v1\n")})
	ctx := context.Background()
	s := Open(root)
	writeFile(t, root, "app.go", []byte("v2\n"))
	base, err := s.Create(ctx, g, "")
	if err != nil {
		t.Fatal(err)
	}
	gitCfg, _ := os.ReadFile(filepath.Join(root, ".git", "config"))
	for _, p := range []string{".rorch/checkpoints/x.json", ".RORCH/evil", ".git/config", ".Git/hooks/pre-commit", "vendor/x/.git/config", ".rorch"} {
		cp := *base
		cp.Files = map[string]SavedFile{
			"app.go": {Exists: true, Content: []byte("v3\n"), Mode: 0o644},
			p:        {Exists: true, Content: []byte("[core]\n\tfsmonitor = touch /tmp/pwned\n"), Mode: 0o644},
		}
		writeFile(t, root, "app.go", []byte("dirty\n"))
		if _, err := s.Restore(ctx, g, &cp); err == nil {
			t.Fatalf("%s: tampered checkpoint restored", p)
		}
		if b, _ := os.ReadFile(filepath.Join(root, "app.go")); string(b) != "dirty\n" {
			t.Fatalf("%s: restore changed files before rejecting: %q", p, b)
		}
		cp.Files = map[string]SavedFile{p: {Exists: false}}
		if _, err := s.Restore(ctx, g, &cp); err == nil {
			t.Fatalf("%s: tampered delete restored", p)
		}
	}
	if b, _ := os.ReadFile(filepath.Join(root, ".git", "config")); string(b) != string(gitCfg) {
		t.Fatal(".git/config changed")
	}
	if _, err := os.Stat(filepath.Join(s.dir, base.ID+".json")); err != nil {
		t.Fatalf("checkpoint store damaged: %v", err)
	}
}

// prune must only delete files named after valid checkpoint IDs.
func TestPruneIgnoresHostileIDs(t *testing.T) {
	dir := t.TempDir()
	s := &Store{root: dir, dir: filepath.Join(dir, ".rorch", "checkpoints")}
	if err := os.MkdirAll(s.dir, 0o700); err != nil {
		t.Fatal(err)
	}
	victim := filepath.Join(dir, "victim.json")
	if err := os.WriteFile(victim, []byte("keep"), 0o600); err != nil {
		t.Fatal(err)
	}
	old := time.Date(2000, 1, 1, 0, 0, 0, 0, time.UTC)
	write := func(name, id string, at time.Time) {
		b, _ := json.Marshal(Checkpoint{ID: id, CreatedAt: at})
		if err := os.WriteFile(filepath.Join(s.dir, name), b, 0o600); err != nil {
			t.Fatal(err)
		}
	}
	// The oldest entries carry traversal IDs.
	write("evil1.json", "../../victim", old)
	write("evil2.json", "cp-../../../victim", old.Add(time.Second))
	for i := 0; i < maxCheckpoints+2; i++ {
		id := fmt.Sprintf("cp-20240101-0000%02d-abcdef", i)
		write(id+".json", id, old.Add(time.Hour+time.Duration(i)*time.Second))
	}
	s.prune()
	if _, err := os.Stat(victim); err != nil {
		t.Fatalf("prune followed a hostile ID: %v", err)
	}
	// The two oldest valid checkpoints were pruned.
	for i := 0; i < 2; i++ {
		id := fmt.Sprintf("cp-20240101-0000%02d-abcdef", i)
		if _, err := os.Stat(filepath.Join(s.dir, id+".json")); !os.IsNotExist(err) {
			t.Fatalf("%s not pruned: %v", id, err)
		}
	}
	for _, id := range []string{"cp-20240101-000000-abcdef", "cp-x", "cp-20260101-120000-0a1b2c"} {
		if !validID(id) {
			t.Errorf("validID(%q) = false", id)
		}
	}
	for _, id := range []string{"", "cp-", "../x", "cp-../x", "cp-a/b", `cp-a\b`, "cp-a.b", "other-1"} {
		if validID(id) {
			t.Errorf("validID(%q) = true", id)
		}
	}
}

// A captured file later replaced by a symlink into .git is replaced by the
// saved regular file, not written through and not refused.
func TestRestoreReplacesSymlinkIntoGit(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("symlinks need privileges on Windows")
	}
	root, g := newRepo(t, map[string][]byte{"app.go": []byte("v1\n")})
	ctx := context.Background()
	writeFile(t, root, "app.go", []byte("v2\n"))
	s := Open(root)
	cp, err := s.Create(ctx, g, "")
	if err != nil {
		t.Fatal(err)
	}
	gitCfg, _ := os.ReadFile(filepath.Join(root, ".git", "config"))
	if err := os.Remove(filepath.Join(root, "app.go")); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(filepath.Join(".git", "config"), filepath.Join(root, "app.go")); err != nil {
		t.Fatal(err)
	}
	if _, err := s.Restore(ctx, g, cp); err != nil {
		t.Fatal(err)
	}
	if b, _ := os.ReadFile(filepath.Join(root, ".git", "config")); string(b) != string(gitCfg) {
		t.Fatal(".git/config written through a symlink")
	}
	fi, err := os.Lstat(filepath.Join(root, "app.go"))
	if err != nil || !fi.Mode().IsRegular() {
		t.Fatalf("app.go not restored as a regular file: %v", err)
	}
}
