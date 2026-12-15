package orchestrator

import (
	"regexp"
	"strings"

	"github.com/RidTheWann/ROrchestrator/internal/quality"
)

// An agent's closing summary sometimes says the tests pass when nothing ran
// them. claimWarning catches that one claim, which is cheap to check: the
// run either saw a test run (ROrchestrator's verification, or a command
// the agent ran) or it did not.

// testPassClaim matches "tests pass", "all 71 tests passed", "unit tests
// are passing", "semua test lulus" and similar.
var testPassClaim = regexp.MustCompile(`(?i)((?:\b[\w'-]+\s+){0,2})(\b(all|semua)\s+)?(\d+\s+)?((unit|integration|e2e)\s+)?\b(tests?|tes|pengujian|specs?)\s+(now\s+|still\s+)?(pass(es|ed|ing)?\b|succeed(s|ed)?\b|are\s+(passing|green)\b|(ran|run)\s+successfully\b|lulus\b|berhasil\b|sukses\b)`)

// hedges before a match make it an intention, not a claim ("make the tests
// pass", "should pass").
var hedges = map[string]bool{
	"make": true, "makes": true, "making": true, "should": true, "will": true, "would": true, "could": true,
	"can": true, "until": true, "ensure": true, "ensures": true, "verify": true, "check": true, "if": true,
	"once": true, "agar": true, "supaya": true, "pastikan": true, "harus": true, "akan": true, "jika": true,
}

// claimsTestsPass reports whether text states that tests pass.
func claimsTestsPass(text string) bool {
	for _, m := range testPassClaim.FindAllStringSubmatch(text, -1) {
		hedged := false
		for _, w := range strings.Fields(strings.ToLower(m[1])) {
			if hedges[w] || w == "not" || w == "don't" || w == "doesn't" || w == "tidak" || w == "belum" {
				hedged = true
			}
		}
		if !hedged {
			return true
		}
	}
	return false
}

// testCommandHints are substrings of commands that run tests.
var testCommandHints = []string{"test", "pytest", "unittest", "jest", "vitest", "mocha", "rspec", "phpunit", "ctest", "busted", "testez"}

// looksLikeTestRun reports whether a tool call runs a command that looks
// like a test run.
func looksLikeTestRun(tool, detail string) bool {
	t := strings.ToLower(tool)
	if !strings.Contains(t, "bash") && !strings.Contains(t, "shell") && !strings.Contains(t, "command") &&
		!strings.Contains(t, "terminal") && !strings.Contains(t, "powershell") && !strings.Contains(t, "exec") {
		return false
	}
	d := strings.ToLower(detail)
	for _, h := range testCommandHints {
		if strings.Contains(d, h) {
			return true
		}
	}
	return false
}

// claimWarning returns a warning when the agent's reply says tests pass but
// no test run was seen in this run.
func claimWarning(rep *RunReport) string {
	if rep == nil || !claimsTestsPass(rep.Result) {
		return ""
	}
	if rep.Verification != nil {
		for _, r := range rep.Verification.Results {
			if r.Check.Kind == quality.KindTest && r.Status == "passed" {
				return ""
			}
		}
	}
	for _, inv := range rep.Invocations {
		if inv.RanTests {
			return ""
		}
	}
	return "the reply says tests pass, but no test run was seen in this task (neither ROrchestrator's checks nor a test command by the agent): treat that claim as unconfirmed"
}
