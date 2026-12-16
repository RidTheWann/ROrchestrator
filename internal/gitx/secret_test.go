package gitx

import (
	"context"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestStripSecretHunks(t *testing.T) {
	const secret = "SECRET_VALUE_9"
	cases := []struct {
		name string
		diff string
	}{
		{"space in path", "diff --git a/my dir/.env b/my dir/.env\nindex 1..2 100644\n--- a/my dir/.env\t\n+++ b/my dir/.env\t\n@@ -1 +1 @@\n-x\n+" + secret + "\n"},
		{"space splits name", "diff --git a/a b/id_rsa b/a b/id_rsa\nnew file mode 100600\n--- /dev/null\n+++ b/a b/id_rsa\t\n@@ -0,0 +1 @@\n+" + secret + "\n"},
		{"quoted octal path", "diff --git \"a/\\303\\251/.env\" \"b/\\303\\251/.env\"\nindex 1..2 100644\n--- \"a/\\303\\251/.env\"\n+++ \"b/\\303\\251/.env\"\n@@ -1 +1 @@\n+" + secret + "\n"},
		{"quoted special char", "diff --git \"a/x\\\"y/.env\" \"b/x\\\"y/.env\"\nnew file mode 100644\n--- /dev/null\n+++ \"b/x\\\"y/.env\"\n@@ -0,0 +1 @@\n+" + secret + "\n"},
		{"rename away from secret", "diff --git a/.env b/notes.txt\nsimilarity index 80%\nrename from .env\nrename to notes.txt\n--- a/.env\n+++ b/notes.txt\n@@ -1 +1 @@\n+" + secret + "\n"},
		{"rename into secret", "diff --git a/notes.txt b/config/.env\nsimilarity index 80%\nrename from notes.txt\nrename to config/.env\n@@ -1 +1 @@\n+" + secret + "\n"},
		{"copy from secret", "diff --git a/id_rsa b/key.txt\nsimilarity index 100%\ncopy from id_rsa\ncopy to key.txt\n--- a/id_rsa\n+++ b/key.txt\n@@ -1 +1 @@\n+" + secret + "\n"},
	}
	ok := "diff --git a/main.go b/main.go\n--- a/main.go\n+++ b/main.go\n@@ -1 +1 @@\n+keep me\n"
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			got := stripSecretHunks(ok + c.diff + ok)
			if strings.Contains(got, secret) {
				t.Fatalf("secret leaked:\n%s", got)
			}
			if strings.Count(got, "+keep me") != 2 || !strings.Contains(got, "[secret file diff omitted]") {
				t.Fatalf("unexpected result:\n%s", got)
			}
		})
	}
	if got := stripSecretHunks(ok); got != ok {
		t.Fatalf("non-secret diff changed:\n%s", got)
	}
}

func TestCUnquote(t *testing.T) {
	for in, want := range map[string]string{
		`"a/\303\251.env"`: "a/\u00e9.env",
		`"a\tb\\c\"d"`:     "a\tb\\c\"d",
	} {
		got, rest, ok := cUnquote(in)
		if !ok || rest != "" || got != want {
			t.Errorf("cUnquote(%s) = %q, %q, %v; want %q", in, got, rest, ok, want)
		}
	}
	if _, _, ok := cUnquote(`"unterminated`); ok {
		t.Error("unterminated string accepted")
	}
}

// A secret file in a directory with a space, and a secret file renamed (and
// edited) to an innocuous name, must not reach the diff, also when the diff
// is restricted to the changed paths.
func TestDiffHidesSecretsWithSpacesAndRenames(t *testing.T) {
	root, git := newTestRepo(t)
	write := func(rel, s string) {
		t.Helper()
		p := filepath.Join(root, rel)
		if err := os.MkdirAll(filepath.Dir(p), 0o755); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(p, []byte(s), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	body := "A=1\nB=2\nC=3\nD=4\nE=5\nF=6\n"
	write("my dir/.env", body)
	write(".env", body)
	write("main.go", "package main\n")
	git("add", "-f", ".")
	git("commit", "-qm", "init")
	write("my dir/.env", body+"TOKEN=SPACE_SECRET_1\n")
	git("mv", ".env", "notes.txt")
	write("notes.txt", body+"TOKEN=RENAME_SECRET_2\n")
	git("add", "notes.txt")
	git("config", "diff.renames", "false")
	write("main.go", "package main\n// edit\n")

	ctx := context.Background()
	g, err := Open(ctx, root)
	if err != nil {
		t.Fatal(err)
	}
	for _, paths := range [][]string{nil, {"my dir/.env", ".env", "notes.txt", "main.go"}, {"notes.txt", "main.go"}} {
		diff, err := g.Diff(ctx, "", paths)
		if err != nil {
			t.Fatal(err)
		}
		for _, s := range []string{"SPACE_SECRET_1", "RENAME_SECRET_2", "A=1"} {
			if strings.Contains(diff, s) {
				t.Fatalf("paths %q: diff leaked %s:\n%s", paths, s, diff)
			}
		}
		if !strings.Contains(diff, "+// edit") {
			t.Fatalf("paths %q: ordinary change missing:\n%s", paths, diff)
		}
	}
}
