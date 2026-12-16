package account

import (
	"context"
	"fmt"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"sync"
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/fsutil"
)

// Two processes holding the registry open must not overwrite each other's
// changes (audit H18): every change reloads the stored registry under a
// cross-process lock.
func TestRegistryKeepsChangesOfOtherProcesses(t *testing.T) {
	dir := filepath.Join(t.TempDir(), "accounts")
	p1, _, err := Open(dir)
	if err != nil {
		t.Fatal(err)
	}
	p2, _, err := Open(dir)
	if err != nil {
		t.Fatal(err)
	}
	mustAdd(t, p1, AddOptions{Provider: "claude", ID: "claude-a"})
	mustAdd(t, p2, AddOptions{Provider: "claude", ID: "claude-b"})
	if _, err := p1.Rename("claude-b", "B from p1"); err != nil {
		t.Fatalf("p1 does not see p2's account: %v", err)
	}
	if _, err := p2.Use("claude-a"); err != nil {
		t.Fatal(err)
	}
	if _, err := p1.Remove("claude-a", false); err != nil {
		t.Fatal(err)
	}
	r, _, err := Open(dir)
	if err != nil {
		t.Fatal(err)
	}
	if r.Len() != 1 {
		t.Fatalf("accounts %v", r.List())
	}
	b, err := r.Get("claude-b")
	if err != nil || b.Name != "B from p1" {
		t.Fatalf("%+v %v", b, err)
	}
	if r.ActiveID("claude") != "" || r.DefaultID("claude") != "claude-b" {
		t.Fatalf("active %q default %q", r.ActiveID("claude"), r.DefaultID("claude"))
	}
	// The lock file itself may stay on disk: fsutil.Lock uses OS advisory
	// locks and deliberately keeps the file, so the lock must simply be free.
	unlock, err := fsutil.Lock(context.Background(), r.Path()+".lock", 0, 0)
	if err != nil {
		t.Fatalf("registry lock still held: %v", err)
	}
	unlock()
}

func TestRegistryParallelWritersLoseNothing(t *testing.T) {
	dir := filepath.Join(t.TempDir(), "accounts")
	const n = 12
	var wg sync.WaitGroup
	errs := make(chan error, n)
	for i := 0; i < n; i++ {
		wg.Add(1)
		go func(i int) {
			defer wg.Done()
			r, _, err := Open(dir) // one registry per "process"
			if err == nil {
				_, err = r.Add(AddOptions{Provider: "claude", ID: fmt.Sprintf("claude-%d", i)})
			}
			errs <- err
		}(i)
	}
	wg.Wait()
	close(errs)
	for err := range errs {
		if err != nil {
			t.Fatal(err)
		}
	}
	r, w, err := Open(dir)
	if err != nil || len(w) != 0 {
		t.Fatalf("%v %v", err, w)
	}
	if r.Len() != n {
		t.Fatalf("%d of %d accounts kept", r.Len(), n)
	}
}

// removeProfileDir must not follow a symbolic link anywhere between the
// registry and the profile directory (audit H8).
func TestRemoveProfileRefusesSymlinkedProviderDir(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("symbolic links need extra privileges on Windows")
	}
	r := openTemp(t)
	a := mustAdd(t, r, AddOptions{Provider: "claude", ID: "claude-max-1"})
	profile, err := r.ProfileDir(a)
	if err != nil {
		t.Fatal(err)
	}
	// Replace <registry>/claude with a link to an unrelated directory that
	// has a "claude-max-1" folder of its own.
	victim := t.TempDir()
	precious := filepath.Join(victim, "claude-max-1", "precious.txt")
	writeFile(t, precious, "keep me")
	providerDir := filepath.Dir(profile)
	if err := os.RemoveAll(providerDir); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(victim, providerDir); err != nil {
		t.Fatal(err)
	}
	res, err := r.Remove("claude-max-1", true)
	if err == nil || res.ProfileDeleted || !strings.Contains(err.Error(), "refusing to delete") {
		t.Fatalf("remove through a symlinked provider dir: %+v %v", res, err)
	}
	if b, err := os.ReadFile(precious); err != nil || string(b) != "keep me" {
		t.Fatalf("file outside the registry deleted: %v", err)
	}
}

func TestRemoveProfileDirChecks(t *testing.T) {
	root := t.TempDir()
	outside := t.TempDir()
	for _, dir := range []string{
		root,
		filepath.Join(root, "claude"),
		filepath.Join(root, "claude", "x", "y"),
		filepath.Join(root, "gemini", "x"),
		filepath.Join(root, "..", filepath.Base(outside), "claude"),
	} {
		if err := removeProfileDir(root, dir); err == nil || !strings.Contains(err.Error(), "refusing") {
			t.Errorf("%s: %v", dir, err)
		}
	}
	// A real profile directory is deleted, and nothing is left behind.
	p := filepath.Join(root, "claude", "claude-1")
	writeFile(t, filepath.Join(p, "f"), "x")
	if err := removeProfileDir(root, p); err != nil {
		t.Fatal(err)
	}
	entries, _ := os.ReadDir(root)
	if _, err := os.Stat(p); !os.IsNotExist(err) || len(entries) != 1 {
		t.Fatalf("%v %v", err, entries)
	}
	// Missing: nothing to do.
	if err := removeProfileDir(root, p); err != nil {
		t.Fatal(err)
	}
}
