package retrieval

import (
	"context"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/cache"
	"github.com/RidTheWann/ROrchestrator/internal/index"
)

func TestRetrieveCachedHitAndStaleInvalidation(t *testing.T) {
	root := t.TempDir()
	write := func(rel, content string) {
		p := filepath.Join(root, rel)
		_ = os.MkdirAll(filepath.Dir(p), 0o755)
		if err := os.WriteFile(p, []byte(content), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	write("go.mod", "module example.com/app\n\ngo 1.22\n")
	write("calc/calc.go", "package calc\n\n// ComputeSum adds two numbers.\nfunc ComputeSum(a, b int) int { return a + b }\n")
	write("other/other.go", "package other\n\nfunc Unrelated() {}\n")

	c, err := cache.Open(root, cache.DefaultPolicy())
	if err != nil {
		t.Fatal(err)
	}
	idx := index.Load(root)
	if _, err := idx.Update(context.Background(), index.Options{Cache: c}); err != nil {
		t.Fatal(err)
	}

	q := Query{Task: "Fix ComputeSum in calc/calc.go", BudgetTokens: 4000, MaxFiles: 5, DetectInjection: true}

	// Cold call: miss.
	sel1, hit1 := RetrieveCached(idx, q, c)
	if hit1 || len(sel1.Files) == 0 || sel1.Files[0].Path != "calc/calc.go" {
		t.Fatalf("cold retrieval unexpected: hit=%v files=%+v", hit1, sel1.Files)
	}

	// Warm call with identical query and unchanged files: hit!
	sel2, hit2 := RetrieveCached(idx, q, c)
	if !hit2 || len(sel2.Files) != len(sel1.Files) || sel2.Files[0].Chunks[0].Content != sel1.Files[0].Chunks[0].Content {
		t.Fatalf("warm retrieval expected hit with identical content: hit=%v", hit2)
	}

	// Different task must miss.
	_, hitDiff := RetrieveCached(idx, Query{Task: "Inspect Unrelated in other/other.go", BudgetTokens: 4000, MaxFiles: 5, DetectInjection: true}, c)
	if hitDiff {
		t.Fatal("different task should not hit prior task's cache entry")
	}

	// Edit calc/calc.go on disk WITHOUT even re-indexing yet: on-disk
	// dependency check must reject stale cached retrieval!
	write("calc/calc.go", "package calc\n\n// ComputeSum adds two numbers carefully.\nfunc ComputeSum(a, b int) int { return a + b + 0 }\n")
	sel3, hit3 := RetrieveCached(idx, q, c)
	if hit3 {
		t.Fatal("edited file on disk must invalidate cached retrieval")
	}
	if !strings.Contains(sel3.Files[0].Chunks[0].Content, "a + b + 0") {
		t.Fatalf("recomputed retrieval did not pick up fresh file content: %q", sel3.Files[0].Chunks[0].Content)
	}

	// Re-index and verify deleted file invalidates retrieval cache.
	_, _ = idx.Update(context.Background(), index.Options{Cache: c})
	_, _ = RetrieveCached(idx, q, c)
	_ = os.Remove(filepath.Join(root, "calc/calc.go"))
	_, hit4 := RetrieveCached(idx, q, c)
	if hit4 {
		t.Fatal("deleted file on disk must invalidate cached retrieval")
	}
}
