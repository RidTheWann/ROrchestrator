package workspace

import (
	"errors"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"testing"
)

func write(t *testing.T, root, rel, content string) {
	t.Helper()
	full := filepath.Join(root, filepath.FromSlash(rel))
	if err := os.MkdirAll(filepath.Dir(full), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(full, []byte(content), 0o644); err != nil {
		t.Fatal(err)
	}
}

func project(t *testing.T) string {
	root := t.TempDir()
	write(t, root, "main.go", "package main\n")
	write(t, root, "assets/sprite.png", "\x89PNG\x00\x01binary")
	write(t, root, "game/level1.txt", "a\nb\nc\n")
	write(t, root, ".env", "API_KEY=do-not-copy\n")
	write(t, root, "node_modules/lib/index.js", "module.exports = 1\n")
	write(t, root, ".git/HEAD", "ref: refs/heads/main\n")
	write(t, root, ".rorch/state.json", "{}")
	return root
}

func TestCopyScanAndChanged(t *testing.T) {
	src := project(t)
	dst := filepath.Join(t.TempDir(), "sandbox")
	tree, _, err := Copy(src, dst, Options{})
	if err != nil {
		t.Fatal(err)
	}
	got := strings.Join(tree.Paths(), ",")
	if got != "assets/sprite.png,game/level1.txt,main.go" {
		t.Fatalf("copied %s", got)
	}
	for _, p := range []string{".env", "node_modules", ".git", ".rorch"} {
		if _, err := os.Stat(filepath.Join(dst, p)); err == nil {
			t.Errorf("%s copied into the sandbox", p)
		}
	}
	if b, _ := os.ReadFile(filepath.Join(dst, "assets/sprite.png")); string(b) != "\x89PNG\x00\x01binary" {
		t.Fatal("binary content changed")
	}
	if src, _ := Scan(src, Options{}); len(Changed(src, tree)) != 0 {
		t.Fatalf("scan of the source differs from the copy: %v", Changed(src, tree))
	}

	write(t, dst, "game/level1.txt", "a\nB\nc\n")
	write(t, dst, "game/level2.txt", "new\n")
	if err := os.Remove(filepath.Join(dst, "main.go")); err != nil {
		t.Fatal(err)
	}
	write(t, dst, "node_modules/x/y.js", "ignored\n")
	write(t, dst, ".env", "SECRET=2\n")
	after, err := Scan(dst, Options{})
	if err != nil {
		t.Fatal(err)
	}
	if got := strings.Join(Changed(tree, after), ","); got != "game/level1.txt,game/level2.txt,main.go" {
		t.Fatalf("changed %s", got)
	}
}

func TestCopyLimitsAndLinks(t *testing.T) {
	src := project(t)
	if _, _, err := Copy(src, filepath.Join(t.TempDir(), "s"), Options{MaxFiles: 2}); !errors.Is(err, ErrTooLarge) {
		t.Fatalf("file limit: %v", err)
	}
	if _, _, err := Copy(src, filepath.Join(t.TempDir(), "s"), Options{MaxBytes: 4}); !errors.Is(err, ErrTooLarge) {
		t.Fatalf("byte limit: %v", err)
	}
	if runtime.GOOS == "windows" {
		t.Skip("symlink creation needs a privilege on Windows")
	}
	outside := t.TempDir()
	if err := os.Symlink(outside, filepath.Join(src, "escape")); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink("../main.go", filepath.Join(src, "game/main-link.go")); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink("../../etc", filepath.Join(src, "game/up")); err != nil {
		t.Fatal(err)
	}
	dst := filepath.Join(t.TempDir(), "s")
	tree, skipped, err := Copy(src, dst, Options{})
	if err != nil {
		t.Fatal(err)
	}
	if strings.Join(skipped, ",") != "escape,game/up" {
		t.Fatalf("skipped %v", skipped)
	}
	if e := tree["game/main-link.go"]; !e.IsLink() || e.Link != "../main.go" {
		t.Fatalf("inside link %+v", e)
	}
}

// TestCopyDropsChainedEscapingLinks: each link looks inside on its own
// (a/b/hop -> ../.. is the root, a/b/escape -> hop/.. lexically is a/b), but
// together escape resolves to the parent of the copy.
func TestCopyDropsChainedEscapingLinks(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("symlink creation needs a privilege on Windows")
	}
	src := project(t)
	if err := os.MkdirAll(filepath.Join(src, "a", "b"), 0o755); err != nil {
		t.Fatal(err)
	}
	for link, target := range map[string]string{
		"a/b/hop":     "../..",
		"a/b/escape":  "hop/..",
		"a/b/deeper":  "escape/x",
		"a/b/fine":    "hop/main.go",
		"a/b/via-dir": "hop/game",
	} {
		if err := os.Symlink(target, filepath.Join(src, filepath.FromSlash(link))); err != nil {
			t.Fatal(err)
		}
	}
	if !linkStaysInside("a/b/escape", "hop/..") {
		t.Fatal("precondition: the lexical check alone accepts the chained link")
	}
	dst := filepath.Join(t.TempDir(), "s")
	tree, skipped, err := Copy(src, dst, Options{})
	if err != nil {
		t.Fatal(err)
	}
	if got := strings.Join(skipped, ","); got != "a/b/deeper,a/b/escape" {
		t.Fatalf("skipped %q", got)
	}
	for _, rel := range []string{"a/b/escape", "a/b/deeper"} {
		if _, ok := tree[rel]; ok {
			t.Fatalf("%s still in tree", rel)
		}
		if _, err := os.Lstat(filepath.Join(dst, filepath.FromSlash(rel))); !os.IsNotExist(err) {
			t.Fatalf("%s left in the copy: %v", rel, err)
		}
	}
	for _, rel := range []string{"a/b/hop", "a/b/fine", "a/b/via-dir"} {
		if e := tree[rel]; !e.IsLink() {
			t.Fatalf("inside link %s dropped: %+v", rel, e)
		}
	}
}

func TestCopyNeverCopiesItself(t *testing.T) {
	src := project(t)
	dst := filepath.Join(src, "sandbox")
	tree, _, err := Copy(src, dst, Options{})
	if err != nil {
		t.Fatal(err)
	}
	for p := range tree {
		if strings.HasPrefix(p, "sandbox") {
			t.Fatalf("sandbox copied into itself: %s", p)
		}
	}
}

func TestUnifiedDiff(t *testing.T) {
	a := strings.Split("1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12", "\n")
	b := strings.Split("1\n2\nthree\n4\n5\n6\n7\n8\n9\n10\n11\n12\n13", "\n")
	got := Unified(a, b)
	want := "@@ -1,6 +1,6 @@\n 1\n 2\n-3\n+three\n 4\n 5\n 6\n@@ -10,3 +10,4 @@\n 10\n 11\n 12\n+13\n"
	if got != want {
		t.Fatalf("diff:\n%s\nwant:\n%s", got, want)
	}
	if got := Unified(nil, []string{"x"}); got != "@@ -0,0 +1 @@\n+x\n" {
		t.Fatalf("new file hunk %q", got)
	}
	if got := Unified([]string{"x", "y"}, nil); got != "@@ -1,2 +0,0 @@\n-x\n-y\n" {
		t.Fatalf("deleted hunk %q", got)
	}
	if Unified(a, a) != "" {
		t.Fatal("identical input produced a diff")
	}
}

func TestMyersFallsBackOnHugeChanges(t *testing.T) {
	var a, b []string
	for i := 0; i < 50; i++ {
		a = append(a, "a"+string(rune('A'+i%26)))
		b = append(b, "b"+string(rune('A'+i%26)))
	}
	if _, ok := myers(a, b, 10); ok {
		t.Fatal("limit not enforced")
	}
	if got := Unified(a, b); strings.Count(got, "\n-") != 50 || strings.Count(got, "\n+") != 50 {
		t.Fatalf("replacement diff wrong:\n%s", got)
	}
}

func TestDiffFileKinds(t *testing.T) {
	oldRoot, newRoot := project(t), t.TempDir()
	write(t, newRoot, "game/level1.txt", "a\nB\nc\n")
	write(t, newRoot, "assets/sprite.png", "\x89PNG\x00\x02")
	write(t, newRoot, "notes.md", "hello\n")
	d := Diff("game/level1.txt", Side{Root: oldRoot}, Side{Root: newRoot})
	if !strings.Contains(d, "--- a/game/level1.txt\n+++ b/game/level1.txt\n@@ -1,3 +1,3 @@\n a\n-b\n+B\n c\n") {
		t.Fatalf("text diff:\n%s", d)
	}
	if d := Diff("assets/sprite.png", Side{Root: oldRoot}, Side{Root: newRoot}); !strings.Contains(d, "Binary files a/assets/sprite.png and b/assets/sprite.png differ") {
		t.Fatalf("binary diff:\n%s", d)
	}
	if d := Diff("notes.md", Side{Root: oldRoot, Missing: true}, Side{Root: newRoot}); !strings.Contains(d, "new file\n--- /dev/null\n+++ b/notes.md\n@@ -0,0 +1 @@\n+hello\n") {
		t.Fatalf("new file diff:\n%s", d)
	}
	if d := Diff("main.go", Side{Root: oldRoot}, Side{Root: newRoot, Missing: true}); !strings.Contains(d, "deleted file\n--- a/main.go\n+++ /dev/null\n") {
		t.Fatalf("deleted diff:\n%s", d)
	}
	if d := Diff(".env", Side{Root: oldRoot}, Side{Root: newRoot}); strings.Contains(d, "do-not-copy") || !strings.Contains(d, "secret file diff omitted") {
		t.Fatalf("secret diff:\n%s", d)
	}
	if d := Diff("main.go", Side{Unavailable: true, Note: "changed in the project"}, Side{Root: newRoot}); !strings.Contains(d, "changed in the project; content not compared") {
		t.Fatalf("unavailable diff:\n%s", d)
	}
}
