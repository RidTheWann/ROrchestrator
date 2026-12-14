package fsutil

import (
	"errors"
	"os"
	"path/filepath"
	"testing"
)

func TestAtomicWriteAndVersionedJSON(t *testing.T) {
	dir := t.TempDir()
	p := filepath.Join(dir, "sub", "doc.json")
	type doc struct{ A int }
	if err := WriteVersionedJSON(p, "test", 1, doc{A: 7}); err != nil {
		t.Fatal(err)
	}
	var got doc
	v, err := ReadVersionedJSON(p, "test", 1, &got)
	if err != nil || v != 1 || got.A != 7 {
		t.Fatalf("got %v %d %v", got, v, err)
	}
	if _, err := ReadVersionedJSON(p, "other", 1, &got); !errors.Is(err, ErrSchemaMismatch) {
		t.Fatalf("expected schema mismatch, got %v", err)
	}
	if err := WriteVersionedJSON(p, "test", 3, doc{}); err != nil {
		t.Fatal(err)
	}
	if _, err := ReadVersionedJSON(p, "test", 2, &got); !errors.Is(err, ErrSchemaMismatch) {
		t.Fatalf("expected newer-version rejection, got %v", err)
	}
	if _, err := ReadVersionedJSON(filepath.Join(dir, "missing"), "test", 1, &got); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("expected not exist, got %v", err)
	}
	entries, _ := os.ReadDir(filepath.Dir(p))
	if len(entries) != 1 {
		t.Fatalf("temp files left behind: %v", entries)
	}
}

func TestWithinRoot(t *testing.T) {
	root := t.TempDir()
	if !WithinRoot(root, filepath.Join(root, "a", "b")) {
		t.Fatal("child should be within root")
	}
	if WithinRoot(root, filepath.Join(root, "..", "x")) {
		t.Fatal("parent escape should be rejected")
	}
	outside := t.TempDir()
	link := filepath.Join(root, "link")
	if err := os.Symlink(outside, link); err == nil {
		if WithinRoot(root, filepath.Join(link, "f")) {
			t.Fatal("symlink escape should be rejected")
		}
	}
	if _, err := SafeJoin(root, "../etc/passwd"); err == nil {
		t.Fatal("SafeJoin should reject traversal")
	}
	if _, err := SafeJoin(root, "/etc/passwd"); err == nil {
		t.Fatal("SafeJoin should reject absolute paths")
	}
	if _, err := SafeJoin(root, "ok/file.go"); err != nil {
		t.Fatal(err)
	}
}
