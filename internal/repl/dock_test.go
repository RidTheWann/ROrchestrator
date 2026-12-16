package repl

import (
	"bytes"
	"strings"
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/ui"
)

func newTestDock() *dock {
	p := ui.New(&bytes.Buffer{}, "never")
	p.SetASCII(false)
	return newDock(p, func() int { return 40 })
}

func TestDockFeedQueuesAndEdits(t *testing.T) {
	d := newTestDock()
	d.feed([]byte("lanjut build"))
	d.feed([]byte{0x7f, 0x7f, 0x7f, 0x7f, 0x7f, 0x7f}) // backspace "build" and the space
	d.feed([]byte("\r"))
	d.feed([]byte("cek QA"))
	d.feed([]byte("\x1b[A")) // arrow: ignored
	queued, draft := d.take()
	if len(queued) != 1 || queued[0] != "lanjut" || draft != "cek QA" {
		t.Fatalf("queued=%q draft=%q", queued, draft)
	}
}

func TestDockFeedPasteKeepsLineBreaks(t *testing.T) {
	d := newTestDock()
	d.feed([]byte("line one\nline two"))
	queued, draft := d.take()
	if len(queued) != 0 || draft != "line one\nline two" {
		t.Fatalf("queued=%q draft=%q", queued, draft)
	}
}

func TestDockFeedEscape(t *testing.T) {
	d := newTestDock()
	// A trailing Esc waits for what may follow; the reader settles it with
	// flushEsc once nothing more arrives.
	if _, stop := d.feed([]byte("abc\x1b")); stop || !d.pendingEsc() {
		t.Fatal("a trailing Esc must be held back")
	}
	if _, stop := d.flushEsc(); stop {
		t.Fatal("Esc with text should only clear it")
	}
	if _, draft := d.take(); draft != "" {
		t.Fatalf("Esc did not clear: %q", draft)
	}
	d.feed([]byte("\x1b"))
	if _, stop := d.flushEsc(); !stop {
		t.Fatal("Esc with nothing typed should stop the task")
	}
	if _, stop := d.feed([]byte("\x1bb")); stop {
		t.Fatal("Alt+B must not stop the task")
	}
}

func TestDockFeedSplitUTF8(t *testing.T) {
	d := newTestDock()
	b := []byte("é")
	d.feed(b[:1])
	d.feed(b[1:])
	if _, draft := d.take(); draft != "é" {
		t.Fatalf("draft = %q", draft)
	}
}

func TestDockDrawAndErase(t *testing.T) {
	d := newTestDock()
	d.setLabel("Gathering context")
	d.feed([]byte("next"))
	d.feed([]byte("\r"))
	d.feed([]byte("more"))
	out := d.draw(90, true)
	for _, want := range []string{"Gathering context…", "Esc or Ctrl+C to stop", "╭", "│ > more", "╰", "queued: next"} {
		if !strings.Contains(out, want) {
			t.Fatalf("dock missing %q:\n%q", want, out)
		}
	}
	for _, l := range strings.Split(out, "\r\n") {
		if visibleLen(l) > 89 {
			t.Fatalf("dock line wider than the terminal: %q", l)
		}
	}
	// Cursor ends on the input row (row 3: blank, activity, top border).
	if d.cursorRow != 3 {
		t.Fatalf("cursorRow = %d, want 3", d.cursorRow)
	}
	for _, l := range strings.Split(d.draw(30, true), "\r\n") {
		if visibleLen(stripCursorMoves(l)) > 29 {
			t.Fatalf("narrow dock line wider than the terminal: %q", l)
		}
	}
	if got := d.erase(); got != "\x1b[3A\r\x1b[J" {
		t.Fatalf("erase = %q", got)
	}
	if got := d.erase(); got != "" {
		t.Fatalf("second erase = %q", got)
	}
}

func TestDockShortTerminalShowsActivityOnly(t *testing.T) {
	p := ui.New(&bytes.Buffer{}, "never")
	d := newDock(p, func() int { return 5 })
	out := d.draw(40, false)
	if strings.Contains(out, "\r\n") || d.cursorRow != 0 {
		t.Fatalf("short terminal dock = %q", out)
	}
}

func TestScreenKeepsDockBelowOutput(t *testing.T) {
	var buf bytes.Buffer
	s := newScreen(&buf)
	s.enable(func() int { return 40 })
	d := newTestDock()
	s.attach(d)
	buf.Reset()
	p := ui.New(s, "never")
	p.Println("  hello")
	out := buf.String()
	erase := strings.Index(out, "\x1b[J")
	hello := strings.Index(out, "  hello\n")
	box := strings.Index(out, "╭")
	if erase < 0 || hello < erase || box < hello {
		t.Fatalf("want erase, output, then dock: %q", out)
	}
	s.detach()
	if !strings.HasSuffix(buf.String(), "\r\x1b[J") {
		t.Fatalf("detach did not erase: %q", buf.String())
	}
}

// stripCursorMoves drops the cursor movement that ends a dock drawing.
func stripCursorMoves(s string) string {
	if i := strings.Index(s, "\x1b["); i >= 0 && strings.ContainsAny(s[i:], "AC") && !strings.Contains(s[i:], "m") {
		return s[:i]
	}
	return s
}

func TestDockShowsFooter(t *testing.T) {
	d := newTestDock()
	d.footer = func() string { return "Tokens saved ≈1.2k" }
	if out := d.draw(90, false); !strings.Contains(out, "  Tokens saved ≈1.2k") {
		t.Fatalf("no footer: %q", out)
	}
}
