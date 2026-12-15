package repl

import (
	"bytes"
	"context"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/gitx"
)

// A file the user had already edited before the turn, but too large to back
// up, must not be reset by /undo: that would discard the user's own edits.
// Before the fix it was "restored" with git checkout HEAD (tracked) or made
// the whole undo fail half-way (untracked).
func TestUndoLeavesLargePreDirtyFilesAlone(t *testing.T) {
	if _, err := exec.LookPath("git"); err != nil {
		t.Skip("git not installed")
	}
	root := t.TempDir()
	git := func(args ...string) {
		t.Helper()
		cmd := exec.Command("git", args...)
		cmd.Dir = root
		if out, err := cmd.CombinedOutput(); err != nil {
			t.Fatalf("git %v: %v %s", args, err, out)
		}
	}
	write := func(rel string, c []byte) {
		t.Helper()
		if err := os.WriteFile(filepath.Join(root, rel), c, 0o644); err != nil {
			t.Fatal(err)
		}
	}
	write("big.rbxlx", []byte("v0"))
	write("small.luau", []byte("v0"))
	git("init", "-q")
	git("config", "user.email", "t@example.com")
	git("config", "user.name", "T")
	git("config", "commit.gpgsign", "false")
	git("add", ".")
	git("commit", "-qm", "init")

	ctx := context.Background()
	g, err := gitx.Open(ctx, root)
	if err != nil {
		t.Fatal(err)
	}
	big := bytes.Repeat([]byte("u"), maxUndoFileBytes+1)
	write("big.rbxlx", big)   // user's own large edit (tracked)
	write("assets.rbxm", big) // user's own large untracked file
	pre := capturePreTurn(ctx, g)

	write("big.rbxlx", append(big, []byte("agent")...)) // the agent touches both
	write("assets.rbxm", append(big, []byte("agent")...))
	write("small.luau", []byte("agent"))
	u := buildTurnUndo(ctx, g, pre, "task", []string{"big.rbxlx", "assets.rbxm", "small.luau"})
	if u == nil {
		t.Fatal("expected an undo for small.luau")
	}
	if got := strings.Join(u.kept, ","); got != "assets.rbxm,big.rbxlx" {
		t.Errorf("kept = %q", got)
	}
	restored, _, err := applyTurnUndo(ctx, g, u)
	if err != nil {
		t.Fatalf("undo failed: %v", err)
	}
	if strings.Join(restored, ",") != "small.luau" {
		t.Errorf("restored = %v", restored)
	}
	if b, _ := os.ReadFile(filepath.Join(root, "small.luau")); string(b) != "v0" {
		t.Errorf("small.luau = %q, want v0", b)
	}
	if b, _ := os.ReadFile(filepath.Join(root, "big.rbxlx")); !bytes.HasPrefix(b, big) {
		t.Error("user's own edits to big.rbxlx were discarded")
	}
	if _, err := os.Stat(filepath.Join(root, "assets.rbxm")); err != nil {
		t.Errorf("assets.rbxm: %v", err)
	}
}
