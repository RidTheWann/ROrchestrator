package orchestrator

import (
	"context"
	"strings"
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/provider/providertest"
)

func TestReviewVerdict(t *testing.T) {
	for text, want := range map[string]string{
		"Looks fine.\nVERDICT: APPROVE":                   "approve",
		"1. high: nil map\n\n**Verdict:** CHANGES":        "changes",
		"VERDICT: CHANGES\n...later...\nVERDICT: APPROVE": "approve",
		"No issues found.":                                "",
		"> verdict: changes requested":                    "changes",
		"The verdict: approve is premature, see below":    "",
	} {
		if got := reviewVerdict(text); got != want {
			t.Errorf("reviewVerdict(%q) = %q, want %q", text, got, want)
		}
	}
}

func agyCalls(t *testing.T, rec string) (plans, reviews, other int) {
	t.Helper()
	for _, r := range providertest.ReadRecords(t, rec) {
		if len(r.Args) == 0 || r.Args[0] == "models" || r.Args[0] == "login" || r.Args[0] == "usage" || r.Args[0] == "--version" {
			continue
		}
		args := strings.Join(r.Args, " ")
		if !strings.Contains(args, "--output-format stream-json") || !strings.Contains(args, "--input-format") {
			continue
		}
		switch {
		case strings.Contains(r.Stdin, "Write a short implementation plan"):
			plans++
		case strings.Contains(r.Stdin, "Independently review the changes"):
			reviews++
		default:
			other++
		}
	}
	return
}

func TestCollaborationPlanImplementReviewFix(t *testing.T) {
	e := setup(t, "edit")
	e.cfg.Router.Collaboration = "always"
	e.cfg.Quality.Enabled = false
	t.Setenv("FAKE_AGY_RESPONSE", "Plan or review text.\nVERDICT: CHANGES\n")
	rep, err := e.engine(t).Run(context.Background(), RunOptions{Task: "Add a helper to the calc package"})
	if err != nil {
		t.Fatalf("%v (warnings %v)", err, rep.Warnings)
	}
	if rep.Decision.Primary != "claude" || !rep.Decision.Collaborate || rep.Decision.Partner != "antigravity" {
		t.Fatalf("decision %+v", rep.Decision)
	}
	c := rep.Collaboration
	if c == nil || !c.Planned || c.Verdict != "changes" || !c.Fixed {
		t.Fatalf("collaboration %+v", c)
	}
	if line := c.Line("claude"); line != "antigravity planned → claude implemented → antigravity reviewed: changes requested → claude fixed them" {
		t.Fatalf("line %q", line)
	}
	plans, reviews, _ := agyCalls(t, e.rec)
	if plans != 1 || reviews != 1 {
		t.Fatalf("agy plans %d reviews %d", plans, reviews)
	}
	// The plan reached the implementer, and the review reached its fix.
	var implement, fix bool
	for _, r := range providertest.ReadRecords(t, e.rec) {
		if strings.Contains(r.Stdin, "Implementation plan drafted by antigravity") && strings.Contains(r.Stdin, "Plan or review text.") {
			implement = true
		}
		if strings.Contains(r.Stdin, "Review by antigravity") && strings.Contains(r.Stdin, "Another agent (antigravity) reviewed") {
			fix = true
		}
	}
	if !implement || !fix {
		t.Fatalf("plan given to implementer %v, review given to fix %v", implement, fix)
	}
}

func TestCollaborationApprovedNeedsNoFix(t *testing.T) {
	e := setup(t, "edit")
	e.cfg.Router.Collaboration = "always"
	e.cfg.Quality.Enabled = false
	t.Setenv("FAKE_AGY_RESPONSE", "All good.\nVERDICT: APPROVE\n")
	rep, err := e.engine(t).Run(context.Background(), RunOptions{Task: "Add a helper to the calc package"})
	if err != nil {
		t.Fatal(err)
	}
	if c := rep.Collaboration; c == nil || c.Verdict != "approve" || c.Fixed {
		t.Fatalf("collaboration %+v", c)
	}
	for _, r := range providertest.ReadRecords(t, e.rec) {
		if strings.Contains(r.Stdin, "Review by antigravity") {
			t.Fatal("an approved review must not start a fix")
		}
	}
}

// Supporting calls choose their model like the main call: the partner's
// plan and review are routed in antigravity, and the fix continues the
// implementation's conversation with its model and effort.
func TestCollaborationCallsAreModelRouted(t *testing.T) {
	e := setup(t, "edit")
	e.cfg.Router.Collaboration = "always"
	e.cfg.Quality.Enabled = false
	t.Setenv("FAKE_AGY_RESPONSE", "Plan or review text.\nVERDICT: CHANGES\n")
	rep, err := e.engine(t).Run(context.Background(), RunOptions{Task: "Add a helper to the calc package"})
	if err != nil || rep.Route == nil {
		t.Fatalf("%v (warnings %v)", err, rep.Warnings)
	}
	var planModel, reviewModel, implModel, implEffort, fixModel, fixEffort string
	for _, r := range taskCalls(t, e.rec) {
		switch {
		case strings.Contains(r.Stdin, "Write a short implementation plan"):
			planModel = flagValue(r.Args, "--model")
		case strings.Contains(r.Stdin, "Independently review the changes"):
			reviewModel = flagValue(r.Args, "--model")
		case strings.Contains(r.Stdin, "Review by antigravity"):
			fixModel, fixEffort = flagValue(r.Args, "--model"), flagValue(r.Args, "--effort")
		case strings.Contains(r.Stdin, "Implementation plan drafted by antigravity"):
			implModel, implEffort = flagValue(r.Args, "--model"), flagValue(r.Args, "--effort")
		}
	}
	if planModel == "" || reviewModel == "" {
		t.Fatalf("partner calls not routed: plan %q review %q", planModel, reviewModel)
	}
	if implModel == "" || fixModel != implModel || fixEffort != implEffort {
		t.Fatalf("fix left the implementation's model/effort: impl %q/%q fix %q/%q", implModel, implEffort, fixModel, fixEffort)
	}
}
