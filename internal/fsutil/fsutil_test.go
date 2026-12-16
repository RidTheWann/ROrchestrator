package fsutil

import (
	"context"
	"errors"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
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
	unlock() // releasing twice is harmless
	unlock2, err := Lock(ctx, p, time.Second, time.Minute)
	if err != nil {
		t.Fatal(err)
	}
	unlock2()
	// A lock file left behind by a crashed process (no holder) never
	// blocks: the lock dies with its holder.
	if err := os.WriteFile(p, []byte("1 old\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	unlock3, err := Lock(ctx, p, 30*time.Millisecond, time.Minute)
	if err != nil {
		t.Fatalf("leftover lock file blocked: %v", err)
	}
	unlock3()
}

// TestLockStaleDoesNotBreakHeldLock: a held lock is never taken over just
// because its file looks old (the old implementation deleted it).
func TestLockStaleDoesNotBreakHeldLock(t *testing.T) {
	if !haveOSLock {
		t.Skip("no OS lock on this platform")
	}
	p := filepath.Join(t.TempDir(), "x.lock")
	unlock, err := Lock(context.Background(), p, time.Second, time.Millisecond)
	if err != nil {
		t.Fatal(err)
	}
	defer unlock()
	old := time.Now().Add(-time.Hour)
	_ = os.Chtimes(p, old, old)
	if _, err := Lock(context.Background(), p, 50*time.Millisecond, time.Millisecond); !errors.Is(err, ErrLocked) {
		t.Fatalf("held lock taken over as stale: %v", err)
	}
}

func TestLockContention(t *testing.T) {
	p := filepath.Join(t.TempDir(), "x.lock")
	const workers, rounds = 8, 25
	var inside, maxInside, total int32
	var wg sync.WaitGroup
	errc := make(chan error, workers)
	for w := 0; w < workers; w++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			for r := 0; r < rounds; r++ {
				unlock, err := Lock(context.Background(), p, 30*time.Second, time.Minute)
				if err != nil {
					errc <- err
					return
				}
				n := atomic.AddInt32(&inside, 1)
				for {
					m := atomic.LoadInt32(&maxInside)
					if n <= m || atomic.CompareAndSwapInt32(&maxInside, m, n) {
						break
					}
				}
				atomic.AddInt32(&total, 1)
				time.Sleep(50 * time.Microsecond)
				atomic.AddInt32(&inside, -1)
				unlock()
			}
		}()
	}
	wg.Wait()
	close(errc)
	for err := range errc {
		t.Fatal(err)
	}
	if maxInside != 1 || total != workers*rounds {
		t.Fatalf("mutual exclusion broken: max holders %d, total %d", maxInside, total)
	}
}

func TestLockContextCancel(t *testing.T) {
	p := filepath.Join(t.TempDir(), "x.lock")
	unlock, err := Lock(context.Background(), p, time.Second, time.Minute)
	if err != nil {
		t.Fatal(err)
	}
	defer unlock()
	ctx, cancel := context.WithCancel(context.Background())
	go func() {
		time.Sleep(30 * time.Millisecond)
		cancel()
	}()
	start := time.Now()
	_, err = Lock(ctx, p, 10*time.Second, time.Minute)
	if !errors.Is(err, context.Canceled) {
		t.Fatalf("want context.Canceled, got %v", err)
	}
	if d := time.Since(start); d > 5*time.Second {
		t.Fatalf("cancellation ignored for %v", d)
	}
}

func TestLockExclFallback(t *testing.T) {
	p := filepath.Join(t.TempDir(), "x.lock")
	ctx := context.Background()
	unlock, err := lockExcl(ctx, p, time.Second, time.Minute)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := lockExcl(ctx, p, 30*time.Millisecond, time.Minute); !errors.Is(err, ErrLocked) {
		t.Fatalf("second lock acquired: %v", err)
	}
	unlock()
	// A stale lock left by a crashed process is taken over.
	if err := os.WriteFile(p, []byte("1 old\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	old := time.Now().Add(-time.Hour)
	_ = os.Chtimes(p, old, old)
	unlock2, err := lockExcl(ctx, p, 30*time.Millisecond, time.Minute)
	if err != nil {
		t.Fatalf("stale lock not taken over: %v", err)
	}
	// Release only removes the caller's own lock file.
	if err := os.WriteFile(p, []byte("someone else\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	unlock2()
	if b, err := os.ReadFile(p); err != nil || string(b) != "someone else\n" {
		t.Fatalf("unlock removed another holder's lock: %q %v", b, err)
	}
	// A stale lock that cannot be removed (here: a non-empty directory)
	// waits, honouring ctx, instead of spinning.
	stuck := filepath.Join(t.TempDir(), "stuck.lock")
	if err := os.MkdirAll(filepath.Join(stuck, "x"), 0o700); err != nil {
		t.Fatal(err)
	}
	_ = os.Chtimes(stuck, old, old)
	ctx2, cancel := context.WithTimeout(ctx, 50*time.Millisecond)
	defer cancel()
	if _, err := lockExcl(ctx2, stuck, 10*time.Second, time.Nanosecond); !errors.Is(err, context.DeadlineExceeded) {
		t.Fatalf("want deadline exceeded, got %v", err)
	}
	if _, err := lockExcl(ctx, stuck, 50*time.Millisecond, time.Nanosecond); !errors.Is(err, ErrLocked) {
		t.Fatalf("want ErrLocked after wait, got %v", err)
	}
}

func TestUpdateVersionedJSON(t *testing.T) {
	dir := t.TempDir()
	p := filepath.Join(dir, "counter.json")
	type doc struct{ N int }
	ctx := context.Background()
	var wg sync.WaitGroup
	for i := 0; i < 10; i++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			err := UpdateVersionedJSON(ctx, p, p+".lock", "counter", 1, 30*time.Second, func(d *doc, stored int) error {
				d.N++
				return nil
			})
			if err != nil {
				t.Error(err)
			}
		}()
	}
	wg.Wait()
	var got doc
	if _, err := ReadVersionedJSON(p, "counter", 1, &got); err != nil || got.N != 10 {
		t.Fatalf("lost updates: %+v %v", got, err)
	}
	err := UpdateVersionedJSON(ctx, p, p+".lock", "counter", 1, time.Second, func(d *doc, stored int) error {
		if stored != 1 {
			t.Errorf("stored version %d", stored)
		}
		d.N = 99
		return ErrNoChange
	})
	if err != nil {
		t.Fatal(err)
	}
	if _, err := ReadVersionedJSON(p, "counter", 1, &got); err != nil || got.N != 10 {
		t.Fatalf("ErrNoChange wrote: %+v %v", got, err)
	}
	boom := errors.New("boom")
	if err := UpdateVersionedJSON(ctx, p, p+".lock", "counter", 1, time.Second, func(*doc, int) error { return boom }); !errors.Is(err, boom) {
		t.Fatalf("callback error lost: %v", err)
	}
}

func symlinkOrSkip(t *testing.T, target, link string) {
	t.Helper()
	if err := os.MkdirAll(filepath.Dir(link), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(target, link); err != nil {
		t.Skipf("symlinks unavailable: %v", err)
	}
}

func TestWithinRootSymlinks(t *testing.T) {
	base := t.TempDir()
	root := filepath.Join(base, "root")
	if err := os.MkdirAll(filepath.Join(root, "a", "b"), 0o700); err != nil {
		t.Fatal(err)
	}
	outside := filepath.Join(base, "outside") // never created
	symlinkOrSkip(t, outside, filepath.Join(root, "evil"))
	symlinkOrSkip(t, "../../../outside", filepath.Join(root, "a", "b", "rel-evil"))
	symlinkOrSkip(t, "../..", filepath.Join(root, "a", "b", "hop"))
	symlinkOrSkip(t, "hop/..", filepath.Join(root, "a", "b", "escape"))
	symlinkOrSkip(t, "evil", filepath.Join(root, "chain1"))
	symlinkOrSkip(t, "chain1/x", filepath.Join(root, "chain2"))
	symlinkOrSkip(t, "a/b", filepath.Join(root, "inner"))
	symlinkOrSkip(t, "loop2", filepath.Join(root, "loop1"))
	symlinkOrSkip(t, "loop1", filepath.Join(root, "loop2"))
	// A link to the root (as /var -> /private/var on macOS).
	viaLink := filepath.Join(base, "rootlink")
	symlinkOrSkip(t, root, viaLink)

	for _, tc := range []struct {
		target string
		want   bool
	}{
		{"evil", false},                // dangling absolute link
		{"evil/new.txt", false},        // below a dangling link
		{"a/b/rel-evil", false},        // dangling relative link
		{"a/b/escape", false},          // chained: hop/.. where hop -> ../..
		{"a/b/escape/x", false},        //
		{"chain2", false},              // link -> link -> dangling outside
		{"missing/../evil", false},     // ".." after a missing component
		{"a/b/hop", true},              // ../.. from a/b is root itself
		{"inner/new.txt", true},        // relative link inside, new file
		{"a/b/not/yet/created", true},  // non-existent trailing components
		{"loop1", false},               // cycle: error, so not within
		{"a/missing/../b/hop/a", true}, //
	} {
		got := WithinRoot(root, filepath.Join(root, filepath.FromSlash(tc.target)))
		if got != tc.want {
			t.Errorf("WithinRoot(%s) = %v, want %v", tc.target, got, tc.want)
		}
		if _, err := SafeJoin(root, filepath.FromSlash(tc.target)); (err == nil) != tc.want {
			t.Errorf("SafeJoin(%s) err = %v, want ok=%v", tc.target, err, tc.want)
		}
	}
	// The root and the target may be spelled through different links.
	if !WithinRoot(viaLink, filepath.Join(root, "a", "new")) || !WithinRoot(root, filepath.Join(viaLink, "a", "new")) {
		t.Error("root reached through a symlink should still contain its files")
	}
	if WithinRoot(viaLink, filepath.Join(viaLink, "evil")) {
		t.Error("dangling link escape through a linked root")
	}
	if _, err := resolve(filepath.Join(root, "loop1")); !errors.Is(err, errTooManyLinks) {
		t.Errorf("cycle: want errTooManyLinks, got %v", err)
	}
}

func TestNoSymlinkParents(t *testing.T) {
	base := t.TempDir()
	root := filepath.Join(base, "root")
	if err := os.MkdirAll(filepath.Join(root, "real", "dir"), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(root, "file"), nil, 0o600); err != nil {
		t.Fatal(err)
	}
	symlinkOrSkip(t, base, filepath.Join(root, "real", "up"))
	symlinkOrSkip(t, "dir", filepath.Join(root, "real", "inside"))
	for _, tc := range []struct {
		rel     string
		ok      bool
		symlink bool
	}{
		{"real/dir/x.go", true, false},
		{"real/new/deeper/x.go", true, false},
		{"real/up", true, false}, // the final element is the caller's job
		{"real/up/x.go", false, true},
		{"real/inside/x.go", false, true}, // even a link that stays inside
		{"file/x.go", false, false},
		{"../outside.go", false, false},
	} {
		err := NoSymlinkParents(root, filepath.Join(root, filepath.FromSlash(tc.rel)))
		if (err == nil) != tc.ok || errors.Is(err, ErrSymlinkPath) != tc.symlink {
			t.Errorf("%s: err = %v, want ok=%v symlink=%v", tc.rel, err, tc.ok, tc.symlink)
		}
	}
	// A root reached through a link is fine.
	viaLink := filepath.Join(base, "rootlink")
	symlinkOrSkip(t, root, viaLink)
	if err := NoSymlinkParents(viaLink, filepath.Join(viaLink, "real", "dir", "x")); err != nil {
		t.Errorf("linked root: %v", err)
	}
}
