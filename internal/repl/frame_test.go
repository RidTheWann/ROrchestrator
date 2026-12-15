package repl

import (
	"strings"
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/ui"
)

func testFrame() *Frame {
	p := ui.New(&strings.Builder{}, "never")
	p.SetASCII(false)
	return &Frame{
		G:      p.G(),
		Footer: func() []string { return []string{"AUTO · claude · /help"} },
		Echo:   func(text string, first bool) string { return "> " + text },
	}
}

func TestFrameContentShortInput(t *testing.T) {
	cw := frameContentWidth(30)
	if cw != 25 {
		t.Fatalf("content width = %d, want 25", cw)
	}
	rows, r, c := frameContent("> ", []rune("hi"), 2, cw)
	if len(rows) != 1 || visibleLen(rows[0]) != 25 || !strings.HasPrefix(rows[0], "> hi") {
		t.Fatalf("rows = %q", rows)
	}
	if r != 0 || c != 4 {
		t.Fatalf("cursor = %d,%d, want 0,4", r, c)
	}
}

func TestFrameContentEmpty(t *testing.T) {
	rows, r, c := frameContent("> ", nil, 0, 25)
	if len(rows) != 1 || r != 0 || c != 2 {
		t.Fatalf("rows=%q cursor=%d,%d", rows, r, c)
	}
}

func TestFrameContentWideRunesWrap(t *testing.T) {
	buf := []rune(strings.Repeat("界", 12)) // 24 columns
	rows, r, c := frameContent("> ", buf, len(buf), 25)
	if len(rows) != 2 {
		t.Fatalf("rows = %q", rows)
	}
	for _, l := range rows {
		if visibleLen(l) != 25 {
			t.Fatalf("row %q is %d columns, want 25", l, visibleLen(l))
		}
	}
	if r != 1 || c != 4 {
		t.Fatalf("cursor at end = %d,%d, want 1,4", r, c)
	}
	if _, r, c = frameContent("> ", buf, 11, 25); r != 1 || c != 2 {
		t.Fatalf("cursor on wrapped rune = %d,%d, want 1,2", r, c)
	}
	if _, r, c = frameContent("> ", buf, 3, 25); r != 0 || c != 8 {
		t.Fatalf("cursor on first row = %d,%d, want 0,8", r, c)
	}
}

func TestFrameContentExactFillMovesCursorDown(t *testing.T) {
	buf := []rune(strings.Repeat("a", 23))
	rows, r, c := frameContent("> ", buf, len(buf), 25)
	if len(rows) != 2 || r != 1 || c != 2 {
		t.Fatalf("rows=%q cursor=%d,%d, want 2 rows and 1,2", rows, r, c)
	}
}

func TestFrameRenderNarrowNeverWraps(t *testing.T) {
	v := &frameView{f: testFrame()}
	out := v.render("> ", []rune(strings.Repeat("word ", 20)), 0, 30, nil, nil)
	for _, l := range strings.Split(out, "\r\n") {
		if n := visibleLen(l); n > 29 {
			t.Fatalf("line %q is %d columns on a 30-column terminal", l, n)
		}
	}
}

func TestFrameRenderAndEcho(t *testing.T) {
	v := &frameView{f: testFrame()}
	out := v.render("> ", []rune("hi"), 2, 30, nil, nil)
	for _, want := range []string{"\x1b[J╭", "│ > hi", "╰", "AUTO · claude · /help"} {
		if !strings.Contains(out, want) {
			t.Fatalf("render missing %q:\n%q", want, out)
		}
	}
	// Footer is one line under the bottom border: the cursor goes up two
	// rows to the input row, then right past "│ > hi".
	if !strings.HasSuffix(out, "\x1b[2A\r\x1b[6C") {
		t.Fatalf("cursor placement wrong: %q", out)
	}
	if v.cursorRow != 1 {
		t.Fatalf("cursorRow = %d, want 1", v.cursorRow)
	}

	// A redraw starts from the top border again.
	again := v.render("> ", []rune("hi!"), 3, 30, nil, nil)
	if !strings.HasPrefix(again, "\x1b[1A\r\x1b[J") {
		t.Fatalf("redraw does not return to the top border: %q", again)
	}

	echo := v.echo("> ", "hi!", true, 30)
	if echo != "\x1b[1A\r\x1b[J> hi!\r\n" {
		t.Fatalf("echo = %q", echo)
	}
}

func TestFrameMenuReplacesFooter(t *testing.T) {
	v := &frameView{f: testFrame()}
	out := v.render("> ", []rune("/he"), 3, 40, []string{"[2 more pasted lines]"}, []string{"/help  show help"})
	if strings.Contains(out, "AUTO") || !strings.Contains(out, "/help  show help") || !strings.Contains(out, "[2 more pasted lines]") {
		t.Fatalf("render = %q", out)
	}
}

func TestFrameClearErasesWithoutEcho(t *testing.T) {
	v := &frameView{f: testFrame()}
	_ = v.render("> ", []rune("draft"), 5, 40, nil, nil)
	got := v.clear()
	if got != "\x1b[1A\r\x1b[J" {
		t.Fatalf("clear = %q", got)
	}
}

func TestFrameASCII(t *testing.T) {
	p := ui.New(&strings.Builder{}, "never")
	p.SetASCII(true)
	v := &frameView{f: &Frame{G: p.G()}}
	out := v.render("> ", []rune("x"), 1, 20, nil, nil)
	if !strings.Contains(out, "+----") || !strings.Contains(out, "| > x") {
		t.Fatalf("ascii render = %q", out)
	}
	if echo := v.echo("> ", "x", true, 20); !strings.HasSuffix(echo, "> x\r\n") {
		t.Fatalf("default echo = %q", echo)
	}
}
