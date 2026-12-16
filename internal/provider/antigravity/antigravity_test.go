package antigravity

import (
	"context"
	"encoding/json"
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
	_, ap := providertest.Install(t)
	rec := filepath.Join(t.TempDir(), "rec.jsonl")
	t.Setenv("FAKE_SCENARIO", scenario)
	t.Setenv("FAKE_RECORD", rec)
	return New(ap), rec
}

func TestDetect(t *testing.T) {
	a, _ := setup(t, "success")
	inst, err := a.Detect(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	c := inst.Capabilities
	if inst.Version != "1.5.9" || !c.StreamJSON || !c.StreamJSONInput || !c.Resume || !c.HasMode("plan") || !c.HasMode("accept-edits") {
		t.Fatalf("%+v", inst)
	}
}

func TestAuth(t *testing.T) {
	a, _ := setup(t, "success")
	if st, _ := a.AuthStatus(context.Background()); st.State != provider.AuthOK {
		t.Fatalf("%+v", st)
	}
	t.Setenv("FAKE_SCENARIO", "logged_out")
	if st, _ := a.AuthStatus(context.Background()); st.State != provider.AuthMissing {
		t.Fatalf("%+v", st)
	}
	if ParseAuthStatus(7).State != provider.AuthUnknown {
		t.Fatal("unknown exit code")
	}
}

func TestExecute(t *testing.T) {
	a, rec := setup(t, "success")
	ch, err := a.Execute(context.Background(), provider.TaskRequest{Prompt: "review this", Permission: provider.PermReadOnly, Timeout: 20 * time.Second})
	if err != nil {
		t.Fatal(err)
	}
	var text strings.Builder
	var tools []string
	res, err := provider.Collect(ch, func(e provider.Event) {
		if e.Type == provider.EventText {
			text.WriteString(e.Text)
		}
		if e.Type == provider.EventToolUse {
			tools = append(tools, e.Tool+":"+e.Detail)
		}
	})
	if err != nil {
		t.Fatal(err)
	}
	if text.String() != "Reviewed the code.\n" || res.Text != "Reviewed the code.\n" {
		t.Fatalf("text=%q res=%q", text.String(), res.Text)
	}
	if len(tools) != 1 || tools[0] != "view_file:main.go" {
		t.Fatalf("tools %v", tools)
	}
	if res.SessionID != "055a398f-db14-4c5f-abbb-1bf03f8120a7" || res.Usage.InputTokens != 10415 || res.Usage.ThinkingTokens != 616 || res.Usage.CacheReadTokens != 8113 || !res.Usage.Reported {
		t.Fatalf("%+v", res)
	}
	if res.Usage.CostReported {
		t.Fatal("agy does not report cost")
	}
	if len(res.PermissionDenials) != 1 {
		t.Fatalf("denials %v", res.PermissionDenials)
	}
	r := providertest.ReadRecords(t, rec)[0]
	args := strings.Join(r.Args, " ")
	if !strings.Contains(args, "--input-format stream-json --output-format stream-json") || !strings.Contains(args, "--mode plan") {
		t.Fatalf("args %q", args)
	}
	var msg struct {
		Event   string                   `json:"event"`
		Message struct{ Content string } `json:"message"`
	}
	if err := json.Unmarshal([]byte(strings.TrimSpace(r.Stdin)), &msg); err != nil || msg.Event != "user" || msg.Message.Content != "review this" {
		t.Fatalf("stdin %q %v", r.Stdin, err)
	}
}

func TestResume(t *testing.T) {
	a, rec := setup(t, "success")
	ch, _ := provider.Resume(context.Background(), a, "conv-9", provider.TaskRequest{Prompt: "more"})
	res, err := provider.Collect(ch, nil)
	if err != nil || res.SessionID != "conv-9" {
		t.Fatalf("%+v %v", res, err)
	}
	if !strings.Contains(strings.Join(providertest.ReadRecords(t, rec)[0].Args, " "), "--conversation conv-9 ") {
		t.Fatal("missing --conversation")
	}
}

func TestErrors(t *testing.T) {
	for scen, want := range map[string]error{"auth_fail": provider.ErrAuth, "error_result": provider.ErrExecution, "garbage": provider.ErrExecution} {
		t.Run(scen, func(t *testing.T) {
			a, _ := setup(t, scen)
			ch, _ := a.Execute(context.Background(), provider.TaskRequest{Prompt: "x", Timeout: 20 * time.Second})
			if _, err := provider.Collect(ch, nil); !errors.Is(err, want) {
				t.Fatalf("err=%v", err)
			}
		})
	}
}

func TestArgvFallback(t *testing.T) {
	caps := ParseCapabilities("-p, --print\n --output-format text|json|stream-json\n --mode accept-edits|plan")
	inv, err := BuildInvocation(provider.TaskRequest{Prompt: "hi"}, caps)
	if err != nil || inv.Args[0] != "-p" || inv.Args[1] != "hi" || inv.Stdin != nil {
		t.Fatalf("%+v %v", inv, err)
	}
	big := strings.Repeat("x", maxArgPrompt+1)
	if _, err := BuildInvocation(provider.TaskRequest{Prompt: big}, caps); !errors.Is(err, provider.ErrUnsupported) {
		t.Fatal("oversized argv prompt must fail")
	}
}

func TestCacheMetricReportingAndFallback(t *testing.T) {
	// Standard documented result reports cache_read_tokens & thinking_tokens,
	// and never fabricates cache write tokens.
	p := &Parser{}
	p.Line([]byte(`{"event":"result","result":{"conversation_id":"c1","status":"SUCCESS","response":"ok","usage":{"input_tokens":500,"output_tokens":100,"thinking_tokens":40,"cache_read_tokens":300,"total_tokens":600}}}`), false)
	if p.result == nil {
		t.Fatal("missing result")
	}
	u := p.result.Usage
	if !u.Reported || !u.CacheReadReported || u.CacheReadTokens != 300 || !u.ThinkingReported || u.ThinkingTokens != 40 {
		t.Fatalf("unexpected reported usage: %+v", u)
	}
	if u.CacheWriteReported || u.CacheWriteTokens != 0 {
		t.Fatalf("antigravity must not fabricate cache writes: %+v", u)
	}

	// Fallback to accumulated step_update usage when result omits usage.
	p2 := &Parser{}
	p2.Line([]byte(`{"event":"step_update","step_update":{"conversation_id":"c2","step_index":1,"step_type":"agent_response","text_delta":"hi","usage":{"input_tokens":200,"output_tokens":50,"cache_read_tokens":120}}}`), false)
	p2.Line([]byte(`{"event":"result","result":{"conversation_id":"c2","status":"SUCCESS","response":"hi"}}`), false)
	if p2.result == nil || !p2.result.Usage.Reported || !p2.result.Usage.CacheReadReported || p2.result.Usage.CacheReadTokens != 120 || p2.result.Usage.CacheWriteReported {
		t.Fatalf("step_update fallback failed: %+v", p2.result)
	}
}

func TestParseModelsJSONCapabilityFacts(t *testing.T) {
	out := `{"models":[
	 {"id":"m-rich","displayName":"Rich","family":"fam","contextWindow":1048576,"capabilities":{"maxOutputTokens":65536,"supportsVision":true,"supportsTools":false},"efforts":["low","high"],"defaultEffort":"high"},
	 {"id":"m-plain"}]}`
	ms, err := ParseModels([]byte(out))
	if err != nil || len(ms) != 2 {
		t.Fatalf("parse: %+v %v", ms, err)
	}
	r := ms[0].Info()
	if r.Family != "fam" || *r.ContextWindow != 1048576 || *r.MaxOutputTokens != 65536 || !*r.Vision || *r.ToolCalling || r.Reasoning != nil || r.DefaultEffort != "high" {
		t.Fatalf("reported facts: %+v", r)
	}
	p := ms[1].Info()
	if p.ContextWindow != nil || p.Vision != nil || p.ToolCalling != nil || p.Family != "" {
		t.Fatalf("unreported facts must stay nil: %+v", p)
	}
}

func TestDescribeModelSelection(t *testing.T) {
	a := New("agy")
	sel := a.DescribeModelSelection(ParseCapabilities(providertest.AgyHelp))
	if !sel.ModelList || !sel.EffortPerModel || !sel.ModelFlag || sel.Note != "" {
		t.Fatalf("selection: %+v", sel)
	}
	sel = a.DescribeModelSelection(ParseCapabilities("Usage: agy\n  --model <slug>\n"))
	if sel.ModelList || sel.Note == "" {
		t.Fatalf("selection without models command: %+v", sel)
	}
}

func TestPermissionModeArgs(t *testing.T) {
	caps := ParseCapabilities("-p, --print\n --output-format text|json|stream-json\n --mode <accept-edits|auto|plan>\n --dangerously-skip-permissions")
	for perm, want := range map[string]string{
		provider.PermEdit:     "--mode accept-edits",
		provider.PermAuto:     "--mode auto",
		provider.PermReadOnly: "--mode plan",
		provider.PermFull:     "--dangerously-skip-permissions",
		provider.PermUltra:    "--dangerously-skip-permissions",
	} {
		inv, err := BuildInvocation(provider.TaskRequest{Prompt: "hi", Permission: perm}, caps)
		if err != nil || !strings.Contains(strings.Join(inv.Args, " "), want) {
			t.Fatalf("%s: %v %v", perm, inv.Args, err)
		}
	}
	old := ParseCapabilities("-p, --print\n --output-format text|json|stream-json\n --mode accept-edits|plan")
	inv, err := BuildInvocation(provider.TaskRequest{Prompt: "hi", Permission: provider.PermAuto}, old)
	if err != nil || !strings.Contains(strings.Join(inv.Args, " "), "--mode accept-edits") {
		t.Fatalf("auto fallback: %v %v", inv.Args, err)
	}
}

func TestStepUsageCountedOncePerStep(t *testing.T) {
	p := &Parser{}
	p.Line([]byte(`{"event":"step_update","step_update":{"step_index":2,"state":"ACTIVE","step_type":"agent_response","text_delta":"a","usage":{"input_tokens":100,"output_tokens":10}}}`), false)
	p.Line([]byte(`{"event":"step_update","step_update":{"step_index":2,"state":"DONE","step_type":"agent_response","text_delta":"b","usage":{"input_tokens":100,"output_tokens":30}}}`), false)
	p.Line([]byte(`{"event":"step_update","step_update":{"step_index":3,"state":"DONE","step_type":"agent_response","usage":{"input_tokens":40,"output_tokens":4}}}`), false)
	// No result line: the partial result keeps the usage seen so far.
	ev := p.Finish(procexec.Result{ExitCode: 1, Stderr: []byte("boom")}, nil)
	u := ev.Result.Usage
	if !u.Reported || u.InputTokens != 140 || u.OutputTokens != 34 {
		t.Fatalf("partial usage = %+v, want input 140 output 34", u)
	}
}

func TestPromptStartingWithDashIsNotAFlag(t *testing.T) {
	caps := ParseCapabilities("-p, --print\n --output-format text|json|stream-json\n --mode accept-edits|plan")
	inv, err := BuildInvocation(provider.TaskRequest{Prompt: "--dangerously-skip-permissions do it"}, caps)
	if err != nil {
		t.Fatal(err)
	}
	if inv.Args[0] != "-p" || strings.HasPrefix(inv.Args[1], "-") || strings.TrimSpace(inv.Args[1]) != "--dangerously-skip-permissions do it" {
		t.Fatalf("args = %q", inv.Args)
	}
}

func TestUsageSupportFromDetectedCapabilities(t *testing.T) {
	caps := ParseCapabilities("Usage: agy [command]\nCommands: login, logout, models, usage, help\n  -p, --print\n")
	if !caps.UsageCommand {
		t.Fatal("usage command not detected")
	}
	if ok, _ := UsageSupport(provider.Installation{Version: "unknown", Capabilities: caps}, ""); !ok {
		t.Fatal("usage listed in help must count even without the help text and with an unknown version")
	}
}
