package retrieval

import (
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/cache"
	"github.com/RidTheWann/ROrchestrator/internal/index"
	"github.com/RidTheWann/ROrchestrator/internal/tokens"
)

func TestRetrieveNilIndexDoesNotPanic(t *testing.T) {
	q := Query{Task: "anything"}
	if sel := Retrieve(nil, q); len(sel.Files) != 0 {
		t.Fatalf("nil index: %+v", sel)
	}
	if sel, hit := RetrieveCached(nil, q, nil); hit || len(sel.Files) != 0 {
		t.Fatalf("nil index, nil cache: hit=%v %+v", hit, sel)
	}
	c, err := cache.OpenDir(t.TempDir(), cache.DefaultPolicy())
	if err != nil {
		t.Fatal(err)
	}
	if sel, hit := RetrieveCached(nil, q, c); hit || len(sel.Files) != 0 {
		t.Fatalf("nil index, enabled cache: hit=%v %+v", hit, sel)
	}
}

// TestRetrieveIgnoresTamperedIndexPaths checks that paths recorded in a
// tampered .rorch/index.json are never read when they leave the project root
// or name a secret file.
func TestRetrieveIgnoresTamperedIndexPaths(t *testing.T) {
	parent := t.TempDir()
	root := filepath.Join(parent, "repo")
	if err := os.MkdirAll(root, 0o755); err != nil {
		t.Fatal(err)
	}
	const secret = "TOPSECRETVALUE outside the project"
	write(t, parent, "outside.txt", "zebrafish "+secret+"\n")
	write(t, root, ".env", "zebrafish TOPSECRETVALUE in env\n")
	write(t, root, "ok.txt", "zebrafish inside\n")
	entry := func(p string) *index.FileEntry {
		return &index.FileEntry{Path: p, Hash: "h-" + p, Tokens: 5, Lines: 1, Terms: map[string]int{"zebrafish": 3}}
	}
	idx := &index.Index{Root: root, Files: map[string]*index.FileEntry{
		"../outside.txt": entry("../outside.txt"),
		".env":           entry(".env"),
		"ok.txt":         entry("ok.txt"),
	}}
	sel := Retrieve(idx, Query{Task: "zebrafish", BudgetTokens: 4000, MaxFiles: 5})
	for _, f := range sel.Files {
		for _, c := range f.Chunks {
			if strings.Contains(c.Content, "TOPSECRETVALUE") {
				t.Fatalf("read content outside the project or from a secret file: %s: %q", f.Path, c.Content)
			}
		}
	}
	found := false
	for _, f := range sel.Files {
		if f.Path == "ok.txt" && len(f.Chunks) > 0 {
			found = true
		}
	}
	if !found {
		t.Fatalf("legitimate file not selected: %+v", sel.Files)
	}
}

func TestRetrieveDeterministicReasons(t *testing.T) {
	idx := project(t)
	q := Query{Task: "fix Charge invalid amount handling in payment and money rounding", BudgetTokens: 8000, MaxFiles: 8}
	first := Retrieve(idx, q)
	for i := 0; i < 30; i++ {
		got := Retrieve(idx, q)
		if !reflect.DeepEqual(got.Files, first.Files) {
			t.Fatalf("run %d differs:\n%+v\nvs\n%+v", i, got.Files, first.Files)
		}
	}
}

func TestBuildChunksHeadExcerptMatchesEstimate(t *testing.T) {
	var b strings.Builder
	for i := 0; i < 400; i++ {
		b.WriteString("plain line number with words and_identifiers_here(); // ok\n")
	}
	src := b.String()
	f := &index.FileEntry{Path: "big.txt", Tokens: tokens.Estimate(src) + 1}
	const budget = 500
	chunks := buildChunks(f, []byte(src), map[string]int{}, map[string]bool{}, budget)
	if len(chunks) != 1 || chunks[0].Kind != "excerpt" || chunks[0].StartLine != 1 {
		t.Fatalf("unexpected chunks: %+v", chunks)
	}
	got := tokens.Estimate(chunks[0].Content + "\n")
	if got > budget {
		t.Fatalf("head excerpt estimate %d exceeds budget %d", got, budget)
	}
	// One more line would have exceeded the budget.
	next := tokens.Estimate(chunks[0].Content + "\n" + strings.Split(src, "\n")[chunks[0].EndLine])
	if next <= budget {
		t.Fatalf("head excerpt stopped early: %d lines, next estimate %d <= %d", chunks[0].EndLine, next, budget)
	}
}
