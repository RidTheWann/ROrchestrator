package gitx

import (
	"context"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"testing"
)

// Repository-local git config is writable by an agent with edit access, so
// git run by ROrchestrator must not execute commands configured there.
func TestGitIgnoresRepoConfiguredCommands(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("uses a POSIX shell command as the payload")
	}
	if _, err := exec.LookPath("git"); err != nil {
		t.Skip("git not installed")
	}
	root := t.TempDir()
	marker := filepath.Join(t.TempDir(), "ran")
	git := func(args ...string) {
		t.Helper()
		cmd := exec.Command("git", args...)
		cmd.Dir = root
		if out, err := cmd.CombinedOutput(); err != nil {
			t.Fatalf("git %v: %v %s", args, err, out)
		}
	}
	git("init", "-q")
	git("config", "user.email", "t@example.com")
	git("config", "user.name", "T")
	git("config", "commit.gpgsign", "false")
	if err := os.WriteFile(filepath.Join(root, "a.txt"), []byte("one\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(root, ".gitattributes"), []byte("*.txt diff=evil\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	git("add", ".")
	git("commit", "-qm", "init")

	payload := "touch " + marker + "; false #"
	git("config", "core.fsmonitor", payload)
	git("config", "diff.evil.textconv", "sh -c 'touch "+marker+"; cat \"$1\"' --")
	hooks := filepath.Join(root, ".git", "hooks")
	if err := os.WriteFile(filepath.Join(hooks, "post-checkout"), []byte("#!/bin/sh\ntouch "+marker+"\n"), 0o755); err != nil {
		t.Fatal(err)
	}

	ctx := context.Background()
	g, err := Open(ctx, root)
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(root, "a.txt"), []byte("two\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	if _, err := g.Status(ctx); err != nil {
		t.Fatal(err)
	}
	if _, err := g.Diff(ctx, "", []string{"a.txt"}); err != nil {
		t.Fatal(err)
	}
	wt := filepath.Join(t.TempDir(), "wt")
	if err := g.AddWorktree(ctx, wt, "rorch/test-wt"); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(marker); err == nil {
		t.Fatal("a command from the repository's git config or hooks was executed")
	}
}
