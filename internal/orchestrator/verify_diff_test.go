package orchestrator

import (
	"strings"
	"testing"
	"unicode/utf8"
)

func TestSplitDiffPaths(t *testing.T) {
	diff := "diff --git a/plain.go b/plain.go\n" +
		"--- a/plain.go\n+++ b/plain.go\n@@ -1 +1 @@\n-a\n+b\n" +
		"diff --git a/my dir/x y.go b/my dir/x y.go\n" +
		"--- a/my dir/x y.go\n+++ b/my dir/x y.go\n@@ -1 +1 @@\n-a\n+++ b/not/a/header\n" +
		"diff --git a/old name.go b/new name.go\n" +
		"similarity index 90%\nrename from old name.go\nrename to new name.go\n" +
		"diff --git \"a/caf\\303\\251.go\" \"b/caf\\303\\251.go\"\n" +
		"--- \"a/caf\\303\\251.go\"\n+++ \"b/caf\\303\\251.go\"\n@@ -1 +1 @@\n-a\n+b\n" +
		"diff --git a/gone b/gone\ndeleted file mode 100644\n--- a/gone\n+++ /dev/null\n@@ -1 +0,0 @@\n-x\n"
	secs := splitDiff(diff)
	var paths []string
	var joined strings.Builder
	for _, s := range secs {
		paths = append(paths, s.path)
		joined.WriteString(s.text)
	}
	want := []string{"plain.go", "my dir/x y.go", "new name.go", "café.go", "gone"}
	if strings.Join(paths, "|") != strings.Join(want, "|") {
		t.Fatalf("paths %q, want %q", paths, want)
	}
	if joined.String() != diff {
		t.Fatal("sections do not add up to the diff")
	}
	if got := splitDiff("preamble\n" + diff); len(got) != len(want)+1 || got[0].path != "" || got[0].text != "preamble\n" {
		t.Fatalf("preamble section %+v", got[0])
	}
}

func TestSplitDiffLarge(t *testing.T) {
	var b strings.Builder
	for i := 0; i < 20000; i++ {
		b.WriteString("diff --git a/f.go b/f.go\n--- a/f.go\n+++ b/f.go\n@@ -1 +1 @@\n-a\n+b\n")
	}
	if n := len(splitDiff(b.String())); n != 20000 {
		t.Fatalf("%d sections", n)
	}
}

func TestCapDiffCutsOnRuneBoundary(t *testing.T) {
	body := strings.Repeat("+héllo wörld ✓\n", 500)
	diff := "diff --git a/x.txt b/x.txt\n--- a/x.txt\n+++ b/x.txt\n@@ -0,0 +1,500 @@\n" + body
	for budget := 10; budget < 40; budget++ {
		out, omitted := capDiff(diff, budget)
		if !utf8.ValidString(out) {
			t.Fatalf("budget %d: cut inside a character", budget)
		}
		if len(omitted) != 0 || !strings.Contains(out, "[diff truncated: read x.txt directly") {
			t.Fatalf("budget %d: %q %v", budget, out, omitted)
		}
	}
}
