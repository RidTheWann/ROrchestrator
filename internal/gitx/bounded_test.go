package gitx

import (
	"context"
	"fmt"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"testing"
)

// A huge untracked file is listed by size without being read into memory.
func TestDiffDoesNotReadHugeUntrackedFiles(t *testing.T) {
	root, git := newTestRepo(t)
	if err := os.WriteFile(filepath.Join(root, "a.txt"), []byte("one\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	git("add", ".")
	git("commit", "-qm", "init")
	const size = 64 << 20
	f, err := os.Create(filepath.Join(root, "huge.log"))
	if err != nil {
		t.Fatal(err)
	}
	if _, err := f.WriteString(strings.Repeat("text line\n", 1000)); err != nil { // beyond the binary sniff
		t.Fatal(err)
	}
	if err := f.Truncate(size); err != nil { // sparse: cheap to create
		t.Fatal(err)
	}
	_ = f.Close()
	ctx := context.Background()
	g, err := Open(ctx, root)
	if err != nil {
		t.Fatal(err)
	}
	var before, after runtime.MemStats
	runtime.GC()
	runtime.ReadMemStats(&before)
	diff, err := g.Diff(ctx, "", nil)
	runtime.ReadMemStats(&after)
	if err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(diff, fmt.Sprintf("untracked, %d bytes, too large to include", size)) {
		t.Fatalf("huge file not listed by size:\n%s", diff)
	}
	if grew := after.TotalAlloc - before.TotalAlloc; grew > 16<<20 {
		t.Fatalf("Diff allocated %d MiB for a %d MiB untracked file", grew>>20, size>>20)
	}
}

func TestReadUntracked(t *testing.T) {
	dir := t.TempDir()
	small := filepath.Join(dir, "small.txt")
	if err := os.WriteFile(small, []byte("hello\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	fi, _ := os.Lstat(small)
	b, n, err := readUntracked(small, fi)
	if err != nil || string(b) != "hello\n" || n != 6 {
		t.Fatalf("small: %q %d %v", b, n, err)
	}
	big := filepath.Join(dir, "big.txt")
	if err := os.WriteFile(big, []byte(strings.Repeat("x", maxUntrackedDiff+10)), 0o644); err != nil {
		t.Fatal(err)
	}
	fi, _ = os.Lstat(big)
	b, n, err = readUntracked(big, fi)
	if err != nil || len(b) != binarySniff || n != maxUntrackedDiff+10 {
		t.Fatalf("big: %d bytes read, size %d, %v", len(b), n, err)
	}
	// A file replaced after Lstat is not read.
	if _, _, err := readUntracked(big, mustLstat(t, small)); err == nil {
		t.Fatal("swapped file read")
	}
}

func mustLstat(t *testing.T, p string) os.FileInfo {
	t.Helper()
	fi, err := os.Lstat(p)
	if err != nil {
		t.Fatal(err)
	}
	return fi
}

func TestHashFileKinds(t *testing.T) {
	dir := t.TempDir()
	a := filepath.Join(dir, "a")
	if err := os.WriteFile(a, []byte("one"), 0o644); err != nil {
		t.Fatal(err)
	}
	if hashFile(a) == "" || hashFile(dir) != "" || hashFile(filepath.Join(dir, "missing")) != "" {
		t.Fatal("regular/dir/missing hashes")
	}
	if runtime.GOOS == "windows" {
		return
	}
	l := filepath.Join(dir, "l")
	if err := os.Symlink("a", l); err != nil {
		t.Fatal(err)
	}
	h1 := hashFile(l)
	if h1 == "" || h1 == hashFile(a) {
		t.Fatal("symlink must hash its target path, not the target's content")
	}
	_ = os.Remove(l)
	if err := os.Symlink("b", l); err != nil {
		t.Fatal(err)
	}
	if hashFile(l) == h1 {
		t.Fatal("retargeted symlink hashes the same")
	}
}
