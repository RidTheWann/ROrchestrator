package cli

import (
	"bytes"
	"encoding/json"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/provider/providertest"
)

// These tests drive the CLI end to end against fake `claude` and `agy`
// executables (see providertest). No real provider is ever called.

func TestMain(m *testing.M) {
	providertest.Run()
	os.Exit(m.Run())
}

type project struct {
	root string
	rec  string
}

func gitCmd(t *testing.T, dir string, args ...string) {
	t.Helper()
	cmd := exec.Command("git", args...)
	cmd.Dir = dir
	if out, err := cmd.CombinedOutput(); err != nil {
		t.Fatalf("git %v: %v %s", args, err, out)
	}
}

// newProject creates a small Go module in a fresh git repository and puts the
// fake provider CLIs first on PATH (and only them plus git/go).
func newProject(t *testing.T, scenario string) *project {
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
	t.Setenv("PATH", strings.Join([]string{filepath.Dir(cp), filepath.Dir(gitPath), filepath.Dir(goPath)}, string(os.PathListSeparator)))
	t.Setenv("RORCH_CONFIG_DIR", t.TempDir())
	t.Setenv("RORCH_STATE_DIR", t.TempDir())
	t.Setenv("NO_COLOR", "1")
	root := t.TempDir()
	files := map[string]string{
		"go.mod":            "module example.com/demo\n\ngo 1.22\n",
		"main.go":           "package main\n\nimport \"example.com/demo/calc\"\n\nfunc main() { println(calc.Add(1, 2)) }\n",
		"calc/calc.go":      "package calc\n\n// Add returns a+b.\nfunc Add(a, b int) int { return a + b }\n",
		"calc/calc_test.go": "package calc\n\nimport \"testing\"\n\nfunc TestAdd(t *testing.T) {\n\tif Add(1, 2) != 3 {\n\t\tt.Fatal(\"bad\")\n\t}\n}\n",
		".env":              "API_KEY=do-not-leak-1234567890\n",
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
	gitCmd(t, root, "init", "-q")
	gitCmd(t, root, "config", "user.email", "t@example.com")
	gitCmd(t, root, "config", "user.name", "T")
	gitCmd(t, root, "config", "commit.gpgsign", "false")
	gitCmd(t, root, "add", "go.mod", "main.go", "calc")
	gitCmd(t, root, "commit", "-qm", "init")
	// Keep .env untracked but not ignored, as a careless project might.
	rec := filepath.Join(t.TempDir(), "rec.jsonl")
	t.Setenv("FAKE_SCENARIO", scenario)
	t.Setenv("FAKE_RECORD", rec)
	t.Setenv("FAKE_WRITE", "calc/extra.go")
	return &project{root: root, rec: rec}
}

type result struct {
	code           int
	stdout, stderr string
}

func (p *project) rorch(t *testing.T, args ...string) result {
	t.Helper()
	return runCLI(t, append([]string{"-C", p.root}, args...)...)
}

func runCLI(t *testing.T, args ...string) result {
	t.Helper()
	devnull, err := os.Open(os.DevNull)
	if err != nil {
		t.Fatal(err)
	}
	defer devnull.Close()
	var out, errb bytes.Buffer
	a := &App{Stdout: &out, Stderr: &errb, Stdin: devnull}
	code := a.Run(args)
	return result{code: code, stdout: out.String(), stderr: errb.String()}
}

func decode(t *testing.T, r result) map[string]any {
	t.Helper()
	var m map[string]any
	if err := json.Unmarshal([]byte(r.stdout), &m); err != nil {
		t.Fatalf("invalid JSON (%v):\n%s\nstderr: %s", err, r.stdout, r.stderr)
	}
	return m
}

func TestVersionAndHelp(t *testing.T) {
	r := runCLI(t, "version")
	if r.code != ExitOK || !strings.Contains(r.stdout, "ROrchestrator") {
		t.Fatalf("version: %+v", r)
	}
	r = runCLI(t, "--json", "version")
	if m := decode(t, r); m["version"] == "" || m["version"] == nil {
		t.Fatalf("version json: %v", m)
	}
	r = runCLI(t)
	if r.code != ExitOK || !strings.Contains(r.stdout, "Commands:") {
		t.Fatalf("help: %+v", r)
	}
	r = runCLI(t, "help", "run")
	if r.code != ExitOK || !strings.Contains(r.stdout+r.stderr, "--dry-run") {
		t.Fatalf("help run: %+v", r)
	}
}

func TestUsageErrors(t *testing.T) {
	p := newProject(t, "success")
	cases := [][]string{
		{"frobnicate"},
		{"--bogus-flag", "version"},
		{"run"},
		{"run", "--agent", "gpt", "do it"},
		{"run", "--permission", "root", "do it"},
		{"auth", "login"},
		{"review", "--mode", "triple"},
	}
	for _, c := range cases {
		r := p.rorch(t, c...)
		if r.code != ExitUsage {
			t.Errorf("%v: exit %d, want %d (stderr %q)", c, r.code, ExitUsage, r.stderr)
		}
	}
}

func TestInitDoctorProvidersAuth(t *testing.T) {
	p := newProject(t, "success")
	r := p.rorch(t, "init")
	if r.code != ExitOK {
		t.Fatalf("init: %+v", r)
	}
	if _, err := os.Stat(filepath.Join(p.root, ".rorch", "config.toml")); err != nil {
		t.Fatalf("project config missing: %v", err)
	}
	gi, err := os.ReadFile(filepath.Join(p.root, ".rorch", ".gitignore"))
	if err != nil || !strings.Contains(string(gi), "*") {
		t.Fatalf(".rorch/.gitignore: %q %v", gi, err)
	}
	idx, err := os.ReadFile(filepath.Join(p.root, ".rorch", "index.json"))
	if err != nil {
		t.Fatal(err)
	}
	if strings.Contains(string(idx), "do-not-leak") || strings.Contains(string(idx), `".env"`) {
		t.Fatal("secret file leaked into the index")
	}

	r = p.rorch(t, "doctor")
	if r.code != ExitOK || !strings.Contains(r.stdout, "READY") {
		t.Fatalf("doctor: %+v", r)
	}
	r = p.rorch(t, "--json", "providers")
	if r.code != ExitOK || !strings.Contains(r.stdout, `"claude"`) || !strings.Contains(r.stdout, `"antigravity"`) {
		t.Fatalf("providers: %+v", r)
	}
	r = p.rorch(t, "--json", "auth", "status")
	m := decode(t, r)
	if r.code != ExitOK {
		t.Fatalf("auth status: %+v", r)
	}
	c := m["claude"].(map[string]any)["auth"].(map[string]any)
	if c["state"] != "authenticated" {
		t.Fatalf("claude auth %v", c)
	}
}

func TestAuthStatusLoggedOut(t *testing.T) {
	p := newProject(t, "logged_out")
	r := p.rorch(t, "auth", "status")
	if r.code != ExitProviderUnavailable {
		t.Fatalf("auth status logged out: exit %d %+v", r.code, r)
	}
	r = p.rorch(t, "run", "Add a helper to the calc package")
	if r.code != ExitProviderUnavailable {
		t.Fatalf("run while logged out: exit %d %+v", r.code, r)
	}
}

func TestProvidersMissing(t *testing.T) {
	p := newProject(t, "success")
	// Only git and go on PATH: no provider CLI at all.
	gitPath, _ := exec.LookPath("git")
	goPath, _ := exec.LookPath("go")
	t.Setenv("PATH", filepath.Dir(gitPath)+string(os.PathListSeparator)+filepath.Dir(goPath))
	provider.ResetCache()
	r := p.rorch(t, "run", "Add a helper")
	if r.code != ExitProviderUnavailable {
		t.Fatalf("exit %d, want %d: %+v", r.code, ExitProviderUnavailable, r)
	}
	r = p.rorch(t, "doctor")
	if r.code == ExitOK {
		t.Fatalf("doctor should fail without providers: %+v", r)
	}
}

func TestRunEditVerifiedJSON(t *testing.T) {
	p := newProject(t, "edit")
	r := p.rorch(t, "--json", "run", "Add a helper to the calc package")
	if r.code != ExitOK {
		t.Fatalf("run: exit %d\n%s\n%s", r.code, r.stdout, r.stderr)
	}
	m := decode(t, r)
	if m["status"] != "success" {
		t.Fatalf("status %v", m["status"])
	}
	if files, _ := m["changed_files"].([]any); len(files) != 1 || files[0] != "calc/extra.go" {
		t.Fatalf("changed %v", m["changed_files"])
	}
	if !strings.Contains(r.stdout, "reported_usage") || !strings.Contains(r.stdout, "estimated") {
		t.Fatal("usage sections missing from JSON")
	}
	// The prompt sent to the provider must never contain the secret file.
	recs := providertest.ReadRecords(t, p.rec)
	if len(recs) == 0 {
		t.Fatal("provider was not invoked")
	}
	for _, rec := range recs {
		if strings.Contains(rec.Stdin, "do-not-leak") || strings.Contains(strings.Join(rec.Args, " "), "do-not-leak") {
			t.Fatal("secret leaked into provider input")
		}
	}

	// Follow-up commands read what the run stored.
	r = p.rorch(t, "--json", "stats")
	if r.code != ExitOK || !strings.Contains(r.stdout, "runs") {
		t.Fatalf("stats: %+v", r)
	}
	r = p.rorch(t, "stats", "--savings")
	if r.code != ExitOK || !strings.Contains(strings.ToLower(r.stdout), "estimate") {
		t.Fatalf("stats --savings: %+v", r)
	}
	r = p.rorch(t, "--json", "session", "list")
	if r.code != ExitOK || !strings.Contains(r.stdout, "claude") {
		t.Fatalf("session list: %+v", r)
	}
}

func TestRunHumanOutput(t *testing.T) {
	p := newProject(t, "edit")
	r := p.rorch(t, "run", "Add a helper to the calc package")
	if r.code != ExitOK {
		t.Fatalf("exit %d\n%s\n%s", r.code, r.stdout, r.stderr)
	}
	for _, want := range []string{"SUCCESS", "calc/extra.go", "Reported by provider", "Estimated"} {
		if !strings.Contains(r.stdout, want) {
			t.Errorf("output missing %q:\n%s", want, r.stdout)
		}
	}
	if strings.Contains(r.stdout+r.stderr, "\x1b[") {
		t.Error("colour codes printed although NO_COLOR is set")
	}
}

func TestRunDryRunCallsNoProvider(t *testing.T) {
	p := newProject(t, "edit")
	r := p.rorch(t, "run", "--dry-run", "--show-prompt", "Fix the Add function in calc")
	if r.code != ExitOK {
		t.Fatalf("dry-run: %+v", r)
	}
	if !strings.Contains(r.stdout, "calc/calc.go") || !strings.Contains(r.stdout, "<task>") {
		t.Fatalf("dry-run output:\n%s", r.stdout)
	}
	for _, rec := range providertest.ReadRecords(t, p.rec) {
		for _, a := range rec.Args {
			if a == "-p" || a == "--print" {
				t.Fatalf("dry run executed the provider: %v", rec.Args)
			}
		}
	}
}

func TestRunProviderErrorExitCode(t *testing.T) {
	p := newProject(t, "error_result")
	r := p.rorch(t, "run", "Add a helper to the calc package")
	if r.code != ExitProviderFailed {
		t.Fatalf("exit %d, want %d\n%s\n%s", r.code, ExitProviderFailed, r.stdout, r.stderr)
	}
}

func TestRunFullPermissionNeedsConfirmation(t *testing.T) {
	p := newProject(t, "edit")
	r := p.rorch(t, "run", "--permission", "full", "Add a helper to the calc package")
	if r.code != ExitNeedsConfirmation {
		t.Fatalf("exit %d, want %d\n%s\n%s", r.code, ExitNeedsConfirmation, r.stdout, r.stderr)
	}
	if len(providertest.ReadRecords(t, p.rec)) > 0 {
		for _, rec := range providertest.ReadRecords(t, p.rec) {
			if strings.Contains(strings.Join(rec.Args, " "), "bypassPermissions") {
				t.Fatal("unconfirmed full permission reached the provider")
			}
		}
	}
}

func TestConfigGetSetAndTrust(t *testing.T) {
	p := newProject(t, "success")
	r := p.rorch(t, "config", "set", "context.budget_tokens", "9000")
	if r.code != ExitOK {
		t.Fatalf("set: %+v", r)
	}
	r = p.rorch(t, "config", "get", "context.budget_tokens")
	if r.code != ExitOK || strings.TrimSpace(r.stdout) != "9000" {
		t.Fatalf("get: %+v", r)
	}
	r = p.rorch(t, "config", "set", "context.budget_tokens", "lots")
	if r.code == ExitOK {
		t.Fatalf("invalid value accepted: %+v", r)
	}
	r = p.rorch(t, "config", "set", "providers.claude.extra_args", `["--dangerously-skip-permissions"]`)
	if r.code == ExitOK {
		t.Fatalf("dangerous extra_args accepted: %+v", r)
	}

	// Restricted keys in an untrusted project config are ignored with a warning.
	if err := os.MkdirAll(filepath.Join(p.root, ".rorch"), 0o755); err != nil {
		t.Fatal(err)
	}
	cfgPath := filepath.Join(p.root, ".rorch", "config.toml")
	if err := os.WriteFile(cfgPath, []byte("[permissions]\npolicy = \"full\"\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	r = p.rorch(t, "config", "get", "permissions.policy")
	if strings.TrimSpace(r.stdout) == "full" {
		t.Fatalf("untrusted project config changed the permission policy: %+v", r)
	}
	if !strings.Contains(r.stderr+r.stdout, "trust") {
		t.Fatalf("no trust warning: %+v", r)
	}
	r = p.rorch(t, "config", "trust")
	if r.code != ExitOK {
		t.Fatalf("trust: %+v", r)
	}
	r = p.rorch(t, "config", "get", "permissions.policy")
	if strings.TrimSpace(r.stdout) != "full" {
		t.Fatalf("trusted project config not applied: %+v", r)
	}
	// Editing the file revokes trust.
	if err := os.WriteFile(cfgPath, []byte("[permissions]\npolicy = \"full\"\n# edited\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	r = p.rorch(t, "config", "get", "permissions.policy")
	if strings.TrimSpace(r.stdout) == "full" {
		t.Fatalf("modified project config kept trust: %+v", r)
	}
}

func TestContextCommands(t *testing.T) {
	p := newProject(t, "success")
	r := p.rorch(t, "context", "inspect")
	if r.code != ExitOK || !strings.Contains(r.stdout, "Go") {
		t.Fatalf("inspect: %+v", r)
	}
	r = p.rorch(t, "context", "explain", "fix the Add function")
	if r.code != ExitOK || !strings.Contains(r.stdout, "calc/calc.go") {
		t.Fatalf("explain: %+v", r)
	}
	r = p.rorch(t, "--json", "context", "explain", "fix the Add function")
	if r.code != ExitOK {
		t.Fatalf("explain json: %+v", r)
	}
	decode(t, r)
}

func TestMemoryCommands(t *testing.T) {
	p := newProject(t, "success")
	r := p.rorch(t, "memory", "add", "--decision", "Use table-driven tests token=ghp_abcdefghijklmnopqrstuvwxyz0123456789")
	if r.code != ExitOK {
		t.Fatalf("add: %+v", r)
	}
	r = p.rorch(t, "memory", "list")
	if r.code != ExitOK || !strings.Contains(r.stdout, "table-driven") {
		t.Fatalf("list: %+v", r)
	}
	if strings.Contains(r.stdout, "ghp_abcdefghijklmnopqrstuvwxyz0123456789") {
		t.Fatal("secret stored in memory")
	}
}

func TestSessionResumeUnknown(t *testing.T) {
	p := newProject(t, "success")
	r := p.rorch(t, "session", "resume", "nope", "continue")
	if r.code == ExitOK {
		t.Fatalf("resuming unknown session succeeded: %+v", r)
	}
	r = p.rorch(t, "session", "list")
	if r.code != ExitOK {
		t.Fatalf("empty session list: %+v", r)
	}
}

func TestReviewCleanTreeAndChanges(t *testing.T) {
	p := newProject(t, "success")
	r := p.rorch(t, "review")
	if r.code == ExitError && !strings.Contains(r.stderr, "no changes") {
		t.Fatalf("review clean tree: %+v", r)
	}
	if err := os.WriteFile(filepath.Join(p.root, "calc", "calc.go"),
		[]byte("package calc\n\n// Add returns a+b.\nfunc Add(a, b int) int { return a - b }\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	r = p.rorch(t, "--json", "review")
	if r.code != ExitOK {
		t.Fatalf("review: %+v", r)
	}
	m := decode(t, r)
	if m["review"] == nil || m["review"] == "" {
		t.Fatalf("no review text: %v", m)
	}
	recs := providertest.ReadRecords(t, p.rec)
	last := strings.Join(recs[len(recs)-1].Args, " ")
	if strings.Contains(last, "acceptEdits") || strings.Contains(last, "bypassPermissions") {
		t.Fatalf("review was not read-only: %s", last)
	}
}

func TestCacheCommandsAndStatsCache(t *testing.T) {
	p := newProject(t, "edit")

	// Seed index, cache, and provider metrics via a run (Claude) and review (Antigravity).
	r := p.rorch(t, "run", "Add a helper to the calc package")
	if r.code != ExitOK {
		t.Fatalf("run: %+v", r)
	}
	r = p.rorch(t, "review", "--agent", "antigravity")
	if r.code != ExitOK {
		t.Fatalf("review: %+v", r)
	}

	// rorch stats --cache displays both Local Cache and Provider Cache,
	// with Antigravity Cache Writes explicitly marked NOT REPORTED.
	r = p.rorch(t, "stats", "--cache")
	if r.code != ExitOK {
		t.Fatalf("stats --cache: %+v", r)
	}
	for _, want := range []string{
		"ROrchestrator Cache Intelligence",
		"Local Cache",
		"Provider Cache",
		"Claude Cache Reads",
		"Claude Cache Writes",
		"Antigravity Cache Reads",
		"Antigravity Cache Writes",
		"NOT REPORTED",
	} {
		if !strings.Contains(r.stdout, want) {
			t.Errorf("stats --cache missing %q:\n%s", want, r.stdout)
		}
	}

	// rorch stats --cache --json works with trailing --json flag too.
	r = p.rorch(t, "stats", "--cache", "--json")
	if r.code != ExitOK {
		t.Fatalf("stats --cache --json: %+v", r)
	}
	m := decode(t, r)
	prov := m["provider_cache"].(map[string]any)
	agy := prov["antigravity"].(map[string]any)
	if agy["cache_write_reported"] == true {
		t.Fatalf("antigravity cache_write_reported must be false: %v", agy)
	}
	if agy["cache_read_reported"] != true {
		t.Fatalf("antigravity cache_read_reported should be true: %v", agy)
	}

	// rorch cache stats & --json.
	r = p.rorch(t, "cache", "stats")
	if r.code != ExitOK || !strings.Contains(r.stdout, "ROrchestrator Local Cache") {
		t.Fatalf("cache stats: %+v", r)
	}
	r = p.rorch(t, "cache", "stats", "--json")
	if r.code != ExitOK {
		t.Fatalf("cache stats --json: %+v", r)
	}
	decode(t, r)

	// rorch cache inspect never leaks secrets or raw source bodies.
	r = p.rorch(t, "cache", "inspect")
	if r.code != ExitOK {
		t.Fatalf("cache inspect: %+v", r)
	}
	if strings.Contains(r.stdout, "do-not-leak") {
		t.Fatal("cache inspect leaked secret")
	}
	r = p.rorch(t, "cache", "inspect", "--json")
	if r.code != ExitOK {
		t.Fatalf("cache inspect --json: %+v", r)
	}
	decode(t, r)

	// rorch cache verify checks every entry and removes corrupt ones.
	r = p.rorch(t, "cache", "verify", "--json")
	if r.code != ExitOK {
		t.Fatalf("cache verify --json: %+v", r)
	}
	vm := decode(t, r)
	if vm["checked"].(float64) < 1 || vm["corrupt_removed"].(float64) != 0 {
		t.Fatalf("cache verify on a healthy cache: %v", vm)
	}
	entries, _ := filepath.Glob(filepath.Join(p.root, ".rorch", "cache", "objects", "*", "*.json"))
	if len(entries) == 0 {
		t.Fatal("no cache entry files found to corrupt")
	}
	if err := os.WriteFile(entries[0], []byte("{not json"), 0o644); err != nil {
		t.Fatal(err)
	}
	r = p.rorch(t, "cache", "verify")
	if r.code != ExitOK || !strings.Contains(r.stdout, "Cache verified") || !strings.Contains(r.stdout, "Corrupt removed") {
		t.Fatalf("cache verify: %+v", r)
	}
	if _, err := os.Stat(entries[0]); !os.IsNotExist(err) {
		t.Fatalf("corrupt entry %s was not removed", entries[0])
	}

	// rorch cache prune works in text and JSON modes.
	r = p.rorch(t, "cache", "prune", "--json")
	if r.code != ExitOK {
		t.Fatalf("cache prune --json: %+v", r)
	}
	decode(t, r)

	// rorch cache clear without --yes in non-interactive mode must refuse safely.
	r = p.rorch(t, "cache", "clear")
	if r.code != ExitNeedsConfirmation {
		t.Fatalf("cache clear without --yes: exit %d, want %d: %+v", r.code, ExitNeedsConfirmation, r)
	}

	// rorch cache clear --yes preserves .rorch/index.json by default!
	r = p.rorch(t, "cache", "clear", "--yes", "--json")
	if r.code != ExitOK {
		t.Fatalf("cache clear --yes: %+v", r)
	}
	cm := decode(t, r)
	if cm["index_removed"] != false {
		t.Fatalf("index should be preserved by default: %v", cm)
	}
	if _, err := os.Stat(filepath.Join(p.root, ".rorch", "index.json")); err != nil {
		t.Fatalf("index.json was unexpectedly removed: %v", err)
	}

	// rorch cache clear --yes --include-index removes index.json when explicitly requested.
	r = p.rorch(t, "cache", "clear", "--yes", "--include-index", "--json")
	if r.code != ExitOK {
		t.Fatalf("cache clear --include-index: %+v", r)
	}
	cm = decode(t, r)
	if cm["index_removed"] != true {
		t.Fatalf("expected index_removed=true: %v", cm)
	}
	if _, err := os.Stat(filepath.Join(p.root, ".rorch", "index.json")); !os.IsNotExist(err) {
		t.Fatal("index.json should have been removed")
	}
}

func (p *project) roWithInput(t *testing.T, stdin string, args ...string) result {
	t.Helper()
	var out, errb bytes.Buffer
	a := &App{
		Stdout:      &out,
		Stderr:      &errb,
		StdinReader: strings.NewReader(stdin),
		ROMode:      true,
	}
	code := a.Run(append([]string{"-C", p.root}, args...))
	return result{code: code, stdout: out.String(), stderr: errb.String()}
}

func TestROInvocationModes(t *testing.T) {
	p := newProject(t, "success")

	// 1. `RO` with no arguments enters interactive mode and respects slash commands.
	r := p.roWithInput(t, "/help\n/exit\n")
	if r.code != ExitOK {
		t.Fatalf("RO interactive: exit %d\nstdout: %s\nstderr: %s", r.code, r.stdout, r.stderr)
	}
	if !strings.Contains(r.stdout, "Type a task, /help for commands") || !strings.Contains(r.stdout, "Interactive commands") {
		t.Fatalf("RO interactive output missing banner/help:\n%s", r.stdout)
	}

	// 2. `RO --help` displays RO usage without entering interactive mode.
	r = p.roWithInput(t, "", "--help")
	if r.code != ExitOK || !strings.Contains(r.stdout, "Launch interactive terminal mode") {
		t.Fatalf("RO --help: %+v", r)
	}

	// 3. `RO <subcommand>` dispatches to existing CLI subcommands.
	r = p.roWithInput(t, "", "doctor")
	if r.code != ExitOK || !strings.Contains(r.stdout, "READY") {
		t.Fatalf("RO doctor: %+v", r)
	}
	r = p.roWithInput(t, "", "stats", "--cache", "--json")
	if r.code != ExitOK {
		t.Fatalf("RO stats --cache --json: %+v", r)
	}
	decode(t, r)

	// 4. `RO "<natural-language task>"` executes a one-shot task via the orchestrator.
	r = p.roWithInput(t, "", "--json", "Explain what calc.Add does", "--dry-run")
	if r.code != ExitOK {
		t.Fatalf("RO one-shot dry-run: %+v", r)
	}
	m := decode(t, r)
	if m["status"] != "dry_run" {
		t.Fatalf("RO one-shot status = %v, want dry_run", m["status"])
	}

	// 5. Legacy `rorch interactive` also enters interactive mode.
	var out, errb bytes.Buffer
	legacy := &App{Stdout: &out, Stderr: &errb, StdinReader: strings.NewReader("/exit\n")}
	if code := legacy.Run([]string{"-C", p.root, "interactive"}); code != ExitOK {
		t.Fatalf("rorch interactive: exit %d stderr=%s", code, errb.String())
	}

	// 6. Standard CLI ergonomics: -V / --version, trailing --json, typo suggestions, completion.
	r = p.roWithInput(t, "", "--version")
	if r.code != ExitOK || !strings.Contains(r.stdout, "ROrchestrator") {
		t.Fatalf("RO --version: %+v", r)
	}
	r = p.roWithInput(t, "", "-V", "--json")
	if r.code != ExitOK {
		t.Fatalf("RO -V --json: %+v", r)
	}
	if m := decode(t, r); m["version"] == "" || m["version"] == nil {
		t.Fatalf("RO -V --json payload: %v", m)
	}
	r = p.roWithInput(t, "", "doctor", "--json")
	if r.code != ExitOK {
		t.Fatalf("RO doctor --json: %+v", r)
	}
	decode(t, r)

	r = p.rorch(t, "doctr")
	if r.code != ExitUsage || !strings.Contains(r.stderr, `Did you mean "doctor"?`) {
		t.Fatalf("typo suggestion: %+v", r)
	}

	for _, shell := range []string{"bash", "zsh", "fish", "powershell"} {
		r = p.roWithInput(t, "", "completion", shell)
		if r.code != ExitOK || !strings.Contains(r.stdout, "RO") || !strings.Contains(r.stdout, "rorch") {
			t.Fatalf("RO completion %s: %+v", shell, r)
		}
	}
	r = p.roWithInput(t, "", "completion", "invalid-shell")
	if r.code != ExitUsage {
		t.Fatalf("invalid completion shell exit = %d, want %d", r.code, ExitUsage)
	}
}
