package repl

import (
	"bytes"
	"context"
	"strings"
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/config"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/provider/providertest"
	"github.com/RidTheWann/ROrchestrator/internal/ui"
)

func TestREPLAccountsQuotaModelEffort(t *testing.T) {
	root, recPath := newTestRepo(t, "success")
	cfg := config.Default()
	cfg.Quality.RunTests, cfg.Quality.RunLint, cfg.Quality.RunBuild = false, false, false
	cfg.Review.CrossReview = "off"
	script := strings.Join([]string{
		"/account",
		"/accounts",
		"/account use nobody",
		"/quota",
		"/usage",
		"/effort",
		"/effort high",
		"/effort bogus",
		"/model manual",
		"/model auto",
		"/routing",
		"/routing effort-auto",
		"/provider claude",
		"Explain how calc.Add works",
		"/effort auto",
		"/routing auto",
		"/quit",
	}, "\n") + "\n"
	var stdout bytes.Buffer
	r := New(context.Background(), Options{Root: root, Cfg: cfg, Stdin: strings.NewReader(script), Stdout: &stdout, Stderr: &stdout, ColorMode: "never"})
	if err := r.Run(context.Background()); err != nil {
		t.Fatal(err)
	}
	out := stdout.String()
	for _, want := range []string{
		"Accounts in this session",
		"native login (no registered account)",
		"single native account",
		"Registered accounts",
		"No accounts registered",
		"GOOGLE ANTIGRAVITY",
		"Multi-Account",
		"NOT SUPPORTED",
		"RORCHESTRATOR USAGE",
		"N/A",
		"Thinking effort set to high for this interactive session.",
		"usage: /effort auto",
		"Model selection is manual",
		"Model is chosen automatically per task",
		"Routing set to EFFORT-AUTO",
		"Router · ",
		"Thinking effort is chosen automatically per task",
	} {
		if !strings.Contains(out, want) {
			t.Errorf("output missing %q", want)
		}
	}
	if strings.Contains(out, "Quota: 0%") {
		t.Error("unknown quota shown as zero")
	}
	// The task ran with the interactive effort override.
	var task []string
	for _, rec := range providertest.ReadRecords(t, recPath) {
		if strings.Contains(strings.Join(rec.Args, " "), "--output-format") {
			task = rec.Args
		}
	}
	if !strings.Contains(strings.Join(task, " "), "--effort high") {
		t.Fatalf("task did not use /effort high: %v", task)
	}
}

func TestStatusLineAndUnknownQuota(t *testing.T) {
	root, _ := newTestRepo(t, "success")
	provider.ResetCache()
	cfg := config.Default()
	var stdout bytes.Buffer
	r := New(context.Background(), Options{Root: root, Cfg: cfg, Stdin: strings.NewReader(""), Stdout: &stdout, ColorMode: "never"})
	line := r.statusLine()
	for _, want := range []string{"AUTO", "claude", "antigravity", "Model auto", "Effort auto", "Routing AUTO", "Quota: N/A"} {
		if !strings.Contains(line, want) {
			t.Errorf("status line %q missing %q", line, want)
		}
	}
	r.effortOverride, r.providerMode = "max", "claude"
	r.modelOverrides["claude"] = "opus"
	line = r.statusLine()
	if !strings.Contains(line, "Model opus") || !strings.Contains(line, "Effort max") || strings.Contains(line, "antigravity") {
		t.Errorf("pinned status line: %q", line)
	}
}

func TestMarkdownRendering(t *testing.T) {
	var buf bytes.Buffer
	p := ui.New(&buf, "never")
	p.SetASCII(true)
	m := &mdRenderer{out: p}
	got := []string{
		m.Line("# Title"),
		m.Line("```diff"),
		m.Line("-old"),
		m.Line("+new"),
		m.Line("```"),
		m.Line("- item with `code`"),
	}
	want := []string{"# Title", "+-- diff", "| -old", "| +new", "+--", "- item with `code`"}
	for i := range want {
		if got[i] != want[i] {
			t.Errorf("monochrome line %d = %q, want %q", i, got[i], want[i])
		}
	}
	// With color the diff markers stay (color is never the only signal).
	c := ui.New(&buf, "always")
	mc := &mdRenderer{out: c}
	mc.Line("```diff")
	if l := mc.Line("+added"); !strings.Contains(l, "+added") || !strings.Contains(l, "\x1b[32m") {
		t.Errorf("colored diff line %q", l)
	}
	if l := mc.Line("```"); !strings.Contains(l, "└─") && !strings.Contains(l, "+--") {
		t.Errorf("fence close %q", l)
	}
}

func TestTaskReporterBuffersLines(t *testing.T) {
	var buf bytes.Buffer
	p := ui.New(&buf, "never")
	tr := NewTaskReporter(p, false, false)
	tr.AgentEvent("claude", provider.Event{Type: provider.EventText, Text: "Hello wo"})
	tr.AgentEvent("claude", provider.Event{Type: provider.EventText, Text: "rld\n```go\nx := 1\n"})
	tr.AgentEvent("claude", provider.Event{Type: provider.EventText, Text: "```\npartial"})
	tr.Flush()
	out := buf.String()
	for _, want := range []string{"claude\n  Hello world\n", "  Hello world\n", "x := 1", "  partial\n"} {
		if !strings.Contains(out, want) {
			t.Errorf("reporter output missing %q:\n%s", want, out)
		}
	}
}

func TestHistorySearchAndSlashMenu(t *testing.T) {
	h := NewHistory(10, "")
	for _, e := range []string{"fix the parser", "add tests", "fix the lexer"} {
		h.Add(e)
	}
	if m, i, ok := h.Search("fix", 0); !ok || m != "fix the lexer" || i != 2 {
		t.Fatalf("newest match: %q %d %v", m, i, ok)
	}
	if m, _, ok := h.Search("fix", 2); !ok || m != "fix the parser" {
		t.Fatalf("older match: %q %v", m, ok)
	}
	if _, _, ok := h.Search("deploy", 0); ok {
		t.Fatal("unexpected match")
	}
	menu := slashMenu("/ac")
	if len(menu) != 2 || !strings.HasPrefix(menu[0], "/account ") || !strings.Contains(menu[1], "/accounts") {
		t.Fatalf("slash menu: %q", menu)
	}
	e := NewEditor(strings.NewReader(""), &bytes.Buffer{}, h, nil)
	e.SetMenu(slashMenu)
	if l := e.menuLines([]rune("/")); len(l) != 7 || !strings.Contains(l[6], "more") {
		t.Fatalf("menu for '/': %d lines %q", len(l), l)
	}
	if l := e.menuLines([]rune("/model auto")); l != nil {
		t.Fatalf("menu shown after the command name: %q", l)
	}
	if l := e.menuLines([]rune("explain /x")); l != nil {
		t.Fatal("menu shown for a non-command prompt")
	}
}
