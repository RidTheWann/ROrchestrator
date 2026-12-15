package orchestrator

import (
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/quality"
)

func TestStatusLabel(t *testing.T) {
	for status, want := range map[string]string{
		StatusSuccess: "SUCCESS", StatusUnverified: "DONE", StatusVerificationFailed: "FAILED",
		StatusNoChanges: "NO CHANGES", StatusProviderError: "ERROR", StatusCanceled: "CANCELED",
		"something_new": "SOMETHING_NEW",
	} {
		if got := StatusLabel(status); got != want {
			t.Errorf("StatusLabel(%q) = %q, want %q", status, got, want)
		}
	}
}

func TestSkippedNoteDedupesReasons(t *testing.T) {
	r := quality.Report{Results: []quality.Result{
		{Status: "skipped", Detail: "selene not found on PATH"},
		{Status: "skipped", Detail: "stylua not found on PATH"},
		{Status: "skipped", Detail: "selene not found on PATH"},
	}}
	if got, want := skippedNote(r), "not checked (selene not found on PATH; stylua not found on PATH)"; got != want {
		t.Errorf("got %q, want %q", got, want)
	}
	if got := skippedNote(quality.Report{}); got != "not checked" {
		t.Errorf("empty: %q", got)
	}
}

func TestVerificationLine(t *testing.T) {
	ver := &quality.Report{Ran: 2, Failed: 1, Skipped: 1}
	if got := VerificationLine(&RunReport{Status: StatusVerificationFailed, Verification: ver}); got != "2 ran, 1 failed, 1 skipped" {
		t.Errorf("counts: %q", got)
	}
	skipped := &RunReport{Status: StatusUnverified, VerifyNote: "not checked (x)", Verification: &quality.Report{Skipped: 2}}
	if got := VerificationLine(skipped); got != "not checked (x)" {
		t.Errorf("unverified with report should show the note: %q", got)
	}
	if got := VerificationLine(&RunReport{Status: StatusUnverified, VerifyNote: noteNoChecks}); got != noteNoChecks {
		t.Errorf("no checks: %q", got)
	}
}
