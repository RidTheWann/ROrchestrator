package claude

import (
	"context"
	"errors"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/procexec"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/provider/providertest"
)

func TestMain(m *testing.M) {
	providertest.Run()
	os.Exit(m.Run())
}

func setup(t *testing.T, scenario string) (*Adapter, string) {
	t.Helper()
	provider.ResetCache()
	cp, _ := providertest.Install(t)
	rec := filepath.Join(t.TempDir(), "rec.jsonl")
	t.Setenv("FAKE_SCENARIO", scenario)
	t.Setenv("FAKE_RECORD", rec)
	return New(cp), rec
}

func TestDetectAndCapabilities(t *testing.T) {
	a, _ := setup(t, "success")
	inst, err := a.Detect(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	if inst.Version != "2.1.346" {
		t.Fatalf("version %q", inst.Version)
	}
	c := inst.Capabilities
	if !c.StreamJSON || !c.Resume || !c.HasMode("acceptEdits") || !c.HasMode("dontAsk") || !c.Has("--verbose") {
		t.Fatalf("caps %+v", c)
	}
}

func TestNotInstalled(t *testing.T) {
	a := New(filepath.Join(t.TempDir(), "nope"))
	if _, err := a.Detect(context.Background()); !errors.Is(err, provider.ErrNotInstalled) {
		t.Fatalf("err=%v", err)
	}
}

func TestAuthStatus(t *testing.T) {
	a, _ := setup(t, "success")
	st, err := a.AuthStatus(context.Background())
	if err != nil || st.State != provider.AuthOK || st.Method != "oauth_token" {
		t.Fatalf("%+v %v", st, err)
	}
	if strings.Contains(st.Detail+st.Method, "@") {
		t.Fatal("auth status leaked account identity")
	}
	t.Setenv("FAKE_SCENARIO", "logged_out")
	st, _ = a.AuthStatus(context.Background())
	if st.State != provider.AuthMissing {
		t.Fatalf("%+v", st)
	}
	if ParseAuthStatus([]byte("garbage"), 2).State != provider.AuthUnknown {
		t.Fatal("garbage should be unknown")
	}
}

func TestExecuteStreamsAndParses(t *testing.T) {
	a, rec := setup(t, "success")
	ch, err := a.Execute(context.Background(), provider.TaskRequest{Prompt: "do the thing", WorkDir: t.TempDir(), Permission: provider.PermEdit, Timeout: 20 * time.Second})
	if err != nil {
		t.Fatal(err)
	}
	var types []provider.EventType
	res, err := provider.Collect(ch, func(e provider.Event) { types = append(types, e.Type) })
	if err != nil {
		t.Fatal(err)
	}
	if res.SessionID != "11111111-2222-3333-4444-555555555555" || res.Text != "Done: task complete." {
		t.Fatalf("%+v", res)
	}
	u := res.Usage
	if !u.Reported || u.InputTokens != 100 || u.OutputTokens != 50 || u.CacheReadTokens != 1000 || u.CacheWriteTokens != 200 || !u.CostReported {
		t.Fatalf("usage %+v", u)
	}
	want := []provider.EventType{provider.EventInit, provider.EventText, provider.EventToolUse, provider.EventResult}
	if strings.Join(evStr(types), ",") != strings.Join(evStr(want), ",") {
		t.Fatalf("events %v", types)
	}
	r := providertest.ReadRecords(t, rec)
	if len(r) != 1 || r[0].Stdin != "do the thing" {
		t.Fatalf("records %+v", r)
	}
	args := strings.Join(r[0].Args, " ")
	for _, want := range []string{"-p", "--output-format stream-json", "--verbose", "--permission-mode acceptEdits", "--permission-prompts none"} {
		if !strings.Contains(args, want) {
			t.Errorf("args %q missing %q", args, want)
		}
	}
	if strings.Contains(args, "do the thing") {
		t.Error("prompt must be sent on stdin, not argv")
	}
}

func evStr(ts []provider.EventType) []string {
	var s []string
	for _, t := range ts {
		s = append(s, string(t))
	}
	return s
}

func TestResumeAndReadOnly(t *testing.T) {
	a, rec := setup(t, "success")
	ch, err := provider.Resume(context.Background(), a, "abc-123", provider.TaskRequest{Prompt: "review", Permission: provider.PermReadOnly})
	if err != nil {
		t.Fatal(err)
	}
	res, err := provider.Collect(ch, nil)
	if err != nil || res.SessionID != "abc-123" {
		t.Fatalf("%+v %v", res, err)
	}
	args := strings.Join(providertest.ReadRecords(t, rec)[0].Args, " ")
	for _, want := range []string{"--resume abc-123", "--permission-mode dontAsk", "--allowedTools Read,Grep,Glob", "Edit,Write"} {
		if !strings.Contains(args, want) {
			t.Errorf("args %q missing %q", args, want)
		}
	}
}

func TestErrors(t *testing.T) {
	cases := map[string]error{"auth_fail": provider.ErrAuth, "error_result": provider.ErrUnavailable, "garbage": provider.ErrExecution}
	for scen, want := range cases {
		t.Run(scen, func(t *testing.T) {
			a, _ := setup(t, scen)
			ch, err := a.Execute(context.Background(), provider.TaskRequest{Prompt: "x", Timeout: 20 * time.Second})
			if err != nil {
				t.Fatal(err)
			}
			_, err = provider.Collect(ch, nil)
			if !errors.Is(err, want) {
				t.Fatalf("err=%v want %v", err, want)
			}
		})
	}
}

func TestTimeout(t *testing.T) {
	a, _ := setup(t, "slow")
	ch, err := a.Execute(context.Background(), provider.TaskRequest{Prompt: "x", Timeout: 300 * time.Millisecond, KillGrace: 200 * time.Millisecond})
	if err != nil {
		t.Fatal(err)
	}
	start := time.Now()
	if _, err := provider.Collect(ch, nil); err == nil || !strings.Contains(err.Error(), "timed out") {
		t.Fatalf("err=%v", err)
	}
	if time.Since(start) > 10*time.Second {
		t.Fatal("not killed")
	}
}

func TestBuildArgsUnsupported(t *testing.T) {
	caps := ParseCapabilities("Usage: claude -p, --print")
	if _, err := BuildArgs(provider.TaskRequest{}, caps); !errors.Is(err, provider.ErrUnsupported) {
		t.Fatalf("err=%v", err)
	}
	full := ParseCapabilities(providertest.ClaudeHelp)
	args, err := BuildArgs(provider.TaskRequest{Permission: provider.PermFull}, full)
	if err != nil || !strings.Contains(strings.Join(args, " "), "bypassPermissions") || strings.Contains(strings.Join(args, " "), "--permission-prompts") {
		t.Fatalf("%v %v", args, err)
	}
}

func TestParseChoices(t *testing.T) {
	help := "  --permission-mode <mode>  Permission mode (choices: \"acceptEdits\", \"plan\")\n  --other  (default: \"host\")"
	got := ParseCapabilities("-p --output-format stream-json\n" + help).PermissionModes
	if strings.Join(got, ",") != "acceptEdits,plan" {
		t.Fatalf("%v", got)
	}
}

func TestCacheMetricReportingFlags(t *testing.T) {
	p := &Parser{}
	// Cache fields explicitly present (including 0) -> reported=true.
	p.Line([]byte(`{"type":"result","subtype":"success","result":"ok","usage":{"input_tokens":10,"output_tokens":5,"cache_read_input_tokens":0,"cache_creation_input_tokens":50}}`), false)
	if p.result == nil || !p.result.Usage.CacheReadReported || !p.result.Usage.CacheWriteReported || p.result.Usage.CacheWriteTokens != 50 {
		t.Fatalf("expected reported cache fields: %+v", p.result)
	}

	// Cache fields omitted -> reported=false (must never fabricate).
	p2 := &Parser{}
	p2.Line([]byte(`{"type":"result","subtype":"success","result":"ok","usage":{"input_tokens":10,"output_tokens":5}}`), false)
	if p2.result == nil || p2.result.Usage.CacheReadReported || p2.result.Usage.CacheWriteReported {
		t.Fatalf("omitted cache fields must remain unreported: %+v", p2.result.Usage)
	}
}

func TestDocumentedModelsAndSelection(t *testing.T) {
	help := providertest.ClaudeHelp + "\n  --model <model>  Provide an alias for the latest model (e.g. 'sonnet' or 'opus')\n"
	caps := ParseCapabilities(help)
	sel := New("claude").DescribeModelSelection(caps)
	if sel.ModelList || sel.EffortPerModel || !sel.EffortFlag || len(sel.EffortLevels) != 5 {
		t.Fatalf("selection: %+v", sel)
	}
	if strings.Join(sel.DocumentedModels, ",") != "sonnet,opus" || !strings.Contains(sel.Note, "no command that lists models") {
		t.Fatalf("documented models: %+v", sel)
	}
}

func TestBuildArgsInheritedMCPAndPlugins(t *testing.T) {
	caps := ParseCapabilities(providertest.ClaudeHelp)
	req := provider.TaskRequest{MCPConfig: "/p/ro-inherited/mcp.json", PluginDirs: []string{"/plugins/a", "/p/ro-inherited/personal-plugin"}}
	args, err := BuildArgs(req, caps)
	if err != nil {
		t.Fatal(err)
	}
	joined := strings.Join(args, " ")
	want := "-p --mcp-config /p/ro-inherited/mcp.json --plugin-dir /plugins/a --plugin-dir /p/ro-inherited/personal-plugin --output-format stream-json"
	if !strings.HasPrefix(joined, want) {
		t.Fatalf("args %q, want prefix %q", joined, want)
	}
	// --mcp-config is variadic: the next argument must be a flag.
	for i, a := range args {
		if a == "--mcp-config" && (i+2 >= len(args) || !strings.HasPrefix(args[i+2], "--")) {
			t.Fatalf("--mcp-config not followed by a flag: %q", joined)
		}
	}
	args, err = BuildArgs(provider.TaskRequest{}, caps)
	if err != nil || strings.Contains(strings.Join(args, " "), "--mcp-config") || strings.Contains(strings.Join(args, " "), "--plugin-dir") {
		t.Fatalf("%v %v", args, err)
	}
	old := ParseCapabilities(strings.NewReplacer("--mcp-config", "--other-a", "--plugin-dir", "--other-b").Replace(providertest.ClaudeHelp))
	if _, err := BuildArgs(provider.TaskRequest{MCPConfig: "/x"}, old); !errors.Is(err, provider.ErrUnsupported) {
		t.Fatalf("mcp-config without the flag: %v", err)
	}
	if _, err := BuildArgs(provider.TaskRequest{PluginDirs: []string{"/x"}}, old); !errors.Is(err, provider.ErrUnsupported) {
		t.Fatalf("plugin-dir without the flag: %v", err)
	}
}

func TestBuildArgsBrowser(t *testing.T) {
	caps := ParseCapabilities(providertest.ClaudeHelp)
	args, err := BuildArgs(provider.TaskRequest{Browser: true, Permission: provider.PermEdit, AllowedTools: []string{"Skill"}}, caps)
	if err != nil {
		t.Fatal(err)
	}
	joined := strings.Join(args, " ")
	if !strings.Contains(joined, " --chrome ") || !strings.Contains(joined, "--allowedTools Skill,"+BrowserToolRule) {
		t.Fatalf("args %q", joined)
	}
	// Read-only runs never get the browser.
	args, err = BuildArgs(provider.TaskRequest{Browser: true, Permission: provider.PermReadOnly}, caps)
	if err != nil || strings.Contains(strings.Join(args, " "), "chrome") {
		t.Fatalf("read-only: %v %v", args, err)
	}
	old := ParseCapabilities(strings.ReplaceAll(providertest.ClaudeHelp, "--chrome", "--other"))
	if _, err := BuildArgs(provider.TaskRequest{Browser: true}, old); !errors.Is(err, provider.ErrUnsupported) {
		t.Fatalf("browser without --chrome: %v", err)
	}
}

func TestBuildArgsAutoAndUltra(t *testing.T) {
	caps := ParseCapabilities(providertest.ClaudeHelp)
	deny := []string{"Bash(rm -rf:*)", "Bash(curl:*)"}
	args, err := BuildArgs(provider.TaskRequest{Permission: provider.PermAuto, DisallowedTools: deny}, caps)
	joined := strings.Join(args, " ")
	if err != nil || !strings.Contains(joined, "--permission-mode auto") || !strings.Contains(joined, "--permission-prompts none") ||
		!strings.Contains(joined, "--disallowedTools Bash(rm -rf:*),Bash(curl:*)") {
		t.Fatalf("auto: %q %v", joined, err)
	}
	// A Claude Code without auto mode gets acceptEdits.
	old := ParseCapabilities(strings.Replace(providertest.ClaudeHelp, `"auto", `, "", 1))
	args, err = BuildArgs(provider.TaskRequest{Permission: provider.PermAuto}, old)
	if err != nil || !strings.Contains(strings.Join(args, " "), "--permission-mode acceptEdits") {
		t.Fatalf("auto fallback: %v %v", args, err)
	}

	// Bypass keeps the deny rules; ultra drops them.
	args, _ = BuildArgs(provider.TaskRequest{Permission: provider.PermFull, DisallowedTools: deny}, caps)
	if joined := strings.Join(args, " "); !strings.Contains(joined, "bypassPermissions") || !strings.Contains(joined, "--disallowedTools") {
		t.Fatalf("full: %q", joined)
	}
	args, err = BuildArgs(provider.TaskRequest{Permission: provider.PermUltra, DisallowedTools: deny, Browser: true}, caps)
	joined = strings.Join(args, " ")
	if err != nil || !strings.Contains(joined, "--permission-mode bypassPermissions") || strings.Contains(joined, "--disallowedTools") ||
		strings.Contains(joined, "--permission-prompts") || strings.Contains(joined, BrowserToolRule) || !strings.Contains(joined, "--chrome") {
		t.Fatalf("ultra: %q %v", joined, err)
	}
}

func TestStreamingUsageCountedOncePerMessage(t *testing.T) {
	p := &Parser{}
	// One message split over two content-block lines, each repeating the
	// message's usage, then a second message.
	p.Line([]byte(`{"type":"assistant","message":{"id":"msg_1","content":[{"type":"text","text":"a"}],"usage":{"input_tokens":100,"output_tokens":10}}}`), false)
	p.Line([]byte(`{"type":"assistant","message":{"id":"msg_1","content":[{"type":"tool_use","name":"Read","input":{}}],"usage":{"input_tokens":100,"output_tokens":20}}}`), false)
	p.Line([]byte(`{"type":"assistant","message":{"id":"msg_2","content":[{"type":"text","text":"b"}],"usage":{"input_tokens":50,"output_tokens":5}}}`), false)
	ev := p.Finish(procexec.Result{ExitCode: 1}, nil)
	u := ev.Result.Usage
	if u.InputTokens != 150 || u.OutputTokens != 25 {
		t.Fatalf("usage = %+v, want input 150 output 25", u)
	}
}

func TestParseAuthStatusExpiredLogin(t *testing.T) {
	past := time.Now().Add(-time.Hour).UTC().Format(time.RFC3339)
	future := time.Now().Add(time.Hour).UTC().Format(time.RFC3339)
	if st := ParseAuthStatus([]byte(`{"loggedIn":true,"authMethod":"claude.ai","loginExpiresAt":"`+past+`"}`), 0); st.State != provider.AuthExpired {
		t.Fatalf("expired login: %+v", st)
	}
	if st := ParseAuthStatus([]byte(`{"loggedIn":true,"authMethod":"claude.ai","loginExpiresAt":"`+future+`"}`), 0); st.State != provider.AuthOK {
		t.Fatalf("valid login: %+v", st)
	}
	if st := ParseAuthStatus([]byte(`{"loggedIn":true,"authMethod":"claude.ai","loginExpiresAt":null}`), 0); st.State != provider.AuthOK {
		t.Fatalf("no end date: %+v", st)
	}
}

func TestDetectDoesNotCacheFailedHelp(t *testing.T) {
	provider.ResetCache()
	dir := t.TempDir()
	exe := filepath.Join(dir, "claude")
	if err := os.WriteFile(exe, []byte("#!/bin/sh\necho 'Error: something broke' >&2\nexit 1\n"), 0o755); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat("/bin/sh"); err != nil {
		t.Skip("no /bin/sh")
	}
	if _, err := New(exe).Detect(context.Background()); !errors.Is(err, provider.ErrExecution) {
		t.Fatalf("err = %v, want ErrExecution", err)
	}
}
