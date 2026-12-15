package fsutil

import (
	"context"
	"errors"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"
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

func TestChecksummedJSONDetectsCorruption(t *testing.T) {
	p := filepath.Join(t.TempDir(), "doc.json")
	if err := WriteVersionedJSONSum(p, "s", 1, map[string]string{"a": "b"}); err != nil {
		t.Fatal(err)
	}
	var v map[string]string
	if _, err := ReadVersionedJSON(p, "s", 1, &v); err != nil || v["a"] != "b" {
		t.Fatalf("read: %v %v", v, err)
	}
	b, _ := os.ReadFile(p)
	if err := os.WriteFile(p, []byte(strings.Replace(string(b), `"b"`, `"c"`, 1)), 0o600); err != nil {
		t.Fatal(err)
	}
	if _, err := ReadVersionedJSON(p, "s", 1, &v); !errors.Is(err, ErrCorrupt) {
		t.Fatalf("tampered document accepted: %v", err)
	}
	// Documents without a checksum (older writers) are still accepted.
	if err := WriteVersionedJSON(p, "s", 1, map[string]string{"a": "b"}); err != nil {
		t.Fatal(err)
	}
	if _, err := ReadVersionedJSON(p, "s", 1, &v); err != nil {
		t.Fatal(err)
	}
}

func TestLock(t *testing.T) {
	p := filepath.Join(t.TempDir(), "x.lock")
	ctx := context.Background()
	unlock, err := Lock(ctx, p, time.Second, time.Minute)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := Lock(ctx, p, 30*time.Millisecond, time.Minute); !errors.Is(err, ErrLocked) {
		t.Fatalf("second lock acquired: %v", err)
	}
	unlock()
	unlock2, err := Lock(ctx, p, time.Second, time.Minute)
	if err != nil {
		t.Fatal(err)
	}
	unlock2()
	// A stale lock left by a crashed process is taken over.
	if err := os.WriteFile(p, []byte("1 old\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	old := time.Now().Add(-time.Hour)
	_ = os.Chtimes(p, old, old)
	unlock3, err := Lock(ctx, p, 30*time.Millisecond, time.Minute)
	if err != nil {
		t.Fatalf("stale lock not taken over: %v", err)
	}
	unlock3()
}
