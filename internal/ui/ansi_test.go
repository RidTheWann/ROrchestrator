package ui

import (
	"bytes"
	"math"
	"strings"
	"testing"
)

func TestRowsAlignColoredCells(t *testing.T) {
	var b bytes.Buffer
	p := New(&b, "always")
	p.Rows([][]string{
		{p.Green("ok"), "first"},
		{"longer name", "second"},
		{p.Bold("x"), p.Red("third"), "tail"},
	})
	lines := strings.Split(strings.TrimRight(b.String(), "\n"), "\n")
	if len(lines) != 3 {
		t.Fatalf("lines = %q", lines)
	}
	col := -1
	for _, l := range lines {
		plain := StripANSI(l)
		i := strings.IndexAny(plain, "fst")
		if col >= 0 && i != col {
			t.Fatalf("second column misaligned:\n%s", StripANSI(b.String()))
		}
		col = i
	}
	if got := StripANSI(lines[1]); got != "  longer name  second" {
		t.Fatalf("row = %q", got)
	}
}

func TestBarHandlesNaNAndInf(t *testing.T) {
	p := New(&bytes.Buffer{}, "never")
	p.SetASCII(true)
	for _, v := range []float64{math.NaN(), math.Inf(1), math.Inf(-1), -5, 250} {
		got := p.Bar(v, 10)
		if n := VisibleLen(got); n != 12 {
			t.Errorf("Bar(%v) = %q (%d columns)", v, got, n)
		}
	}
	if got := p.Bar(math.NaN(), 10); got != "[----------]" {
		t.Errorf("Bar(NaN) = %q", got)
	}
	if got := p.Bar(math.Inf(1), 4); got != "[####]" {
		t.Errorf("Bar(+Inf) = %q", got)
	}
}

func TestLocaleIsUTF8Precedence(t *testing.T) {
	cases := []struct {
		all, ctype, lang string
		want             bool
	}{
		{"", "", "", true},
		{"", "", "en_US.UTF-8", true},
		{"C", "", "en_US.UTF-8", false}, // LC_ALL wins
		{"", "C", "en_US.UTF-8", false}, // LC_CTYPE before LANG
		{"", "en_US.UTF-8", "C", true},  // concatenation would have said yes for the wrong reason
		{"POSIX", "en_US.UTF-8", "en_US.UTF-8", false},
		{"", "", "de_DE.utf8", true},
	}
	for _, c := range cases {
		if got := localeIsUTF8(c.all, c.ctype, c.lang); got != c.want {
			t.Errorf("localeIsUTF8(%q,%q,%q) = %v, want %v", c.all, c.ctype, c.lang, got, c.want)
		}
	}
}

func TestTruncateVisibleANSIAndWide(t *testing.T) {
	s := "\x1b[38;5;208mhello world\x1b[0m"
	got := TruncateVisible(s, 6, "…")
	if VisibleLen(got) != 6 || !strings.HasPrefix(got, "\x1b[38;5;208mhello") || !strings.HasSuffix(got, "…\x1b[0m") {
		t.Fatalf("got %q", got)
	}
	// Cutting right after an escape never leaves half a sequence.
	for cols := 1; cols < 12; cols++ {
		out := TruncateVisible(s, cols, "…")
		if strings.Contains(StripANSI(out), "[") || VisibleLen(out) > cols {
			t.Fatalf("cols %d: %q", cols, out)
		}
	}
	wide := "日本語テキスト"
	for cols := 1; cols <= 14; cols++ {
		out := TruncateVisible(wide, cols, "…")
		if VisibleLen(out) > cols {
			t.Fatalf("wide cols %d: %q is %d columns", cols, out, VisibleLen(out))
		}
	}
	if got := TruncateVisible("plain text", 5, "…"); got != "plai…" {
		t.Fatalf("plain = %q", got)
	}
	if got := TruncateVisible("🙂🙂🙂", 4, "…"); got != "🙂…" {
		t.Fatalf("emoji = %q", got)
	}
}

func TestStripANSIAndSkip(t *testing.T) {
	in := "a\x1b[1;31mb\x1b[0m\x1b]8;;http://x\x07c\x1b]8;;\x1b\\d\x1b7e"
	if got := StripANSI(in); got != "abcde" {
		t.Fatalf("StripANSI = %q", got)
	}
	if got := VisibleLen(in); got != 5 {
		t.Fatalf("VisibleLen = %d", got)
	}
}
