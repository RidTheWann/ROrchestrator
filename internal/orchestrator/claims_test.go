package orchestrator

import (
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/quality"
)

func TestClaimsTestsPass(t *testing.T) {
	for text, want := range map[string]bool{
		"Done. All 71 tests pass.":                     true,
		"The unit tests are passing now.":              true,
		"Semua test lulus.":                            true,
		"Tests passed and the build is clean.":         true,
		"I added a helper. Run go test to check it.":   false,
		"This should make the tests pass.":             false,
		"Once the tests pass, merge it.":               false,
		"The tests do not pass yet.":                   false,
		"Pastikan test lulus sebelum merge.":           false,
		"I could not run the tests; they should pass.": false,
	} {
		if got := claimsTestsPass(text); got != want {
			t.Errorf("claimsTestsPass(%q) = %v, want %v", text, got, want)
		}
	}
}

func TestClaimWarning(t *testing.T) {
	rep := &RunReport{Result: "Done: all tests pass."}
	if claimWarning(rep) == "" {
		t.Fatal("unconfirmed claim not flagged")
	}
	rep.Invocations = []Invocation{{RanTests: true}}
	if w := claimWarning(rep); w != "" {
		t.Fatalf("agent ran tests but %q", w)
	}
	rep.Invocations = nil
	rep.Verification = &quality.Report{Results: []quality.Result{{Check: quality.Check{Kind: quality.KindTest}, Status: "passed"}}}
	if w := claimWarning(rep); w != "" {
		t.Fatalf("verification passed but %q", w)
	}
	if !looksLikeTestRun("Bash", "python -m unittest discover") || looksLikeTestRun("Read", "tests/test_a.py") {
		t.Fatal("looksLikeTestRun")
	}
}
