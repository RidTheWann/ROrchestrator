package provider

import (
	"errors"
	"os"
	"path/filepath"
	"runtime"
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/procexec"
)

func TestHelpOutput(t *testing.T) {
	ok := procexec.Result{ExitCode: 0, Stdout: []byte("Usage: x\n  -p, --print\n  --model <m>\n")}
	if h, err := HelpOutput("x", ok, nil); err != nil || h == "" {
		t.Fatalf("help: %q %v", h, err)
	}
	nonZeroFull := procexec.Result{ExitCode: 1, Stdout: []byte("  -p, --print\n  --model <m>\n  --resume\n")}
	if _, err := HelpOutput("x", nonZeroFull, nil); err != nil {
		t.Fatalf("full help with non-zero exit rejected: %v", err)
	}
	for name, r := range map[string]procexec.Result{
		"empty":         {ExitCode: 0},
		"crash":         {ExitCode: 1, Stderr: []byte("Error: cannot find module 'x'")},
		"unknown flag":  {ExitCode: 2, Stderr: []byte("error: unknown option --help")},
		"empty failure": {ExitCode: 127},
	} {
		if _, err := HelpOutput("x", r, nil); !errors.Is(err, ErrExecution) {
			t.Errorf("%s: err = %v, want ErrExecution", name, err)
		}
	}
	if _, err := HelpOutput("x", procexec.Result{}, errors.New("boom")); err == nil {
		t.Error("run error dropped")
	}
}

func TestCachedDetectSkipsEmptyCapabilities(t *testing.T) {
	ResetCache()
	defer ResetCache()
	old := CacheDir
	CacheDir = t.TempDir()
	defer func() { CacheDir = old }()
	exe := filepath.Join(t.TempDir(), "cli")
	if err := os.WriteFile(exe, []byte("x"), 0o755); err != nil {
		t.Fatal(err)
	}
	calls := 0
	empty := func() (Installation, error) { calls++; return Installation{Path: exe}, nil }
	for i := 0; i < 2; i++ {
		if _, err := CachedDetect("t", exe, empty); err != nil {
			t.Fatal(err)
		}
	}
	if calls != 2 {
		t.Fatalf("empty capabilities were cached: detect ran %d times", calls)
	}
	if m, _ := filepath.Glob(filepath.Join(CacheDir, "caps-*")); len(m) != 0 {
		t.Fatalf("empty capabilities written to disk: %v", m)
	}
	full := func() (Installation, error) {
		calls++
		return Installation{Path: exe, Capabilities: Capabilities{Flags: map[string]bool{"-p": true}}}, nil
	}
	calls = 0
	for i := 0; i < 2; i++ {
		if _, err := CachedDetect("t", exe, full); err != nil {
			t.Fatal(err)
		}
	}
	if calls != 1 {
		t.Fatalf("detect ran %d times, want 1", calls)
	}
}

func TestExeKeyFollowsLinkTarget(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("symlinks need privileges on Windows")
	}
	dir := t.TempDir()
	v1, v2 := filepath.Join(dir, "v1"), filepath.Join(dir, "v2")
	for _, p := range []string{v1, v2} {
		if err := os.WriteFile(p, []byte("same"), 0o755); err != nil {
			t.Fatal(err)
		}
	}
	// Same size and modification time: only the target path differs.
	st, _ := os.Stat(v1)
	if err := os.Chtimes(v2, st.ModTime(), st.ModTime()); err != nil {
		t.Fatal(err)
	}
	link := filepath.Join(dir, "cli")
	if err := os.Symlink(v1, link); err != nil {
		t.Fatal(err)
	}
	k1 := exeKey(link)
	if err := os.Remove(link); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(v2, link); err != nil {
		t.Fatal(err)
	}
	if k2 := exeKey(link); k1 == "" || k1 == k2 {
		t.Fatalf("key did not change with the link target: %q %q", k1, k2)
	}
}
