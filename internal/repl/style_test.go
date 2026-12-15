package repl

import (
	"bytes"
	"strings"
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/orchestrator"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/ui"
)

func newStyleReporter(t *testing.T, ascii bool) (*TaskReporter, *bytes.Buffer) {
	t.Helper()
	var buf bytes.Buffer
	p := ui.New(&buf, "never")
	p.SetASCII(ascii)
	return NewTaskReporter(p, false, false), &buf
}

func TestReporterResponseHeaderAndTools(t *testing.T) {
	tr, buf := newStyleReporter(t, false)
	tr.Invocation(orchestrator.InvocationInfo{Provider: "claude", Account: "nama-akun-2", Model: "claude-opus-5-5", Effort: "high", Role: "implement"})
	tr.AgentEvent("claude", provider.Event{Type: provider.EventText, Text: "I'll edit it.\n"})
	tr.AgentEvent("claude", provider.Event{Type: provider.EventToolUse, Tool: "Edit", Detail: "calc/calc.go"})
	tr.AgentEvent("claude", provider.Event{Type: provider.EventToolResult, IsError: true, Detail: "boom\nstack"})
	tr.AgentEvent("claude", provider.Event{Type: provider.EventToolResult, Detail: "fine"})
	tr.Flush()
	out := buf.String()
	for _, want := range []string{
		"● claude · nama-akun-2 · claude-opus-5-5 · high\n",
		"  I'll edit it.\n",
		"  ⏺ Edit(calc/calc.go)\n",
		"    ⎿ boom\n",
	} {
		if !strings.Contains(out, want) {
			t.Errorf("missing %q in:\n%s", want, out)
		}
	}
	if strings.Count(out, "● claude") != 1 || strings.Contains(out, "fine") || strings.Contains(out, "stack") {
		t.Errorf("unexpected output:\n%s", out)
	}
	// A new invocation (for example a fix attempt) starts a new response.
	tr.Invocation(orchestrator.InvocationInfo{Provider: "claude"})
	tr.AgentEvent("claude", provider.Event{Type: provider.EventText, Text: "fixed\n"})
	if !strings.HasSuffix(buf.String(), "● claude\n  fixed\n") {
		t.Errorf("second response:\n%s", buf.String())
	}
}

func TestReporterAgyHeaderASCII(t *testing.T) {
	tr, buf := newStyleReporter(t, true)
	tr.AgentEvent("antigravity", provider.Event{Type: provider.EventText, Text: "hi\n"})
	if out := buf.String(); !strings.HasPrefix(out, "# agy\n  hi\n") {
		t.Errorf("agy header:\n%s", out)
	}
}

func TestReporterStagesLiveAndPlain(t *testing.T) {
	tr, buf := newStyleReporter(t, false)
	tr.Stage("Index", "updating project index")
	tr.Stage("Router", "Complex Coding · effort high")
	tr.Stage("Verify", "3 checks")
	tr.Stage("Failover", "claude failed — switching to antigravity")
	out := buf.String()
	for _, want := range []string{"◦ Index · updating project index\n", "◦ Router · Complex Coding · effort high\n", "◦ Verify · 3 checks\n", "! Failover · claude failed"} {
		if !strings.Contains(out, want) {
			t.Errorf("plain stages missing %q:\n%s", want, out)
		}
	}

	// With a live indicator, preparation stages only update its label;
	// milestones still print.
	tr, buf = newStyleReporter(t, false)
	tr.SetLive(true)
	tr.Stage("Index", "updating project index")
	tr.Stage("Context", "retrieving relevant context")
	tr.Stage("Verify", "3 checks")
	out = buf.String()
	if strings.Contains(out, "Index") || strings.Contains(out, "Context") || !strings.Contains(out, "Verify · 3 checks") {
		t.Errorf("live stages:\n%s", out)
	}
	if tr.stage != "Verify" {
		t.Errorf("indicator label %q", tr.stage)
	}
}

func TestReporterTwoProvidersKeepPrefixes(t *testing.T) {
	tr, buf := newStyleReporter(t, false)
	tr.AgentEvent("claude", provider.Event{Type: provider.EventText, Text: "a\n"})
	tr.AgentEvent("antigravity", provider.Event{Type: provider.EventText, Text: "b\n"})
	tr.AgentEvent("claude", provider.Event{Type: provider.EventText, Text: "c\n"})
	out := buf.String()
	for _, want := range []string{"● claude\n  a\n", "◆ agy\n  antigravity b\n", "  claude c\n"} {
		if !strings.Contains(out, want) {
			t.Errorf("missing %q in:\n%s", want, out)
		}
	}
}
