package ui

import (
	"bytes"
	"strings"
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/provider"
)

func TestPlainOutput(t *testing.T) {
	var b bytes.Buffer
	p := New(&b, "auto")
	p.Stage("Execute", "claude")
	p.AgentEvent("claude", provider.Event{Type: provider.EventText, Text: "Hello "})
	p.AgentEvent("claude", provider.Event{Type: provider.EventText, Text: "world"})
	p.AgentEvent("claude", provider.Event{Type: provider.EventToolUse, Tool: "Edit", Detail: "a.go"})
	p.Warn("careful")
	p.Rows([][]string{{"Claude Code", p.Badge("CONNECTED")}})
	out := b.String()
	if strings.Contains(out, "\x1b[") {
		t.Fatal("colour codes written to a non-terminal")
	}
	for _, want := range []string{"> Execute: claude", "  Hello world\n", "↳ Edit a.go", "! careful", "Claude Code  CONNECTED"} {
		if !strings.Contains(out, want) {
			t.Errorf("missing %q in %q", want, out)
		}
	}
	var c bytes.Buffer
	if !strings.Contains(New(&c, "always").Badge("OK"), "\x1b[32m") {
		t.Fatal("always mode should colour")
	}
}

func TestNum(t *testing.T) {
	for in, want := range map[int64]string{0: "0", 999: "999", 1000: "1,000", 1234567: "1,234,567", -4200: "-4,200"} {
		if Num(in) != want {
			t.Errorf("Num(%d)=%s", in, Num(in))
		}
	}
}
