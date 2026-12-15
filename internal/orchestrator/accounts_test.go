package orchestrator

import (
	"context"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/account"
	"github.com/RidTheWann/ROrchestrator/internal/config"
	"github.com/RidTheWann/ROrchestrator/internal/metrics"
	"github.com/RidTheWann/ROrchestrator/internal/provider/providertest"
	"github.com/RidTheWann/ROrchestrator/internal/quota"
	"github.com/RidTheWann/ROrchestrator/internal/session"
)

// addClaudeAccount registers a config-dir Claude account and, when signedIn,
// marks its profile as signed in the way the fake CLI's `auth login` does.
func addClaudeAccount(t *testing.T, eng *Engine, id string, signedIn bool) *account.Account {
	t.Helper()
	if eng.Accounts == nil {
		t.Fatal("account registry not opened")
	}
	a, err := eng.Accounts.Add(account.AddOptions{Provider: "claude", ID: id, PlanLabel: "Max"})
	if err != nil {
		t.Fatal(err)
	}
	if signedIn {
		dir, err := eng.Accounts.ProfileDir(a)
		if err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(filepath.Join(dir, ".fake-login"), []byte("ok"), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	return a
}

func TestRunUsesAccountProfileAndStampsIdentity(t *testing.T) {
	e := setup(t, "success")
	t.Setenv("FAKE_RATE_LIMIT", "1")
	eng := e.engine(t)
	a := addClaudeAccount(t, eng, "claude-max-1", true)

	rep, err := eng.Run(context.Background(), RunOptions{Task: "Explain how Add works in calc.go?"})
	if err != nil {
		t.Fatalf("%v (warnings %v)", err, rep.Warnings)
	}
	if rep.Account != "claude-max-1" {
		t.Fatalf("report account %q", rep.Account)
	}
	recs := providertest.ReadRecords(t, e.rec)
	var task *providertest.Record
	for i := range recs {
		if len(recs[i].Args) > 0 && recs[i].Args[0] != "auth" {
			task = &recs[i]
		}
	}
	if task == nil {
		t.Fatalf("no task invocation recorded: %+v", recs)
	}
	if want, _ := eng.Accounts.ProfileDir(a); task.ConfigDir != want {
		t.Fatalf("CLAUDE_CONFIG_DIR = %q, want %q", task.ConfigDir, want)
	}
	if len(task.CredentialEnv) != 0 {
		t.Fatalf("credential variables leaked into an isolated profile: %v", task.CredentialEnv)
	}
	sessions, _ := session.Open(e.root).List()
	if len(sessions) != 1 || sessions[0].AccountID != "claude-max-1" {
		t.Fatalf("session account not stamped: %+v", sessions)
	}
	ms, _ := metrics.Load(e.root)
	if len(ms) != 1 || ms[0].AccountID != "claude-max-1" {
		t.Fatalf("metrics account not stamped: %+v", ms)
	}
	// The observed rate_limit_event becomes a quota snapshot for this account.
	snaps := eng.Quota.Cached(quota.Target{Provider: "claude", Account: a}).Snapshots
	if len(snaps) == 0 || snaps[0].UsedPct == nil || *snaps[0].UsedPct < 41.9 || *snaps[0].UsedPct > 42.1 {
		t.Fatalf("rate limit not recorded as quota: %+v", snaps)
	}
	if snaps[0].Source != quota.SourceClaudeRateLimit {
		t.Fatalf("source %q", snaps[0].Source)
	}
}

func TestContinueNeverResumesAcrossAccounts(t *testing.T) {
	e := setup(t, "success")
	eng := e.engine(t)
	addClaudeAccount(t, eng, "claude-max-1", true)
	addClaudeAccount(t, eng, "claude-max-2", true)

	if _, err := eng.Run(context.Background(), RunOptions{Task: "Explain how Add works in calc.go?"}); err != nil {
		t.Fatal(err)
	}
	// Same account: continues the conversation.
	if _, err := eng.Run(context.Background(), RunOptions{Task: "Explain how Add in calc.go handles overflow?", Continue: true}); err != nil {
		t.Fatal(err)
	}
	// Different account: a fresh conversation, never --resume of max-1's id.
	rep, err := eng.Run(context.Background(), RunOptions{Task: "Explain how Add in calc.go handles negatives?", Continue: true, Account: "claude-max-2"})
	if err != nil {
		t.Fatal(err)
	}
	if rep.Account != "claude-max-2" {
		t.Fatalf("account %q", rep.Account)
	}
	var tasks []providertest.Record
	for _, r := range providertest.ReadRecords(t, e.rec) {
		if len(r.Args) > 0 && r.Args[0] != "auth" {
			tasks = append(tasks, r)
		}
	}
	if len(tasks) != 3 {
		t.Fatalf("expected 3 task calls, got %d", len(tasks))
	}
	if !strings.Contains(strings.Join(tasks[1].Args, " "), "--resume") {
		t.Fatalf("same-account continue did not resume: %v", tasks[1].Args)
	}
	if strings.Contains(strings.Join(tasks[2].Args, " "), "--resume") {
		t.Fatalf("resumed a conversation across accounts: %v", tasks[2].Args)
	}
	if !strings.HasSuffix(tasks[2].ConfigDir, filepath.Join("claude", "claude-max-2")) {
		t.Fatalf("wrong profile for explicit account: %q", tasks[2].ConfigDir)
	}
}

func TestExplicitSessionFromOtherAccountRefused(t *testing.T) {
	e := setup(t, "success")
	eng := e.engine(t)
	addClaudeAccount(t, eng, "claude-max-1", true)
	addClaudeAccount(t, eng, "claude-max-2", true)
	rep, err := eng.Run(context.Background(), RunOptions{Task: "Explain how Add works in calc.go?"})
	if err != nil {
		t.Fatal(err)
	}
	_, err = eng.Run(context.Background(), RunOptions{Task: "and subtraction?", SessionID: rep.Session, Account: "claude-max-2"})
	if err == nil || !strings.Contains(err.Error(), "claude-max-1") {
		t.Fatalf("expected cross-account resume refusal, got %v", err)
	}
}

func TestLegacySessionBelongsToNativeLogin(t *testing.T) {
	e := setup(t, "success")
	eng := e.engine(t)
	// A v0.7 conversation: no account recorded.
	if _, err := eng.Run(context.Background(), RunOptions{Task: "Explain how Add works in calc.go?"}); err != nil {
		t.Fatal(err)
	}
	sessions, _ := session.Open(e.root).List()
	if len(sessions) != 1 || sessions[0].AccountID != "" {
		t.Fatalf("native run must not stamp an account: %+v", sessions)
	}
	// Registering an isolated profile later must not adopt the legacy
	// conversation: it stays with the native login.
	addClaudeAccount(t, eng, "claude-max-1", true)
	if _, err := eng.Run(context.Background(), RunOptions{Task: "Explain how Add in calc.go handles overflow?", Continue: true}); err != nil {
		t.Fatal(err)
	}
	var tasks []providertest.Record
	for _, r := range providertest.ReadRecords(t, e.rec) {
		if len(r.Args) > 0 && r.Args[0] != "auth" {
			tasks = append(tasks, r)
		}
	}
	if len(tasks) != 2 || strings.Contains(strings.Join(tasks[1].Args, " "), "--resume") {
		t.Fatalf("legacy native session resumed under an isolated profile: %+v", tasks)
	}
	if tasks[0].ConfigDir != "" {
		t.Fatalf("native run received a profile dir: %q", tasks[0].ConfigDir)
	}
}

func TestOrphanedAccountSessionNotReassigned(t *testing.T) {
	e := setup(t, "success")
	eng := e.engine(t)
	addClaudeAccount(t, eng, "claude-max-1", true)
	addClaudeAccount(t, eng, "claude-max-2", true)
	rep, err := eng.Run(context.Background(), RunOptions{Task: "Explain how Add works in calc.go?"})
	if err != nil {
		t.Fatal(err)
	}
	if _, err := eng.Accounts.Remove("claude-max-1", false); err != nil {
		t.Fatal(err)
	}
	_, err = eng.Run(context.Background(), RunOptions{Task: "continue", SessionID: rep.Session})
	if err == nil || !strings.Contains(err.Error(), "orphaned") {
		t.Fatalf("expected orphaned-session error, got %v", err)
	}
}

func TestUnauthenticatedAccountIsNotUsable(t *testing.T) {
	e := setup(t, "success")
	eng := e.engine(t)
	addClaudeAccount(t, eng, "claude-max-1", false)
	rep, err := eng.Run(context.Background(), RunOptions{Task: "Explain how Add works in calc.go?", Account: "claude-max-1"})
	if err == nil {
		t.Fatalf("run with a signed-out profile must fail, got %+v", rep)
	}
	for _, r := range providertest.ReadRecords(t, e.rec) {
		if len(r.Args) > 0 && r.Args[0] != "auth" {
			t.Fatalf("task sent to an unauthenticated profile: %v", r.Args)
		}
	}
}

func TestDetectProvidersReportsAccount(t *testing.T) {
	e := setup(t, "success")
	eng := e.engine(t)
	addClaudeAccount(t, eng, "claude-max-1", true)
	sts := eng.DetectProviders(context.Background(), true)
	var found bool
	for _, s := range sts {
		if s.Name == "claude" {
			found = true
			if s.Account != "claude-max-1" || !s.Availability().Usable() {
				t.Fatalf("claude status %+v", s)
			}
		}
	}
	if !found {
		t.Fatal("claude missing")
	}
}

// recordingReporter keeps Info and Warn messages.
type recordingReporter struct {
	NopReporter
	mu    sync.Mutex
	infos []string
	warns []string
}

func (r *recordingReporter) Info(msg string) {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.infos = append(r.infos, msg)
}

func (r *recordingReporter) Warn(msg string) {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.warns = append(r.warns, msg)
}

// writePersonalClaude creates a personal Claude Code configuration with one
// MCP server, one enabled plugin and one skill.
func writePersonalClaude(t *testing.T) (account.PersonalClaude, string) {
	t.Helper()
	home := t.TempDir()
	p := account.PersonalClaude{ConfigDir: filepath.Join(home, ".claude"), StateFile: filepath.Join(home, ".claude.json")}
	plugin := filepath.Join(p.ConfigDir, "plugins", "cache", "mkt", "tools", "1.0.0")
	files := map[string]string{
		p.StateFile: `{"mcpServers":{"blender":{"command":"uvx","args":["blender-mcp"]}}}`,
		filepath.Join(p.ConfigDir, "plugins", "installed_plugins.json"): `{"version":2,"plugins":{"tools@mkt":[{"scope":"user","installPath":` + strconv.Quote(plugin) + `}]}}`,
		filepath.Join(p.ConfigDir, "settings.json"):                     `{"enabledPlugins":{"tools@mkt":true}}`,
		filepath.Join(plugin, ".claude-plugin", "plugin.json"):          `{"name":"tools"}`,
		filepath.Join(p.ConfigDir, "skills", "hello", "SKILL.md"):       "---\nname: hello\ndescription: hi\n---\nSay hi.\n",
	}
	for path, content := range files {
		os.MkdirAll(filepath.Dir(path), 0o700)
		if err := os.WriteFile(path, []byte(content), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	return p, plugin
}

func taskRecord(t *testing.T, rec string) providertest.Record {
	t.Helper()
	recs := providertest.ReadRecords(t, rec)
	for i := len(recs) - 1; i >= 0; i-- {
		if len(recs[i].Args) > 0 && recs[i].Args[0] != "auth" {
			return recs[i]
		}
	}
	t.Fatalf("no task invocation recorded: %+v", recs)
	return providertest.Record{}
}

func TestIsolatedAccountInheritsPersonalClaudeConfig(t *testing.T) {
	e := setup(t, "edit")
	out := &recordingReporter{}
	eng := e.engine(t)
	eng.Out = out
	personal, plugin := writePersonalClaude(t)
	eng.PersonalClaude = personal
	a := addClaudeAccount(t, eng, "claude-max-1", true)

	rep, err := eng.Run(context.Background(), RunOptions{Task: "Add a helper to the calc package"})
	if err != nil {
		t.Fatalf("%v (warnings %v)", err, rep.Warnings)
	}
	profile, _ := eng.Accounts.ProfileDir(a)
	inherited := filepath.Join(profile, account.InheritDirName)
	args := strings.Join(taskRecord(t, e.rec).Args, " ")
	for _, want := range []string{
		"--mcp-config " + filepath.Join(inherited, "mcp.json"),
		"--plugin-dir " + plugin,
		"--plugin-dir " + filepath.Join(inherited, "personal-plugin"),
	} {
		if !strings.Contains(args, want) {
			t.Errorf("args %q missing %q", args, want)
		}
	}
	if len(out.infos) == 0 || !strings.Contains(strings.Join(out.infos, "\n"), "MCP blender; plugins tools@mkt; 1 skills") {
		t.Errorf("no inheritance notice: %v", out.infos)
	}
	// The user's own MCP server and skills are pre-approved by default.
	if !strings.Contains(args, "mcp__blender") || !strings.Contains(args, ",Skill") {
		t.Errorf("args %q do not pre-approve the personal tools", args)
	}
	if len(out.warns) != 0 {
		t.Errorf("unexpected warnings: %v", out.warns)
	}

	// Without allow_personal_tools the run says how to allow them.
	e.cfg.Permissions.AllowPersonalTools = false
	engOff := e.engine(t)
	engOff.Out, engOff.PersonalClaude = out, personal
	if _, err := engOff.Run(context.Background(), RunOptions{Task: "Add a third helper to the calc package"}); err != nil {
		t.Fatal(err)
	}
	if w := strings.Join(out.warns, "\n"); !strings.Contains(w, `claude_allowed_tools = ["mcp__blender"]`) || !strings.Contains(w, "allow_personal_tools = true") {
		t.Errorf("no approval hint: %v", out.warns)
	}
	if args := strings.Join(taskRecord(t, e.rec).Args, " "); strings.Contains(args, "mcp__blender") {
		t.Errorf("allow_personal_tools off but args %q", args)
	}

	// With the server's tools allowed there is no hint; with inheritance
	// turned off nothing is passed.
	out.warns = nil
	e.cfg.Permissions.ClaudeAllowedTools = []string{"mcp__blender"}
	e.cfg.Accounts.Inherit = config.AccountInherit{}
	eng2 := e.engine(t)
	eng2.Out, eng2.PersonalClaude = out, personal
	if _, err := eng2.Run(context.Background(), RunOptions{Task: "Add another helper to the calc package"}); err != nil {
		t.Fatal(err)
	}
	args = strings.Join(taskRecord(t, e.rec).Args, " ")
	if strings.Contains(args, "--mcp-config") || strings.Contains(args, "--plugin-dir") {
		t.Fatalf("inheritance turned off but args %q", args)
	}
	if len(out.warns) != 0 {
		t.Fatalf("unexpected warnings %v", out.warns)
	}
}

func TestReadOnlyRunInheritsNoMCPServers(t *testing.T) {
	e := setup(t, "success")
	eng := e.engine(t)
	personal, _ := writePersonalClaude(t)
	eng.PersonalClaude = personal
	addClaudeAccount(t, eng, "claude-max-1", true)
	if _, err := eng.Run(context.Background(), RunOptions{Task: "Explain how Add works in calc.go?"}); err != nil {
		t.Fatal(err)
	}
	args := strings.Join(taskRecord(t, e.rec).Args, " ")
	if strings.Contains(args, "--mcp-config") || !strings.Contains(args, "--plugin-dir") {
		t.Fatalf("read-only run args %q", args)
	}
}

func TestNativeAccountInheritsNothing(t *testing.T) {
	e := setup(t, "edit")
	eng := e.engine(t)
	personal, _ := writePersonalClaude(t)
	eng.PersonalClaude = personal
	if _, err := eng.Accounts.Add(account.AddOptions{Provider: "claude", ID: "claude-native", Native: true}); err != nil {
		t.Fatal(err)
	}
	if _, err := eng.Run(context.Background(), RunOptions{Task: "Add a helper to the calc package"}); err != nil {
		t.Fatal(err)
	}
	args := strings.Join(taskRecord(t, e.rec).Args, " ")
	if strings.Contains(args, "--mcp-config") || strings.Contains(args, "--plugin-dir") {
		t.Fatalf("native login already has the personal config, args %q", args)
	}
}

func TestBrowserTurnsOnClaudeInChrome(t *testing.T) {
	e := setup(t, "edit")
	e.cfg.Computer.Browser = true
	out := &recordingReporter{}
	eng := e.engine(t)
	eng.Out = out
	if _, err := eng.Run(context.Background(), RunOptions{Task: "Add a helper to the calc package"}); err != nil {
		t.Fatal(err)
	}
	args := strings.Join(taskRecord(t, e.rec).Args, " ")
	if !strings.Contains(args, "--chrome") || !strings.Contains(args, "mcp__claude-in-chrome") {
		t.Fatalf("args %q", args)
	}
	if !strings.Contains(strings.Join(out.infos, "\n"), "Claude in Chrome is on") {
		t.Fatalf("no notice: %v", out.infos)
	}
}
