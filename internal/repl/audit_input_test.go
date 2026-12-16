package repl

import (
	"bufio"
	"bytes"
	"os"
	"runtime"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/ui"
)

// An arrow key whose bytes arrive in two reads must not be taken for a lone
// Esc: in the dock that would stop the running task.
func TestDockSplitEscapeSequenceDoesNotStop(t *testing.T) {
	for _, split := range [][2]string{{"\x1b", "[A"}, {"\x1b[", "A"}, {"\x1b[1;5", "C"}, {"\x1bO", "B"}} {
		d := newTestDock()
		if _, stop := d.feed([]byte(split[0])); stop {
			t.Fatalf("%q: stopped on the first part", split)
		}
		if !d.pendingEsc() {
			t.Fatalf("%q: first part not held back", split)
		}
		if _, stop := d.feed([]byte(split[1])); stop {
			t.Fatalf("%q: stopped on the second part", split)
		}
		if d.pendingEsc() {
			t.Fatalf("%q: still pending after the whole sequence", split)
		}
		if _, stop := d.flushEsc(); stop {
			t.Fatalf("%q: flush stopped the task", split)
		}
		if _, draft := d.take(); draft != "" {
			t.Fatalf("%q: sequence bytes typed as text: %q", split, draft)
		}
	}
	// An unfinished sequence that never completes is dropped, not a stop.
	d := newTestDock()
	d.feed([]byte("\x1b["))
	if _, stop := d.flushEsc(); stop {
		t.Fatal("an unfinished sequence must not stop the task")
	}
}

func TestDockPasteCRLFIsOneLineBreak(t *testing.T) {
	d := newTestDock()
	d.feed([]byte("one\r\ntwo\r\nthree"))
	queued, draft := d.take()
	if len(queued) != 0 || draft != "one\ntwo\nthree" {
		t.Fatalf("queued=%q draft=%q", queued, draft)
	}
	d.feed([]byte("solo\r\n"))
	if queued, _ := d.take(); len(queued) != 1 || queued[0] != "solo" {
		t.Fatalf("CRLF Enter: queued=%q", queued)
	}
}

// After the terminal gets narrower, lines of the last drawing wrap into more
// rows; erase must climb over all of them (no ghost box left behind).
func TestDockEraseAfterResize(t *testing.T) {
	d := newTestDock()
	d.feed([]byte("next"))
	_ = d.draw(60, false) // lines are up to 59 columns wide
	if got := d.eraseAt(60); got != "\x1b[2A\r\x1b[J" {
		t.Fatalf("same width erase = %q", got)
	}
	_ = d.draw(60, false)
	// At 30 columns each 59-column line above the cursor takes 2 rows.
	up := d.drawn.rowsUp(30)
	if up <= d.cursorRow {
		t.Fatalf("rowsUp(30) = %d, want more than %d", up, d.cursorRow)
	}
	if got := d.eraseAt(30); !strings.HasPrefix(got, "\x1b[") || !strings.Contains(got, "A\r\x1b[J") {
		t.Fatalf("narrow erase = %q", got)
	}
}

func TestDrawingRowsUp(t *testing.T) {
	dr := drawing{above: []int{79, 79, 10}, curCol: 5}
	if got := dr.rowsUp(80); got != 3 {
		t.Fatalf("rowsUp(80) = %d", got)
	}
	if got := dr.rowsUp(40); got != 2+2+1 {
		t.Fatalf("rowsUp(40) = %d", got)
	}
	if got := (drawing{above: []int{0}, curCol: 45}).rowsUp(40); got != 2 {
		t.Fatalf("cursor beyond width: %d", got)
	}
}

// The dock's reader: bytes already buffered by the editor's reader (typed
// ahead) reach the dock, an arrow key split across writes does not stop the
// task, and a lone Esc does once nothing follows it.
func TestDockReadKeys(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("console polling needs a console on Windows")
	}
	pr, pw, err := os.Pipe()
	if err != nil {
		t.Fatal(err)
	}
	defer pr.Close()
	defer pw.Close()
	rd := bufio.NewReader(pr)
	if _, err := pw.Write([]byte("ahead\r")); err != nil {
		t.Fatal(err)
	}
	if _, err := rd.Peek(6); err != nil { // the editor's reader holds these
		t.Fatal(err)
	}
	d := newTestDock()
	var stops atomic.Int32
	done := make(chan struct{})
	go func() {
		defer close(done)
		d.readKeys(pr, rd, nil, func() { stops.Add(1) })
	}()
	waitFor := func(what string, ok func() bool) {
		t.Helper()
		deadline := time.Now().Add(2 * time.Second)
		for !ok() {
			if time.Now().After(deadline) {
				t.Fatalf("timed out waiting for %s", what)
			}
			time.Sleep(5 * time.Millisecond)
		}
	}
	waitFor("typed-ahead text", func() bool {
		d.mu.Lock()
		defer d.mu.Unlock()
		return len(d.queue) == 1 && d.queue[0] == "ahead"
	})
	_, _ = pw.Write([]byte("\x1b"))
	time.Sleep(15 * time.Millisecond) // well inside escapeSeqTimeout
	_, _ = pw.Write([]byte("[A"))
	time.Sleep(3 * escapeSeqTimeout)
	if n := stops.Load(); n != 0 {
		t.Fatalf("split arrow key stopped the task (%d)", n)
	}
	_, _ = pw.Write([]byte("\x1b"))
	waitFor("lone Esc to stop the task", func() bool { return stops.Load() == 1 })
	close(d.stop)
	<-done
}

func TestTruncateTextKeepsEscapesAndWidth(t *testing.T) {
	p := ui.New(&bytes.Buffer{}, "always")
	s := p.Orange("✻") + " Working… " + p.Dim("· 12s · Esc or Ctrl+C to stop")
	for cols := 1; cols < visibleLen(s); cols++ {
		got := truncateText(s, cols)
		if visibleLen(got) > cols {
			t.Fatalf("cols %d: %q is %d wide", cols, got, visibleLen(got))
		}
		if strings.Contains(stripANSI(got), "[") {
			t.Fatalf("cols %d: escape cut in half: %q", cols, got)
		}
		if strings.Contains(got, "\x1b[") && !strings.HasSuffix(got, "\x1b[0m") {
			t.Fatalf("cols %d: no reset after cut color: %q", cols, got)
		}
	}
	if got := truncateText("日本語のテキスト", 7); visibleLen(got) > 7 {
		t.Fatalf("wide: %q is %d wide", got, visibleLen(got))
	}
	if got := truncateText("abc", 0); got != "abc" {
		t.Fatalf("unknown width: %q", got)
	}
}

func TestLongestCommonPrefixRuneSafe(t *testing.T) {
	// "é" (c3 a9) and "è" (c3 a8) share their first byte only.
	if got := longestCommonPrefix([]string{"@café", "@cafè"}); got != "@caf" {
		t.Fatalf("got %q", got)
	}
	if got := longestCommonPrefix([]string{"/model", "/mode"}); got != "/mode" {
		t.Fatalf("got %q", got)
	}
	if got := longestCommonPrefix([]string{"日本", "日本語"}); got != "日本" {
		t.Fatalf("got %q", got)
	}
}

func TestShortIDRuneSafe(t *testing.T) {
	id := "ééééééééééééééé" // 15 two-byte characters
	got := shortID(id)
	if got != "éééééééééééé"+"é"+"…" {
		t.Fatalf("shortID = %q", got)
	}
	if shortID("abc") != "abc" {
		t.Fatal("short IDs stay whole")
	}
}

func TestMarkdownInlineCodeKeepsAsterisks(t *testing.T) {
	p := ui.New(&bytes.Buffer{}, "always")
	m := &mdRenderer{out: p}
	got := m.Line("match `**/*.go` and **bold** text")
	plain := stripANSI(got)
	if !strings.Contains(plain, "`**/*.go`") {
		t.Fatalf("inline code mangled: %q", plain)
	}
	if strings.Contains(plain, "**bold**") || !strings.Contains(got, "\x1b[1mbold") {
		t.Fatalf("bold outside code not applied: %q", got)
	}
}

// After a resize to a narrower terminal, the box's rows wrap: home must go
// up past all of them so the redraw replaces the old box.
func TestFrameHomeAfterResize(t *testing.T) {
	p := ui.New(&bytes.Buffer{}, "never")
	cols := 60
	v := &frameView{f: &Frame{G: p.G()}, width: func() int { return cols }}
	_ = v.render("> ", []rune("hello"), 5, 60, nil, nil)
	if v.cursorRow != 1 {
		t.Fatalf("cursorRow = %d", v.cursorRow)
	}
	if got := v.home(); got != "\x1b[1A\r" {
		t.Fatalf("same width home = %q", got)
	}
	_ = v.render("> ", []rune("hello"), 5, 60, nil, nil)
	cols = 30 // the 59-column top border now takes two rows
	if got := v.home(); got != "\x1b[2A\r" {
		t.Fatalf("narrower home = %q", got)
	}
}
