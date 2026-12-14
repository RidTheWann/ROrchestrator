package checkpoint

import (
	"context"
	"os"
	"os/exec"
	"path/filepath"
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/gitx"
)

func TestCheckpointCreateListAndRestore(t *testing.T) {
	if _, err := exec.LookPath("git"); err != nil {
		t.Skip("git not installed")
	}
	root := t.TempDir()
	runGit := func(args ...string) {
		t.Helper()
		cmd := exec.Command("git", args...)
		cmd.Dir = root
		if out, err := cmd.CombinedOutput(); err != nil {
			t.Fatalf("git %v: %v %s", args, err, out)
		}
	}
	if err := os.WriteFile(filepath.Join(root, "app.go"), []byte("package main\n// v1\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	runGit("init", "-q")
	runGit("config", "user.email", "t@example.com")
	runGit("config", "user.name", "T")
	runGit("config", "commit.gpgsign", "false")
	runGit("add", "app.go")
	runGit("commit", "-qm", "init")

	ctx := context.Background()
	g, err := gitx.Open(ctx, root)
	if err != nil {
		t.Fatal(err)
	}
	st := Open(root)

	// Make a pre-checkpoint edit and create named checkpoint "wip".
	if err := os.WriteFile(filepath.Join(root, "app.go"), []byte("package main\n// v2-wip\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	cp, err := st.Create(ctx, g, "wip")
	if err != nil {
		t.Fatalf("Create: %v", err)
	}

	// Now make experimental edits + a new untracked file.
	if err := os.WriteFile(filepath.Join(root, "app.go"), []byte("package main\n// v3-broken\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(root, "temp_exp.go"), []byte("package main\n"), 0o644); err != nil {
		t.Fatal(err)
	}

	found, err := st.Find("wip")
	if err != nil || found.ID != cp.ID {
		t.Fatalf("Find(wip) = %+v, err=%v", found, err)
	}

	res, err := st.Restore(ctx, g, found)
	if err != nil {
		t.Fatalf("Restore: %v", err)
	}
	if len(res.Removed) != 1 || res.Removed[0] != "temp_exp.go" {
		t.Fatalf("expected temp_exp.go removed, got %+v", res)
	}
	data, err := os.ReadFile(filepath.Join(root, "app.go"))
	if err != nil || string(data) != "package main\n// v2-wip\n" {
		t.Fatalf("app.go not restored to v2-wip: %q err=%v", string(data), err)
	}
	if _, err := os.Stat(filepath.Join(root, "temp_exp.go")); !os.IsNotExist(err) {
		t.Fatalf("temp_exp.go should have been removed")
	}
}
