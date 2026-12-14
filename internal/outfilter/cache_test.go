package outfilter

import (
	"strings"
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/cache"
)

func TestFilterCachedDeterminismAndSecretExclusion(t *testing.T) {
	c, err := cache.OpenDir(t.TempDir(), cache.DefaultPolicy())
	if err != nil {
		t.Fatal(err)
	}
	noisy := strings.Repeat("=== RUN   TestOk\n--- PASS: TestOk (0.00s)\n", 30) + "calc.go:12: FAIL expected 3 got 4\n"

	res1, hit1 := FilterCached(noisy, Options{}, c)
	if hit1 || !strings.Contains(res1.Text, "calc.go:12") {
		t.Fatalf("first call should miss and keep failure: hit=%v text=%q", hit1, res1.Text)
	}
	res2, hit2 := FilterCached(noisy, Options{}, c)
	if !hit2 || res2.Text != res1.Text || res2.OriginalLines != res1.OriginalLines {
		t.Fatalf("second call should hit identically: hit=%v", hit2)
	}

	// Secret-containing output must never be stored in cache.
	secretOut := "FAIL token=sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789\n"
	_, hitS1 := FilterCached(secretOut, Options{}, c)
	_, hitS2 := FilterCached(secretOut, Options{}, c)
	if hitS1 || hitS2 {
		t.Fatalf("output containing secrets must never be cached: hit1=%v hit2=%v", hitS1, hitS2)
	}
}
