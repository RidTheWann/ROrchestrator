package repl

import (
	"bufio"
	"bytes"
	"context"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"testing"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/config"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/provider/providertest"
)

func TestMain(m *testing.M) {
	providertest.Run()
	os.Exit(m.Run())
}

func TestHistoryInMemoryAndNavigation(t *testing.T) {
	h := NewHistory(3, "")
	if h.Persistent() {
		t.Fatal("default history should be in-memory only")
	}
	h.Add("first prompt")
	h.Add("first prompt") // consecutive duplicate ignored
	h.Add("second prompt")
	h.Add("third prompt")
	h.Add("fourth prompt") // trims "first prompt" due to max=3

	if h.Len() != 3 {
		t.Fatalf("len = %d, want 3", h.Len())
	}

	got, ok := h.Prev("draft text")
	if !ok || got != "fourth prompt" {
		t.Fatalf("Prev 1 = %q (%v), want fourth prompt", got, ok)
	}
	got, ok = h.Prev(got)
	if !ok || got != "third prompt" {
		t.Fatalf("Prev 2 = %q (%v), want third prompt", got, ok)
	}
	got, ok = h.Prev(got)
	if !ok || got != "second prompt" {
		t.Fatalf("Prev 3 = %q (%v), want second prompt", got, ok)
	}
	if _, ok := h.Prev(got); ok {
		t.Fatal("expected Prev at oldest entry to return false")
	}

	got, ok = h.Next()
	if !ok || got != "third prompt" {
		t.Fatalf("Next 1 = %q (%v), want third prompt", got, ok)
	}
	got, ok = h.Next()
	if !ok || got != "fourth prompt" {
		t.Fatalf("Next 2 = %q (%v), want fourth prompt", got, ok)
	}
	got, ok = h.Next()
	if !ok || got != "draft text" {
		t.Fatalf("Next 3 should restore draft, got %q (%v)", got, ok)
	}
}

func TestHistoryPersistenceExcludesSecretsAndClears(t *testing.T) {
	histFile := filepath.Join(t.TempDir(), "state", "history")
	h := NewHistory(50, histFile)
	if !h.Persistent() {
		t.Fatal("expected Persistent() == true")
	}

	h.Add("safe prompt line 1\nline 2")
	h.Add("use key sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789")

	data, err := os.ReadFile(histFile)
	if err != nil {
		t.Fatalf("read history file: %v", err)
	}
	if strings.Contains(string(data), "sk-ant-") {
		t.Fatalf("secret leaked into persisted history file: %s", data)
	}
	if !strings.Contains(string(data), `safe prompt line 1\nline 2`) {
		t.Fatalf("expected escaped multiline entry, got %q", string(data))
	}
	if runtime.GOOS != "windows" {
		info, err := os.Stat(histFile)
		if err != nil {
			t.Fatal(err)
		}
		if mode := info.Mode().Perm(); mode != 0o600 {
			t.Fatalf("history file perm = %o, want 600", mode)
		}
	}

	// Reload in a fresh History instance.
	reloaded := NewHistory(50, histFile)
	if reloaded.Len() != 1 {
		t.Fatalf("reloaded len = %d, want 1", reloaded.Len())
	}
	got, ok := reloaded.Prev("")
	if !ok || got != "safe prompt line 1\nline 2" {
		t.Fatalf("reloaded entry = %q, want multiline prompt", got)
	}

	if err := reloaded.Clear(); err != nil {
		t.Fatalf("Clear: %v", err)
	}
	if reloaded.Len() != 0 {
		t.Fatalf("len after Clear = %d, want 0", reloaded.Len())
	}
	if _, err := os.Stat(histFile); !os.IsNotExist(err) {
		t.Fatalf("history file still exists after Clear: %v", err)
	}
}

func TestEditorPlainFallbackAndMultiline(t *testing.T) {
	in := strings.NewReader(strings.Join([]string{
		"simple task",
		"first line \\",
		"second line",
		`"""`,
		"block line A",
		"block line B",
		`"""`,
		`"""inline block"""`,
		"",
	}, "\n"))
	var out bytes.Buffer
	ed := NewEditor(in, &out, NewHistory(10, ""), SlashCommandCompletions)
	if ed.Interactive() {
		t.Fatal("non-TTY reader must not activate raw interactive mode")
	}

	want := []string{
		"simple task",
		"first line \nsecond line",
		"block line A\nblock line B",
		"inline block",
	}
	for i, w := range want {
		got, err := ed.ReadPrompt("/RO > ", "... > ")
		if err != nil {
			t.Fatalf("prompt %d: unexpected err %v", i, err)
		}
		if got != w {
			t.Fatalf("prompt %d: got %q, want %q", i, got, w)
		}
	}
}

func TestSlashCommandCompletionsAndVisibleLen(t *testing.T) {
	matches := SlashCommandCompletions("/pr")
	if len(matches) < 4 {
		t.Fatalf("expected /provider completions, got %v", matches)
	}
	if matches[0] != "/provider" {
		t.Fatalf("first completion = %q, want /provider", matches[0])
	}
	if got := visibleLen("\x1b[36m/RO > \x1b[0m"); got != 6 {
		t.Fatalf("visibleLen(ANSI) = %d, want 6", got)
	}
	if got := visibleLen("héllo"); got != 5 {
		t.Fatalf("visibleLen(unicode) = %d, want 5", got)
	}
}

func newTestRepo(t *testing.T, scenario string) (root, rec string) {
	t.Helper()
	gitPath, err := exec.LookPath("git")
	if err != nil {
		t.Skip("git not installed")
	}
	goPath, err := exec.LookPath("go")
	if err != nil {
		t.Skip("go not installed")
	}
	provider.ResetCache()
	cp, _ := providertest.Install(t)
	dirs := []string{filepath.Dir(cp), filepath.Dir(gitPath), filepath.Dir(goPath)}
	// The `!command` tests need sh, which is not next to git everywhere
	// (on macOS runners git comes from Homebrew, sh from /bin).
	if runtime.GOOS != "windows" {
		if shPath, err := exec.LookPath("sh"); err == nil {
			dirs = append(dirs, filepath.Dir(shPath))
		}
	}
	t.Setenv("PATH", strings.Join(dirs, string(os.PathListSeparator)))
	t.Setenv("RORCH_CONFIG_DIR", t.TempDir())
	t.Setenv("RORCH_STATE_DIR", t.TempDir())
	t.Setenv("NO_COLOR", "1")
	t.Setenv("FAKE_SCENARIO", scenario)
	rec = filepath.Join(t.TempDir(), "rec.jsonl")
	t.Setenv("FAKE_RECORD", rec)

	root = t.TempDir()
	files := map[string]string{
		"go.mod":            "module example.com/repldemo\n\ngo 1.22\n",
		"calc/calc.go":      "package calc\n\nfunc Add(a, b int) int { return a + b }\n",
		"calc/calc_test.go": "package calc\n\nimport \"testing\"\n\nfunc TestAdd(t *testing.T) {\n\tif Add(1, 2) != 3 {\n\t\tt.Fatal(\"bad\")\n\t}\n}\n",
	}
	for p, c := range files {
		full := filepath.Join(root, p)
		if err := os.MkdirAll(filepath.Dir(full), 0o755); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(full, []byte(c), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	for _, args := range [][]string{
		{"init", "-q"},
		{"config", "user.email", "t@example.com"},
		{"config", "user.name", "T"},
		{"config", "commit.gpgsign", "false"},
		{"add", "."},
		{"commit", "-qm", "init"},
	} {
		cmd := exec.Command("git", args...)
		cmd.Dir = root
		if out, err := cmd.CombinedOutput(); err != nil {
			t.Fatalf("git %v: %v %s", args, err, out)
		}
	}
	return root, rec
}

func TestREPLSlashCommandsAndSessionContinuity(t *testing.T) {
	root, recPath := newTestRepo(t, "success")
	cfg := config.Default()
	cfg.Quality.RunTests = false
	cfg.Quality.RunLint = false
	cfg.Quality.RunBuild = false
	cfg.Review.CrossReview = "off"

	doctorCalled := false
	script := strings.Join([]string{
		"/help",
		"/status",
		"/provider",
		"/provider claude",
		"/model sonnet",
		"Explain how calc.Add works",
		"Now suggest a subtraction helper",
		"/session",
		"/session list",
		"/provider antigravity",
		"Explain how calc.Add works from antigravity",
		"/stats",
		"/stats cache",
		"/config",
		"/doctor",
		"/history",
		"/history clear",
		"/new",
		"/boguscmd",
		"/quit",
	}, "\n") + "\n"

	var stdout, stderr bytes.Buffer
	r := New(context.Background(), Options{
		Root:      root,
		Cfg:       cfg,
		Stdin:     strings.NewReader(script),
		Stdout:    &stdout,
		Stderr:    &stderr,
		ColorMode: "never",
		DoctorFunc: func(context.Context) error {
			doctorCalled = true
			return nil
		},
	})

	if err := r.Run(context.Background()); err != nil {
		t.Fatalf("REPL.Run: %v", err)
	}

	out := stdout.String()
	for _, want := range []string{
		"Type a task, /help for commands",
		"Interactive commands",
		"Claude Code",
		"Antigravity",
		"Active provider set to claude.",
		`Set claude model to "sonnet" for this interactive session.`,
		"Local Cache (locally measured):",
		"Provider Cache (reported by native CLIs):",
		"Effective configuration",
		`unknown command "/boguscmd"`,
		"Goodbye.",
	} {
		if !strings.Contains(out, want) {
			t.Errorf("REPL output missing %q\n--- output ---\n%s", want, out)
		}
	}
	if !doctorCalled {
		t.Error("expected /doctor to invoke DoctorFunc")
	}

	// Verify provider invocations:
	// 1) First Claude task: starts fresh session (no --resume), passes --model sonnet.
	// 2) Second Claude task: resumes the Claude provider session via --resume.
	// 3) Antigravity task after /provider antigravity: does NOT reuse Claude's session.
	recs := providertest.ReadRecords(t, recPath)
	var runs []providertest.Record
	for _, rec := range recs {
		args := strings.Join(rec.Args, " ")
		if strings.Contains(args, "--output-format") {
			runs = append(runs, rec)
		}
	}
	if len(runs) != 3 {
		t.Fatalf("expected 3 provider invocations (2 claude + 1 antigravity), got %d (%+v)", len(runs), runs)
	}
	firstArgs := strings.Join(runs[0].Args, " ")
	secondArgs := strings.Join(runs[1].Args, " ")
	thirdArgs := strings.Join(runs[2].Args, " ")

	if !strings.Contains(firstArgs, "--model sonnet") {
		t.Errorf("first claude call missing --model sonnet: %v", runs[0].Args)
	}
	if strings.Contains(firstArgs, "--resume") {
		t.Errorf("first claude call should not pass --resume: %v", runs[0].Args)
	}
	if !strings.Contains(secondArgs, "--resume") {
		t.Errorf("second claude call should resume compatible session via --resume: %v", runs[1].Args)
	}
	if strings.Contains(thirdArgs, "--resume") || strings.Contains(thirdArgs, "claude-sess") {
		t.Errorf("antigravity invocation must never receive claude session ID: %v", runs[2].Args)
	}
}

func TestReadEscapeSeqNonBlocking(t *testing.T) {
	// 1. Multi-byte CSI / SS3 sequences buffered in reader parse immediately.
	r := bufio.NewReader(strings.NewReader("[A[200~OH"))
	if got := readEscapeSeq(r, nil); got != "[A" {
		t.Fatalf("got %q, want [A", got)
	}
	if got := readEscapeSeq(r, nil); got != "[200~" {
		t.Fatalf("got %q, want [200~", got)
	}
	if got := readEscapeSeq(r, nil); got != "OH" {
		t.Fatalf("got %q, want OH", got)
	}

	// 2. Standalone ESC on an open pipe returns "" within timeout without blocking.
	if runtime.GOOS == "windows" {
		return
	}
	pr, pw, err := os.Pipe()
	if err != nil {
		t.Fatal(err)
	}
	defer pr.Close()
	defer pw.Close()

	start := time.Now()
	got := readEscapeSeq(bufio.NewReader(pr), pr)
	elapsed := time.Since(start)
	if got != "" {
		t.Fatalf("standalone ESC got %q, want empty", got)
	}
	if elapsed > 2*time.Second {
		t.Fatalf("standalone ESC blocked too long: %v", elapsed)
	}
}

func TestREPLDiffReviewContextUndoAndCompletion(t *testing.T) {
	root, _ := newTestRepo(t, "edit")
	t.Setenv("FAKE_WRITE", "calc/extra.go")

	// Add an untracked .env secret file that must never appear in @file completions.
	if err := os.WriteFile(filepath.Join(root, ".env"), []byte("API_KEY=secret1234567890\n"), 0o600); err != nil {
		t.Fatal(err)
	}

	cfg := config.Default()
	cfg.Quality.RunTests = false
	cfg.Quality.RunLint = false
	cfg.Quality.RunBuild = false
	cfg.Review.CrossReview = "off"

	updateChecked := false
	script := strings.Join([]string{
		"/context",
		"/context Add",
		"/provider claude",
		"Add a helper to calc",
		"/diff",
		"/review --cross",
		"/undo",
		"/undo",
		"/update",
		"/exit",
	}, "\n") + "\n"

	var stdout, stderr bytes.Buffer
	r := New(context.Background(), Options{
		Root:      root,
		Cfg:       cfg,
		Stdin:     strings.NewReader(script),
		Stdout:    &stdout,
		Stderr:    &stderr,
		ColorMode: "never",
		UpdateCheckFunc: func(context.Context) error {
			updateChecked = true
			return nil
		},
	})

	if err := r.Run(context.Background()); err != nil {
		t.Fatalf("REPL.Run: %v", err)
	}

	out := stdout.String()
	for _, want := range []string{
		"Project context index",
		"Context retrieval preview",
		"Uncommitted changes",
		"calc/extra.go",
		"Reverted last turn",
		"Removed:",
		"Nothing to undo",
		"Goodbye.",
	} {
		if !strings.Contains(out, want) {
			t.Errorf("REPL output missing %q\n--- output ---\n%s", want, out)
		}
	}
	if !updateChecked {
		t.Error("expected /update to invoke UpdateCheckFunc")
	}
	if _, err := os.Stat(filepath.Join(root, "calc", "extra.go")); !os.IsNotExist(err) {
		t.Fatalf("calc/extra.go should have been removed by /undo, err=%v", err)
	}

	// Test @file completion and secret exclusion directly via completer.
	comp := r.newCompleter()
	matches := comp("Fix bug in @calc/")
	if len(matches) < 2 {
		t.Fatalf("expected calc/ @file matches, got %v", matches)
	}
	for _, m := range matches {
		if strings.Contains(m, ".env") {
			t.Fatalf("secret file leaked into @file completion: %v", matches)
		}
	}
	if envMatches := comp("inspect @.en"); len(envMatches) != 0 {
		t.Fatalf("expected 0 matches for @.en secret file, got %v", envMatches)
	}
}

func TestREPLArenaPlanRulesAndCheckpoints(t *testing.T) {
	root, _ := newTestRepo(t, "edit")
	t.Setenv("FAKE_WRITE", "calc/extra.go")

	if err := os.WriteFile(filepath.Join(root, "RO.md"), []byte("Follow Go conventions.\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	for _, args := range [][]string{{"add", "RO.md"}, {"commit", "-qm", "add rules"}} {
		cmd := exec.Command("git", args...)
		cmd.Dir = root
		if out, err := cmd.CombinedOutput(); err != nil {
			t.Fatalf("git %v: %v %s", args, err, out)
		}
	}

	cfg := config.Default()
	cfg.Quality.RunTests = false
	cfg.Quality.RunLint = false
	cfg.Quality.RunBuild = false
	cfg.Review.CrossReview = "off"

	script := strings.Join([]string{
		"/rules",
		"/checkpoint clean-start",
		"/compete Add helper to calc",
		"/apply best",
		"/checkpoint list",
		"/restore clean-start",
		"/plan --critique Add helper to calc",
		"/restore clean-start",
		"/exit",
	}, "\n") + "\n"

	var stdout, stderr bytes.Buffer
	r := New(context.Background(), Options{
		Root:      root,
		Cfg:       cfg,
		Stdin:     strings.NewReader(script),
		Stdout:    &stdout,
		Stderr:    &stderr,
		ColorMode: "never",
	})
	if err := r.Run(context.Background()); err != nil {
		t.Fatalf("REPL.Run: %v", err)
	}

	out := stdout.String()
	for _, want := range []string{
		"Unified project rules",
		"RO.md",
		"Saved checkpoint",
		"clean-start",
		"Plan ready",
		"Independently critiqued by",
		"Dual-Agent Arena Scorecard",
		"Winner:",
		"Applied",
		"Workspace checkpoints",
		"Restored checkpoint",
		"Goodbye.",
	} {
		if !strings.Contains(out, want) {
			t.Errorf("REPL output missing %q\n--- output ---\n%s", want, out)
		}
	}
	// Restoring clean-start should have removed calc/extra.go applied from the Arena.
	if _, err := os.Stat(filepath.Join(root, "calc", "extra.go")); !os.IsNotExist(err) {
		t.Fatalf("calc/extra.go should have been removed by /restore clean-start, err=%v", err)
	}
}
