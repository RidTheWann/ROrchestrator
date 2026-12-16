package workspace

import (
	"fmt"
	"math/rand"
	"strings"
	"testing"
)

// unifiedUntrimmedEdits is Unified's edit script without prefix trimming,
// the behaviour before trimming was added.
func unifiedUntrimmedEdits(a, b []string) ([]edit, bool) { return myers(a, b, maxEdits) }

func TestDiffEditsTrimMatchesUntrimmed(t *testing.T) {
	r := rand.New(rand.NewSource(1))
	gen := func() []string {
		n := r.Intn(14)
		out := make([]string, n)
		for i := range out {
			out[i] = string(rune('a' + r.Intn(3)))
		}
		return out
	}
	for i := 0; i < 20000; i++ {
		a, b := gen(), gen()
		if i%2 == 0 { // share a prefix half the time
			p := gen()
			a, b = append(append([]string{}, p...), a...), append(append([]string{}, p...), b...)
		}
		want, wok := unifiedUntrimmedEdits(a, b)
		got, gok := diffEdits(a, b, maxEdits)
		if wok != gok || fmt.Sprint(want) != fmt.Sprint(got) {
			t.Fatalf("a=%q b=%q\nuntrimmed %v\ntrimmed   %v", a, b, want, got)
		}
		// The edit limit gives up at the same point.
		want, wok = myers(a, b, 4)
		got, gok = diffEdits(a, b, 4)
		if wok != gok || fmt.Sprint(want) != fmt.Sprint(got) {
			t.Fatalf("limit 4: a=%q b=%q\nuntrimmed %v %v\ntrimmed   %v %v", a, b, want, wok, got, gok)
		}
	}
}

func TestUnifiedTrimsLargeCommonContext(t *testing.T) {
	// 2*maxEdits identical lines around a one-line change: the trimmed
	// search still renders the single hunk with its context.
	var a, b []string
	for i := 0; i < 2*maxEdits; i++ {
		a = append(a, fmt.Sprintf("line %d", i))
	}
	b = append(b, a...)
	b[maxEdits] = "changed"
	got := Unified(a, b)
	want := fmt.Sprintf("@@ -%d,7 +%d,7 @@\n line %d\n line %d\n line %d\n-line %d\n+changed\n line %d\n line %d\n line %d\n",
		maxEdits-2, maxEdits-2, maxEdits-3, maxEdits-2, maxEdits-1, maxEdits, maxEdits+1, maxEdits+2, maxEdits+3)
	if got != want {
		t.Fatalf("got:\n%s\nwant:\n%s", got, want)
	}
	if strings.Count(got, "@@") != 2 {
		t.Fatalf("want one hunk: %s", got)
	}
}
