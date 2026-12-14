package outfilter

import (
	"fmt"
	"strings"
	"testing"
)

func TestFilterGoTestOutput(t *testing.T) {
	var b strings.Builder
	for i := 0; i < 50; i++ {
		fmt.Fprintf(&b, "=== RUN   TestThing%d\n--- PASS: TestThing%d (0.00s)\n", i, i)
	}
	for i := 0; i < 20; i++ {
		fmt.Fprintf(&b, "ok  \texample.com/pkg%d\t0.01%ds\n", i, i)
	}
	b.WriteString("--- FAIL: TestCharge (0.00s)\n    payment_test.go:12: expected 0, got 5\n")
	b.WriteString("\x1b[31mFAIL\x1b[0m\texample.com/payment\t0.02s\n")
	b.WriteString("FAIL\n")
	r := Filter(b.String(), Options{})
	for _, want := range []string{"--- FAIL: TestCharge", "payment_test.go:12: expected 0, got 5", "FAIL\texample.com/payment", "passing test/package lines omitted"} {
		if !strings.Contains(r.Text, want) {
			t.Errorf("missing %q in:\n%s", want, r.Text)
		}
	}
	if strings.Contains(r.Text, "=== RUN") || strings.Contains(r.Text, "\x1b[") || strings.Contains(r.Text, "--- PASS") {
		t.Errorf("noise kept:\n%s", r.Text)
	}
	if r.KeptTokens >= r.OriginalTokens/3 {
		t.Errorf("insufficient reduction: %d -> %d", r.OriginalTokens, r.KeptTokens)
	}
}

func TestFilterKeepsSmallOutput(t *testing.T) {
	in := "building\nall good\n"
	if r := Filter(in, Options{}); r.Text != "building\nall good" {
		t.Fatalf("%q", r.Text)
	}
}

func TestFilterDuplicatesAndProgress(t *testing.T) {
	var b strings.Builder
	for i := 0; i < 60; i++ {
		b.WriteString("Downloading module x\n")
	}
	b.WriteString("progress 10%\rprogress 50%\rprogress 100%\n")
	for i := 0; i < 5; i++ {
		b.WriteString("src/a.ts:10:5 - error TS2322: Type 'string' is not assignable to type 'number'.\n")
	}
	r := Filter(b.String(), Options{})
	if strings.Count(r.Text, "error TS2322") != 1 || r.DuplicatesMerged < 4 {
		t.Fatalf("duplicates not merged (%d):\n%s", r.DuplicatesMerged, r.Text)
	}
	if strings.Contains(r.Text, "Downloading") || strings.Contains(r.Text, "progress 10%") {
		t.Fatalf("progress kept:\n%s", r.Text)
	}
}

func TestFilterCapsLength(t *testing.T) {
	var b strings.Builder
	for i := 0; i < 1000; i++ {
		fmt.Fprintf(&b, "file%d.go:%d: error number %d\n", i, i, i)
	}
	r := Filter(b.String(), Options{MaxLines: 50})
	if r.KeptLines > 51 || !strings.Contains(r.Text, "more lines omitted") || !strings.Contains(r.Text, "file999.go") {
		t.Fatalf("kept %d lines:\n%s", r.KeptLines, r.Text)
	}
}

func TestFilterDisabledKeepsEverything(t *testing.T) {
	var b strings.Builder
	for i := 0; i < 300; i++ {
		b.WriteString("=== RUN   TestX\n--- PASS: TestX (0.00s)\n")
	}
	in := "\x1b[31m" + b.String() + "\x1b[0m"
	r := Filter(in, Options{Disabled: true})
	if r.KeptLines != r.OriginalLines || strings.Contains(r.Text, "\x1b[") || strings.Count(r.Text, "--- PASS") != 300 {
		t.Fatalf("disabled filter changed output: kept %d/%d", r.KeptLines, r.OriginalLines)
	}
}
