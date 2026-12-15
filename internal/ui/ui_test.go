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

func TestProviderMark(t *testing.T) {
	var b bytes.Buffer
	c := New(&b, "always")
	c.SetASCII(false)
	if m := c.ProviderMark("claude"); !strings.Contains(m, "38;5;208") || !strings.Contains(m, "●") {
		t.Errorf("claude mark %q", m)
	}
	if m := c.ProviderMark("antigravity"); !strings.Contains(m, "38;5;75") || !strings.Contains(m, "◆") {
		t.Errorf("agy mark %q", m)
	}
	plain := New(&b, "never")
	plain.SetASCII(false)
	if m := plain.ProviderMark("claude"); m != "●" {
		t.Errorf("plain claude mark %q", m)
	}
	plain.SetASCII(true)
	if m, a := plain.ProviderMark("claude"), plain.ProviderMark("antigravity"); m != "*" || a != "#" {
		t.Errorf("ascii marks %q %q", m, a)
	}
}

func TestToolMarkAvoidsEmojiOnWindows(t *testing.T) {
	if got := toolMark("windows"); got != "●" {
		t.Fatalf("windows tool mark = %q, want ●", got)
	}
	if got := toolMark("linux"); got != "⏺" {
		t.Fatalf("linux tool mark = %q, want ⏺", got)
	}
}
