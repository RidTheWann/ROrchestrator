package quality

import (
	"context"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/config"
	"github.com/RidTheWann/ROrchestrator/internal/security"
)

func write(t *testing.T, root, rel, content string) {
	t.Helper()
	p := filepath.Join(root, rel)
	os.MkdirAll(filepath.Dir(p), 0o755)
	os.WriteFile(p, []byte(content), 0o644)
}

func TestDetectGoTargeted(t *testing.T) {
	root := t.TempDir()
	write(t, root, "go.mod", "module x\n\ngo 1.22\n")
	write(t, root, "a/a.go", "package a\n")
	q := config.Default().Quality
	checks := Detect(root, q, []string{"a/a.go", "README.md"})
	var names []string
	for _, c := range checks {
		names = append(names, c.String())
	}
	got := strings.Join(names, " | ")
	for _, want := range []string{"go build ./...", "go vet ./a", "go test ./a", "gofmt -l a/a.go"} {
		if !strings.Contains(got, want) {
			t.Errorf("%q missing %q", got, want)
		}
	}
	if len(Detect(root, q, []string{"README.md"})) != 0 {
		t.Error("docs-only change should not trigger Go checks")
	}
	if c := Detect(root, q, nil); !strings.Contains(c[len(c)-1].String(), "./...") {
		t.Error("nil changed set should run everything")
	}
	q.Commands.Test = [][]string{{"make", "check"}}
	q.RunLint = false
	checks = Detect(root, q, []string{"a/a.go"})
	if checks[len(checks)-1].String() != "make check" {
		t.Errorf("override ignored: %v", checks)
	}
	for _, c := range checks {
		if c.Kind == KindLint {
			t.Error("lint disabled but present")
		}
	}
}

func TestDetectNodeWithoutModules(t *testing.T) {
	root := t.TempDir()
	write(t, root, "package.json", `{"scripts":{"test":"jest","build":"tsc"}}`)
	checks := Detect(root, config.Default().Quality, nil)
	if len(checks) != 2 || checks[0].SkipReason == "" {
		t.Fatalf("%+v", checks)
	}
}

func TestRunRealGo(t *testing.T) {
	if _, err := exec.LookPath("go"); err != nil {
		t.Skip("go missing")
	}
	root := t.TempDir()
	write(t, root, "go.mod", "module x\n\ngo 1.22\n")
	write(t, root, "a/a.go", "package a\n\nfunc F() int { return \"s\" }\n")
	write(t, root, "b/b.go", "package b\n\nfunc G() int { return 1 }\n")
	logs := t.TempDir()
	checks := Detect(root, config.Default().Quality, []string{"a/a.go"})
	rep := Run(context.Background(), checks, RunOptions{Dir: root, Timeout: 2 * time.Minute, LogDir: logs,
		KnownFiles: map[string]bool{"a/a.go": true, "b/b.go": true}})
	if rep.Passed() || rep.Failed == 0 {
		t.Fatalf("expected failure: %+v", rep)
	}
	if len(rep.FailingPaths) == 0 || rep.FailingPaths[0] != "a/a.go" {
		t.Fatalf("failing paths %v", rep.FailingPaths)
	}
	fc := rep.FailureContext()
	if !strings.Contains(fc, "a.go:3") || !strings.Contains(fc, "go build") {
		t.Fatalf("failure context:\n%s", fc)
	}
	if rep.Results[0].LogPath == "" {
		t.Fatal("log not saved")
	}
	// Fix it and verify passing.
	write(t, root, "a/a.go", "package a\n\nfunc F() int { return 1 }\n")
	rep = Run(context.Background(), Detect(root, config.Default().Quality, []string{"a/a.go"}), RunOptions{Dir: root, Timeout: 2 * time.Minute})
	if !rep.Passed() {
		t.Fatalf("expected pass: %s", rep.FailureContext())
	}
	// gofmt failure.
	write(t, root, "a/a.go", "package a\n\nfunc F() int {   return 1 }\n")
	rep = Run(context.Background(), []Check{{Kind: KindLint, Name: "gofmt", Argv: []string{"gofmt", "-l", "a/a.go"}, FailOnOutput: true}}, RunOptions{Dir: root, Timeout: time.Minute})
	if rep.Passed() || rep.FailingPaths[0] != "a/a.go" {
		t.Fatalf("gofmt: %+v", rep)
	}
}

func TestRunSkipsAndPolicy(t *testing.T) {
	rep := Run(context.Background(), []Check{
		{Kind: KindTest, Name: "x", Argv: []string{"definitely-not-a-binary-xyz"}},
		{Kind: KindTest, Name: "y", Argv: []string{"rm", "-rf", "/"}},
		{Kind: KindTest, Name: "z", Argv: []string{"go"}, SkipReason: "nope"},
	}, RunOptions{Policy: security.CommandPolicy{}})
	if rep.Ran != 0 || rep.Skipped != 3 || rep.Passed() {
		t.Fatalf("%+v", rep)
	}
	if !strings.Contains(rep.Results[1].Detail, "policy") {
		t.Fatal("policy not applied")
	}
}

func TestDetectEcosystemFilters(t *testing.T) {
	root := t.TempDir()
	write(t, root, "go.mod", "module x\n\ngo 1.22\n")
	write(t, root, "a/a.go", "package a\n")
	write(t, root, "package.json", `{"scripts":{"test":"jest"}}`)
	write(t, root, "Cargo.toml", "[package]\nname = \"x\"\n")
	q := config.Default().Quality
	for _, c := range Detect(root, q, []string{"a/a.go"}) {
		if strings.HasPrefix(c.Name, "cargo") || strings.Contains(c.Name, "run test") {
			t.Errorf("Go-only change ran %q", c.Name)
		}
	}
	var names []string
	for _, c := range Detect(root, q, []string{"web/app.ts", "src/lib.rs"}) {
		names = append(names, c.Name)
	}
	got := "," + strings.Join(names, ",") + ","
	if !strings.Contains(got, ",npm run test,") || !strings.Contains(got, ",cargo test,") || strings.Contains(got, ",go test,") {
		t.Errorf("checks for ts+rs change: %s", got)
	}
}

func TestDetectNodeBunTextLockfile(t *testing.T) {
	root := t.TempDir()
	write(t, root, "package.json", `{"scripts":{"test":"bun test"}}`)
	write(t, root, "bun.lock", "{}")
	checks := Detect(root, config.Default().Quality, nil)
	if len(checks) != 1 || checks[0].Name != "bun run test" {
		t.Fatalf("%+v", checks)
	}
}

func TestDetectGoDeletedPackageDir(t *testing.T) {
	root := t.TempDir()
	write(t, root, "go.mod", "module x\n\ngo 1.22\n")
	write(t, root, "a/a.go", "package a\n")
	var got []string
	for _, c := range Detect(root, config.Default().Quality, []string{"gone/gone.go", "a/a.go"}) {
		got = append(got, c.String())
	}
	s := strings.Join(got, " | ")
	if strings.Contains(s, "./gone") || !strings.Contains(s, "go vet ./...") || !strings.Contains(s, "go test ./...") {
		t.Fatalf("deleted package dir: %s", s)
	}
}

func TestSuffixMatchesAmbiguousMain(t *testing.T) {
	known := map[string]bool{"cmd/a/main.go": true, "cmd/b/main.go": true, "store/db.go": true}
	if m := suffixMatches(known, "db.go", Check{Argv: []string{"go", "test", "./..."}}); len(m) != 1 || m[0] != "store/db.go" {
		t.Errorf("unique suffix: %v", m)
	}
	if m := suffixMatches(known, "main.go", Check{Argv: []string{"go", "test", "./..."}}); len(m) != 0 {
		t.Errorf("ambiguous main.go matched %v", m)
	}
	if m := suffixMatches(known, "main.go", Check{Argv: []string{"go", "test", "./cmd/b"}}); len(m) != 1 || m[0] != "cmd/b/main.go" {
		t.Errorf("targeted package: %v", m)
	}
}

func TestFileArgDash(t *testing.T) {
	root := t.TempDir()
	write(t, root, "go.mod", "module x\n\ngo 1.22\n")
	write(t, root, "-x.go", "package x\n")
	c := find(t, Detect(root, config.Default().Quality, []string{"-x.go"}), "gofmt")
	if c.Argv[len(c.Argv)-1] != "./-x.go" {
		t.Fatalf("%+v", c)
	}
}
