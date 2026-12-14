package store

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

func TestEnsureCreatesIgnoreFile(t *testing.T) {
	root := t.TempDir()
	created, err := Ensure(root)
	if err != nil || !created {
		t.Fatalf("Ensure: created=%v err=%v", created, err)
	}
	if !Initialized(root) {
		t.Fatal("not initialized after Ensure")
	}
	gi, err := os.ReadFile(filepath.Join(Dir(root), ".gitignore"))
	if err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(string(gi), "*\n") || !strings.Contains(string(gi), "!config.toml") {
		t.Fatalf("unexpected .gitignore: %q", gi)
	}
	if created, err = Ensure(root); err != nil || created {
		t.Fatalf("second Ensure: created=%v err=%v", created, err)
	}
}

func TestNewIDUnique(t *testing.T) {
	seen := map[string]bool{}
	for i := 0; i < 200; i++ {
		id := NewID("run")
		if !strings.HasPrefix(id, "run-") || seen[id] {
			t.Fatalf("bad or duplicate id %q", id)
		}
		seen[id] = true
	}
}

func TestPruneRunsHonoursRetention(t *testing.T) {
	root := t.TempDir()
	oldDir, err := RunDir(root, "run-old")
	if err != nil {
		t.Fatal(err)
	}
	newDir, err := RunDir(root, "run-new")
	if err != nil {
		t.Fatal(err)
	}
	other := filepath.Join(Dir(root), "runs", "keep-me")
	if err := os.MkdirAll(other, 0o700); err != nil {
		t.Fatal(err)
	}
	past := time.Now().Add(-40 * 24 * time.Hour)
	for _, d := range []string{oldDir, other} {
		if err := os.Chtimes(d, past, past); err != nil {
			t.Fatal(err)
		}
	}
	if n, err := PruneRuns(root, 0); err != nil || n != 0 {
		t.Fatalf("retention 0 must keep everything: n=%d err=%v", n, err)
	}
	n, err := PruneRuns(root, 30)
	if err != nil || n != 1 {
		t.Fatalf("PruneRuns: n=%d err=%v", n, err)
	}
	if _, err := os.Stat(oldDir); !os.IsNotExist(err) {
		t.Fatal("expired run dir was not removed")
	}
	for _, d := range []string{newDir, other} {
		if _, err := os.Stat(d); err != nil {
			t.Fatalf("%s should be kept: %v", d, err)
		}
	}
}

func TestRunDirRejectsTraversal(t *testing.T) {
	root := t.TempDir()
	if _, err := RunDir(root, "../../escape"); err == nil {
		t.Fatal("RunDir accepted a traversal id")
	}
}
