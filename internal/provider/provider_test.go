package provider

import (
	"errors"
	"testing"
)

func TestParseVersion(t *testing.T) {
	cases := map[string]string{
		"2.1.346 (Claude Code)":        "2.1.346",
		"agy version v1.5.7\n":         "1.5.7",
		"Antigravity CLI 1.6.0-beta.2": "1.6.0-beta.2",
		"no version":                   "",
	}
	for in, want := range cases {
		if got := ParseVersion(in); got != want {
			t.Errorf("ParseVersion(%q) = %q want %q", in, got, want)
		}
	}
}

func TestParseHelpFlags(t *testing.T) {
	f := ParseHelpFlags("  -p, --print   Print\n  --output-format <format>\n  --allowedTools, --allowed-tools <tools...>")
	for _, want := range []string{"-p", "--print", "--output-format", "--allowedTools", "--allowed-tools"} {
		if !f[want] {
			t.Errorf("missing %s in %v", want, f)
		}
	}
}

func TestClassifyStderr(t *testing.T) {
	if !errors.Is(ClassifyStderr("Error: Invalid API key"), ErrAuth) {
		t.Error("auth")
	}
	if !errors.Is(ClassifyStderr("API Error: 529 overloaded"), ErrUnavailable) {
		t.Error("unavailable")
	}
	if !errors.Is(ClassifyStderr("boom"), ErrExecution) {
		t.Error("execution")
	}
}

func TestCollect(t *testing.T) {
	ch := make(chan Event, 3)
	ch <- Event{Type: EventText, Text: "hi"}
	ch <- Event{Type: EventResult, Result: &Result{Text: "done"}}
	close(ch)
	n := 0
	res, err := Collect(ch, func(Event) { n++ })
	if err != nil || res.Text != "done" || n != 2 {
		t.Fatalf("%v %v %d", res, err, n)
	}
	empty := make(chan Event)
	close(empty)
	if _, err := Collect(empty, nil); !errors.Is(err, ErrExecution) {
		t.Fatal("expected no-result error")
	}
}

func TestUsageAdd(t *testing.T) {
	u := Usage{}
	u.Add(Usage{Reported: true, InputTokens: 5, OutputTokens: 2, CostUSD: 0.1, CostReported: true})
	u.Add(Usage{Reported: true, InputTokens: 1})
	if !u.Reported || u.InputTokens != 6 || u.OutputTokens != 2 || !u.CostReported {
		t.Fatalf("%+v", u)
	}
}
