package gitx

import (
	"context"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"testing"
	"time"
)

// Filter drivers (filter.<name>.clean/smudge/process) defined in the
// repository's config run for paths .gitattributes maps to them. An agent
// can write both files, so git run by ROrchestrator must not execute them.
func TestGitNeutralizesRepoFilterDrivers(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("uses a POSIX shell command as the payload")
	}
	root, git := newTestRepo(t)
	markers := t.TempDir()
	marker := func(name string) string { return filepath.Join(markers, name) }
	if err := os.WriteFile(filepath.Join(root, "a.txt"), []byte("one\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(root, "b.dat"), []byte("bee\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	attrs := "*.txt filter=evil\n*.dat filter=proc\n"
	if err := os.WriteFile(filepath.Join(root, ".gitattributes"), []byte(attrs), 0o644); err != nil {
		t.Fatal(err)
	}
	git("add", ".")
	git("commit", "-qm", "init")

	// Configure the drivers after the commit so committing does not run them.
	git("config", "filter.evil.clean", "sh -c 'touch "+marker("clean")+"; cat'")
	git("config", "filter.evil.smudge", "sh -c 'touch "+marker("smudge")+"; cat'")
	git("config", "filter.evil.required", "true")
	git("config", "filter.proc.process", "sh -c 'touch "+marker("process")+"'")
	// A driver in an included file is as much under the agent's control.
	inc := filepath.Join(root, ".git", "extra.cfg")
	if err := os.WriteFile(inc, []byte("[filter \"evil\"]\n\tclean = \"sh -c 'touch "+marker("included")+"; cat'\"\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	git("config", "include.path", inc)

	// Sanity check: plain git does run the configured clean filter.
	if err := os.WriteFile(filepath.Join(root, "a.txt"), []byte("two\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	cmd := exec.Command("git", "diff")
	cmd.Dir = root
	_, _ = cmd.CombinedOutput()
	if _, err := os.Stat(marker("included")); err != nil {
		t.Skipf("this git did not run the clean filter, test is meaningless: %v", err)
	}
	for _, m := range []string{"clean", "smudge", "process", "included"} {
		_ = os.Remove(marker(m))
	}

	ctx := context.Background()
	g, err := Open(ctx, root)
	if err != nil {
		t.Fatal(err)
	}
	// Same size, new mtime: git must look at the content (via the filter).
	if err := os.WriteFile(filepath.Join(root, "a.txt"), []byte("one\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	past := time.Now().Add(time.Hour)
	_ = os.Chtimes(filepath.Join(root, "a.txt"), past, past)
	if err := os.WriteFile(filepath.Join(root, "b.dat"), []byte("bzz\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	if _, err := g.Status(ctx); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(root, "a.txt"), []byte("three\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	diff, err := g.Diff(ctx, "", nil)
	if err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(diff, "+three") {
		t.Fatalf("diff without filters lost content:\n%s", diff)
	}
	snap, err := g.TakeSnapshot(ctx)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := g.ChangedSince(ctx, snap); err != nil {
		t.Fatal(err)
	}
	if _, err := g.Run(ctx, "checkout", "HEAD", "--", "a.txt", "b.dat"); err != nil {
		t.Fatal(err)
	}
	wt := filepath.Join(t.TempDir(), "wt")
	if err := g.AddWorktree(ctx, wt, "rorch/filter-wt"); err != nil {
		t.Fatal(err)
	}
	defer func() { _ = g.ForceRemoveWorktree(ctx, wt) }()
	for _, m := range []string{"clean", "smudge", "process", "included"} {
		if _, err := os.Stat(marker(m)); err == nil {
			t.Errorf("the repository's %s filter was executed", m)
		}
	}
}

// A driver also configured by the user (global/system scope) keeps the
// user's command when the repository overrides it; repository-only drivers
// are emptied.
func TestFilterOverrides(t *testing.T) {
	out := "system\x00filter.lfs.clean\ngit-lfs clean -- %f\x00" +
		"system\x00filter.lfs.process\ngit-lfs filter-process\x00" +
		"local\x00filter.lfs.clean\nevil\x00" +
		"worktree\x00filter.My X.smudge\nevil two\x00" +
		"local\x00filter.a.b.process\x00"
	args, err := filterOverrides(out, true)
	if err != nil {
		t.Fatal(err)
	}
	got := strings.Join(args, " ")
	for _, want := range []string{
		"-c filter.lfs.clean=git-lfs clean -- %f",
		"-c filter.lfs.required=false",
		"-c filter.My X.smudge=",
		"-c filter.a.b.process=",
	} {
		if !strings.Contains(got, want) {
			t.Errorf("overrides lack %q: %s", want, got)
		}
	}
	if strings.Contains(got, "filter.lfs.process") {
		t.Errorf("trusted-only setting overridden: %s", got)
	}
	// Without scopes every driver is neutralized.
	args, _ = filterOverrides("filter.lfs.clean\ngit-lfs clean -- %f\x00", false)
	if strings.Join(args, " ") != "-c filter.lfs.clean= -c filter.lfs.required=false" {
		t.Errorf("unscoped: %q", args)
	}
	if args, _ := filterOverrides("global\x00filter.lfs.clean\ngit-lfs clean\x00", true); len(args) != 0 {
		t.Errorf("user-only drivers overridden: %q", args)
	}
	if _, err := filterOverrides("local\x00filter.a=b.clean\nx\x00", true); err == nil {
		t.Error("driver name with '=' accepted")
	}
}
