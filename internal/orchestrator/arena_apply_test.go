package orchestrator

import (
	"context"
	"os"
	"path/filepath"
	"runtime"
	"sort"
	"strings"
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/config"
)

// tree lists every entry below root (files with content, links with their
// target, directories with a trailing slash).
func tree(t *testing.T, root string) string {
	t.Helper()
	var out []string
	err := filepath.Walk(root, func(p string, info os.FileInfo, err error) error {
		if err != nil {
			return err
		}
		rel, _ := filepath.Rel(root, p)
		rel = filepath.ToSlash(rel)
		switch {
		case rel == ".":
		case info.Mode()&os.ModeSymlink != 0:
			l, _ := os.Readlink(p)
			out = append(out, rel+" -> "+l)
		case info.IsDir():
			out = append(out, rel+"/")
		default:
			b, _ := os.ReadFile(p)
			out = append(out, rel+"="+string(b))
		}
		return nil
	})
	if err != nil {
		t.Fatal(err)
	}
	sort.Strings(out)
	return strings.Join(out, "\n")
}

func symlinkOrSkip(t *testing.T, target, link string) {
	t.Helper()
	if err := os.MkdirAll(filepath.Dir(link), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(target, link); err != nil {
		t.Skip("symlinks unavailable: " + err.Error())
	}
}

// Links that lead outside the project are refused, also when the escape
// only appears through another link of the same candidate or through a
// dangling link; the project is left exactly as it was.
func TestApplyCompeteCandidateRefusesEscapingLinks(t *testing.T) {
	cases := []struct {
		name  string
		links map[string]string // path -> target, in the candidate
		files map[string]string // path -> content, in the candidate
		order []string          // the candidate's changed files
	}{
		{name: "relative escape", links: map[string]string{"up": "../outside"}, order: []string{"up"}},
		{name: "dangling escape", links: map[string]string{"d/gone": "../../nowhere/x"}, order: []string{"d/gone"}},
		{name: "absolute target", links: map[string]string{"abs": "/etc/passwd"}, order: []string{"abs"}},
		{name: "chained links (link first)",
			links: map[string]string{"a/b/hop": "../..", "a/b/escape": "hop/.."},
			order: []string{"a/b/hop", "a/b/escape"}},
		{name: "chained links (escape first)",
			links: map[string]string{"a/b/hop": "../..", "a/b/escape": "hop/.."},
			order: []string{"a/b/escape", "a/b/hop"}},
		{name: "write through a chained link",
			links: map[string]string{"a/hop": "..", "a/esc": "hop/.."},
			files: map[string]string{"a/esc/planted.txt": "pwned"},
			order: []string{"a/hop", "a/esc", "a/esc/planted.txt"}},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			if runtime.GOOS == "windows" {
				t.Skip("symlink semantics differ on Windows")
			}
			base := t.TempDir()
			root := filepath.Join(base, "project")
			work := filepath.Join(base, "work")
			writeFile(t, filepath.Join(root, "keep.txt"), "original")
			for p, target := range tc.links {
				symlinkOrSkip(t, target, filepath.Join(work, filepath.FromSlash(p)))
			}
			for p, c := range tc.files {
				// Written through the work tree's own links is fine
				// here; only the project side matters.
				full := filepath.Join(work, filepath.FromSlash(p))
				_ = os.MkdirAll(filepath.Dir(full), 0o755)
				_ = os.WriteFile(full, []byte(c), 0o644)
			}
			before := tree(t, base)
			outside := tree(t, base)
			eng := &Engine{Root: root}
			err := eng.ApplyCompeteCandidate(context.Background(), CompeteCandidate{Provider: "x", WorkDir: work, ChangedFiles: tc.order})
			if err == nil {
				t.Fatalf("escaping candidate applied:\n%s", tree(t, root))
			}
			if got := tree(t, base); got != before {
				t.Fatalf("project or its surroundings changed (%v):\nbefore\n%s\nafter\n%s", err, outside, got)
			}
		})
	}
}

// A failure part way through an apply restores every file already
// applied: changed files get their content back, created files and folders
// are removed.
func TestApplyCompeteCandidateRollsBackOnFailure(t *testing.T) {
	root, work := t.TempDir(), t.TempDir()
	writeFile(t, filepath.Join(root, "a.txt"), "old a")
	writeFile(t, filepath.Join(root, "gone.txt"), "deleted by the candidate")
	// In the project zz is a file; the candidate writes zz/file, which
	// cannot be created: the apply fails after the other files.
	writeFile(t, filepath.Join(root, "zz"), "a file, not a folder")
	writeFile(t, filepath.Join(work, "a.txt"), "new a")
	writeFile(t, filepath.Join(work, "b.txt"), "new b")
	writeFile(t, filepath.Join(work, "c/d/e.txt"), "new e")
	writeFile(t, filepath.Join(work, "zz/file"), "x")
	before := tree(t, root)

	eng := &Engine{Root: root}
	err := eng.ApplyCompeteCandidate(context.Background(), CompeteCandidate{Provider: "x", WorkDir: work,
		ChangedFiles: []string{"a.txt", "b.txt", "c/d/e.txt", "gone.txt", "zz/file"}})
	if err == nil || !strings.Contains(err.Error(), "restored") {
		t.Fatalf("err = %v, want a failure that restored the project", err)
	}
	if got := tree(t, root); got != before {
		t.Fatalf("project not restored:\nbefore\n%s\nafter\n%s", before, got)
	}
}

// Paths that are absolute or climb out of the tree are refused before
// anything is touched.
func TestApplyCompeteCandidateRefusesBadPaths(t *testing.T) {
	root, work := t.TempDir(), t.TempDir()
	writeFile(t, filepath.Join(work, "ok.txt"), "ok")
	eng := &Engine{Root: root}
	for _, bad := range []string{"../escape.txt", "a/../../escape.txt", "/etc/passwd", "."} {
		err := eng.ApplyCompeteCandidate(context.Background(), CompeteCandidate{Provider: "x", WorkDir: work, ChangedFiles: []string{"ok.txt", bad}})
		if err == nil {
			t.Fatalf("%q accepted", bad)
		}
		if _, err := os.Stat(filepath.Join(root, "ok.txt")); !os.IsNotExist(err) {
			t.Fatalf("%q: other files applied although the candidate was refused", bad)
		}
	}
}

// A project folder that is a link to outside the project is not written
// through.
func TestApplyCompeteCandidateRefusesLinkedProjectFolder(t *testing.T) {
	base := t.TempDir()
	root, work, outside := filepath.Join(base, "p"), filepath.Join(base, "w"), filepath.Join(base, "out")
	writeFile(t, filepath.Join(outside, "x.txt"), "outside")
	writeFile(t, filepath.Join(root, "keep.txt"), "k")
	symlinkOrSkip(t, outside, filepath.Join(root, "lib"))
	writeFile(t, filepath.Join(work, "lib/x.txt"), "overwritten")
	eng := &Engine{Root: root}
	if err := eng.ApplyCompeteCandidate(context.Background(), CompeteCandidate{Provider: "x", WorkDir: work, ChangedFiles: []string{"lib/x.txt"}}); err == nil {
		t.Fatal("wrote through a project link to outside")
	}
	if b, _ := os.ReadFile(filepath.Join(outside, "x.txt")); string(b) != "outside" {
		t.Fatalf("file outside the project changed: %q", b)
	}
}

// Each apply without git keeps its originals in a backup folder of its own,
// so a later apply cannot overwrite the backup an earlier undo needs.
func TestArenaBackupDirsAreUnique(t *testing.T) {
	root, work, sandboxes := t.TempDir(), t.TempDir(), t.TempDir()
	writeFile(t, filepath.Join(root, "f.txt"), "v1")
	eng := &Engine{Root: root}
	rep := &CompeteReport{ArenaID: "arena-test", Isolation: config.ArenaCopy, sandboxRoot: sandboxes}

	writeFile(t, filepath.Join(work, "f.txt"), "v2")
	cand := CompeteCandidate{Provider: "x", WorkDir: work, ChangedFiles: []string{"f.txt"}}
	if err := eng.ApplyArenaCandidate(context.Background(), rep, cand); err != nil {
		t.Fatal(err)
	}
	first := rep.Backup
	writeFile(t, filepath.Join(work, "f.txt"), "v3")
	if err := eng.ApplyArenaCandidate(context.Background(), rep, cand); err != nil {
		t.Fatal(err)
	}
	second := rep.Backup
	if first == nil || second == nil || first.Dir == second.Dir {
		t.Fatalf("backups share a folder: %+v %+v", first, second)
	}
	for dir, want := range map[string]string{first.Dir: "v1", second.Dir: "v2"} {
		if filepath.Dir(dir) != sandboxes {
			t.Fatalf("backup %s not directly in the sandbox root", dir)
		}
		if b, err := os.ReadFile(filepath.Join(dir, "f.txt")); err != nil || string(b) != want {
			t.Fatalf("backup %s holds %q (%v), want %q", dir, b, err, want)
		}
	}
	if b, _ := os.ReadFile(filepath.Join(root, "f.txt")); string(b) != "v3" {
		t.Fatalf("project has %q", b)
	}
}

func TestRealPathFollowsDanglingLinks(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("symlink semantics differ on Windows")
	}
	base := t.TempDir()
	real, err := realPath(base)
	if err != nil {
		t.Fatal(err)
	}
	symlinkOrSkip(t, "../elsewhere/file", filepath.Join(base, "in", "dangling"))
	got, err := realPath(filepath.Join(base, "in", "dangling", "child"))
	if err != nil {
		t.Fatal(err)
	}
	if want := filepath.Join(real, "elsewhere", "file", "child"); got != want {
		t.Fatalf("realPath = %s, want %s", got, want)
	}
	symlinkOrSkip(t, "loop", filepath.Join(base, "loop"))
	if _, err := realPath(filepath.Join(base, "loop")); err == nil {
		t.Fatal("link loop not detected")
	}
}
