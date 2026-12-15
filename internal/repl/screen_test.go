package repl

import (
	"bytes"
	"strings"
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/ui"
)

func TestWrapLineHangingIndent(t *testing.T) {
	line := "  PROJECT STATUS: Saya sudah menyelesaikan pengaman agar build Blender lewat MCP tidak merusak scene Anda."
	rows := wrapLine(line, 40)
	if len(rows) < 3 {
		t.Fatalf("rows = %q", rows)
	}
	for i, r := range rows {
		if visibleLen(r) > 40 {
			t.Fatalf("row %d is %d columns: %q", i, visibleLen(r), r)
		}
		if i > 0 && !strings.HasPrefix(r, "  ") {
			t.Fatalf("continuation row %d starts at column 0: %q", i, r)
		}
	}
	if got := strings.Join(rows, " "); strings.Join(strings.Fields(got), " ") != strings.Join(strings.Fields(line), " ") {
		t.Fatalf("words changed:\n%q\n%q", got, line)
	}
}

func TestWrapLineBulletsAndMarks(t *testing.T) {
	for _, c := range []struct {
		line   string
		indent string
	}{
		{"  • tools/blender/build_accessory.py: main() me-reset scene, jadi sekarang ia menolak jalan di Blender", "    "},
		{"  ! provider denied an action that needed approval: Bash: ls -t .rorch/runs | head -5", "    "},
		{"  1. Izinkan mcp__blender, mcp__Roblox_Studio, mcp__exa dan Bash(python:*) di pengaturan izin", "     "},
		{"● claude · nama-akun-2 · claude-opus · medium · a very long header that keeps going", "  "},
	} {
		rows := wrapLine(c.line, 36)
		if len(rows) < 2 {
			t.Fatalf("%q did not wrap: %q", c.line, rows)
		}
		for _, r := range rows[1:] {
			if !strings.HasPrefix(r, c.indent) || strings.HasPrefix(r, c.indent+" ") {
				t.Fatalf("%q: continuation %q should start with %d spaces", c.line, r, len(c.indent))
			}
		}
	}
}

func TestWrapLineKeepsColorAndSplitsLongWords(t *testing.T) {
	line := "  \x1b[36m" + strings.Repeat("x", 70) + "\x1b[0m end"
	rows := wrapLine(line, 30)
	for _, r := range rows {
		if visibleLen(r) > 30 {
			t.Fatalf("row too wide: %q", r)
		}
	}
	if !strings.Contains(strings.Join(rows, ""), "\x1b[36m") || !strings.Contains(strings.Join(rows, ""), "\x1b[0m") {
		t.Fatalf("color codes lost: %q", rows)
	}
	if n := strings.Count(stripANSI(strings.Join(rows, "")), "x"); n != 70 {
		t.Fatalf("lost characters: %d", n)
	}
}

func TestWrapLineWideRunes(t *testing.T) {
	rows := wrapLine("  "+strings.Repeat("界", 30), 20)
	for _, r := range rows {
		if visibleLen(r) > 20 {
			t.Fatalf("row too wide: %q (%d)", r, visibleLen(r))
		}
	}
}

func TestScreenWrapsOnlyCompletePlainLines(t *testing.T) {
	var buf bytes.Buffer
	s := newScreen(&buf)
	s.enable(func() int { return 30 })
	p := ui.New(s, "never")
	p.Println("  " + strings.Repeat("word ", 12))
	out := buf.String()
	for _, l := range strings.Split(strings.TrimRight(out, "\n"), "\n") {
		if visibleLen(l) > 29 {
			t.Fatalf("line wider than the terminal: %q", l)
		}
		if !strings.HasPrefix(l, "  ") {
			t.Fatalf("line at column 0: %q", l)
		}
	}
	buf.Reset()
	_, _ = s.Write([]byte("\r\x1b[2K" + strings.Repeat("y", 50)))
	if buf.String() != "\r\x1b[2K"+strings.Repeat("y", 50) {
		t.Fatalf("partial/control output changed: %q", buf.String())
	}
}

func TestScreenPassThroughWhenDisabled(t *testing.T) {
	var buf bytes.Buffer
	s := newScreen(&buf)
	long := strings.Repeat("z", 200) + "\n"
	_, _ = s.Write([]byte(long))
	if buf.String() != long {
		t.Fatal("piped output must not be wrapped")
	}
}
