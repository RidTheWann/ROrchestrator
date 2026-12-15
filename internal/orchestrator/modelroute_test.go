package orchestrator

import (
	"context"
	"errors"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"strings"
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/modelroute"
	"github.com/RidTheWann/ROrchestrator/internal/provider/providertest"
	"github.com/RidTheWann/ROrchestrator/internal/quota"
	"github.com/RidTheWann/ROrchestrator/internal/session"
)

// taskCalls returns the recorded task invocations (not auth, help, version
// or model-list calls).
func taskCalls(t *testing.T, rec string) []providertest.Record {
	t.Helper()
	var out []providertest.Record
	for _, r := range providertest.ReadRecords(t, rec) {
		if len(r.Args) == 0 {
			continue
		}
		switch r.Args[0] {
		case "auth", "login", "models", "usage", "--help", "--version", "help":
			continue
		}
		out = append(out, r)
	}
	return out
}

// flagValue returns the value after flag in args ("" when absent).
func flagValue(args []string, flag string) string {
	for i, a := range args {
		if a == flag && i+1 < len(args) {
			return args[i+1]
		}
	}
	return ""
}

func hasCall(t *testing.T, rec, first string) bool {
	for _, r := range providertest.ReadRecords(t, rec) {
		if len(r.Args) > 0 && r.Args[0] == first {
			return true
		}
	}
	return false
}

func TestRouterSendsEffortToClaude(t *testing.T) {
	e := setup(t, "success")
	eng := e.engine(t)
	rep, err := eng.Run(context.Background(), RunOptions{Task: "Explain how Add works in calc.go?", Agent: "claude"})
	if err != nil {
		t.Fatalf("%v %v", err, rep.Warnings)
	}
	if rep.Route == nil || rep.Route.Class.TaskCategory != modelroute.CatSimpleQA {
		t.Fatalf("route = %+v", rep.Route)
	}
	calls := taskCalls(t, e.rec)
	if len(calls) != 1 {
		t.Fatalf("calls = %+v", calls)
	}
	if got := flagValue(calls[0].Args, "--effort"); got != "low" || rep.Route.Effort != "low" {
		t.Fatalf("simple question: --effort %q (route %+v), want low", got, rep.Route)
	}
	// Claude has no model list: a simple question uses its cheapest alias.
	if got := flagValue(calls[0].Args, "--model"); got != "haiku" {
		t.Fatalf("--model %q, want haiku: %v", got, calls[0].Args)
	}
	if rep.Invocations[0].Effort != "low" {
		t.Fatalf("invocation effort not recorded: %+v", rep.Invocations[0])
	}
	sessions, _ := session.Open(e.root).List()
	if len(sessions) != 1 || len(sessions[0].Turns) == 0 || sessions[0].Turns[len(sessions[0].Turns)-1].Effort != "low" {
		t.Fatalf("session turn effort not stored: %+v", sessions)
	}
}

func TestRouterComplexTaskHighEffort(t *testing.T) {
	e := setup(t, "success")
	rep, err := e.engine(t).Run(context.Background(), RunOptions{
		Task: "investigate the intermittent race condition that corrupts results in calc under concurrency", Agent: "claude", NoVerify: true, NoReview: true})
	if err != nil {
		t.Fatalf("%v %v", err, rep.Warnings)
	}
	calls := taskCalls(t, e.rec)
	if got := flagValue(calls[0].Args, "--effort"); got != "high" && got != "xhigh" {
		t.Fatalf("complex debugging: --effort %q, want high or above (route %+v)", got, rep.Route)
	}
}

func TestRouterProviderWithoutEffort(t *testing.T) {
	e := setup(t, "success")
	t.Setenv("FAKE_CLAUDE_NO_EFFORT", "1")
	rep, err := e.engine(t).Run(context.Background(), RunOptions{Task: "Explain how Add works in calc.go?", Agent: "claude", EffortOverride: "high"})
	if err != nil {
		t.Fatalf("CLI without --effort must still run: %v", err)
	}
	calls := taskCalls(t, e.rec)
	if len(calls) != 1 || flagValue(calls[0].Args, "--effort") != "" {
		t.Fatalf("effort sent to a CLI that does not support it: %+v", calls)
	}
	if rep.Route.Effort != "" || len(rep.Route.Notes) == 0 {
		t.Fatalf("route = %+v, want no effort and a note", rep.Route)
	}
}

func TestRouterAntigravityDiscoveredModel(t *testing.T) {
	e := setup(t, "success")
	eng := e.engine(t)
	rep, err := eng.Run(context.Background(), RunOptions{Task: "Explain how Add works in calc.go?", Agent: "antigravity"})
	if err != nil {
		t.Fatalf("%v %v", err, rep.Warnings)
	}
	if !hasCall(t, e.rec, "models") {
		t.Fatal("`agy models` was not run for discovery")
	}
	calls := taskCalls(t, e.rec)
	if len(calls) != 1 {
		t.Fatalf("calls = %+v", calls)
	}
	// Simple question → fast tier → the listed flash model.
	if got := flagValue(calls[0].Args, "--model"); got != "gemini-3-flash" {
		t.Fatalf("--model %q, want gemini-3-flash (route %+v)", got, rep.Route)
	}
	// agy effort levels are per model and the list reports none: not sent.
	if flagValue(calls[0].Args, "--effort") != "" {
		t.Fatalf("effort sent without known model levels: %v", calls[0].Args)
	}
	sessions, _ := session.Open(e.root).List()
	if len(sessions) != 1 || sessions[0].Model != "gemini-3-flash" {
		t.Fatalf("session model not stored: %+v", sessions)
	}
}

func TestRouterDiscoveryFailureFallsBack(t *testing.T) {
	e := setup(t, "models_fail")
	rep, err := e.engine(t).Run(context.Background(), RunOptions{Task: "Explain how Add works in calc.go?", Agent: "antigravity"})
	if err != nil {
		t.Fatalf("discovery failure must not block the run: %v", err)
	}
	calls := taskCalls(t, e.rec)
	if len(calls) != 1 || flagValue(calls[0].Args, "--model") != "" {
		t.Fatalf("a model was invented after failed discovery: %+v", calls)
	}
	if rep.Route == nil || rep.Route.Model != "" {
		t.Fatalf("route = %+v", rep.Route)
	}
}

func TestRouterOverrides(t *testing.T) {
	e := setup(t, "success")
	eng := e.engine(t)
	_, err := eng.Run(context.Background(), RunOptions{Task: "Explain how Add works in calc.go?", Agent: "antigravity",
		ModelOverrides: map[string]string{"antigravity": "claude-sonnet-4-5"}, EffortOverride: "high", NewSession: true})
	if err != nil {
		t.Fatal(err)
	}
	calls := taskCalls(t, e.rec)
	last := calls[len(calls)-1]
	if flagValue(last.Args, "--model") != "claude-sonnet-4-5" || flagValue(last.Args, "--effort") != "high" {
		t.Fatalf("overrides not passed: %v", last.Args)
	}
	// Populate the model list, then an unlisted override is refused.
	if _, err := eng.ModelCatalog(context.Background(), "antigravity", nil, agyCaps(t, eng), true, true); err != nil {
		t.Fatal(err)
	}
	_, err = eng.Run(context.Background(), RunOptions{Task: "Explain how Add works in calc.go?", Agent: "antigravity",
		ModelOverrides: map[string]string{"antigravity": "gemini-9-imaginary"}, NewSession: true})
	if !errors.Is(err, modelroute.ErrNoModelAvailable) {
		t.Fatalf("unlisted model: err = %v", err)
	}
}

func TestRouterQuotaAware(t *testing.T) {
	e := setup(t, "success")
	t.Setenv("FAKE_AGY_VERSION", "1.5.22")
	// Reported quota (agy usage --json): the flash pool is exhausted.
	t.Setenv("FAKE_AGY_USAGE", `{"quotas":[{"modelGroup":"Gemini Flash","models":["gemini-3-flash"],"remainingFraction":0,"resetTime":"2030-01-01T05:00:00Z"},{"modelGroup":"Gemini Pro","models":["gemini-3-pro"],"remainingFraction":0.5,"resetTime":"2030-01-01T05:00:00Z"}]}`)
	eng := e.engine(t)
	if v := eng.Quota.Refresh(context.Background(), []quota.Target{{Provider: "antigravity"}}); len(v[0].Snapshots) == 0 {
		t.Fatalf("quota fixture not loaded: %+v", v)
	}
	rep, err := eng.Run(context.Background(), RunOptions{Task: "Explain how Add works in calc.go?", Agent: "antigravity"})
	if err != nil {
		t.Fatalf("%v", err)
	}
	calls := taskCalls(t, e.rec)
	got := flagValue(calls[0].Args, "--model")
	if got == "" || got == "gemini-3-flash" {
		t.Fatalf("exhausted model chosen or nothing chosen: %q (route %+v)", got, rep.Route)
	}
	// Every listed model exhausted: stop with a clear error.
	t.Setenv("FAKE_AGY_USAGE", `{"quotas":[{"modelGroup":"All","models":["gemini-3-pro","gemini-3-flash","claude-sonnet-4-5"],"remainingFraction":0,"resetTime":"2030-01-01T05:00:00Z"}]}`)
	eng.Quota.Refresh(context.Background(), []quota.Target{{Provider: "antigravity"}})
	_, err = eng.Run(context.Background(), RunOptions{Task: "Explain how Add works in calc.go?", Agent: "antigravity", NewSession: true})
	if !errors.Is(err, modelroute.ErrNoModelAvailable) {
		t.Fatalf("all exhausted: err = %v", err)
	}
}

func TestRouterModelChangeKeepsSession(t *testing.T) {
	e := setup(t, "success")
	eng := e.engine(t)
	rep1, err := eng.Run(context.Background(), RunOptions{Task: "Explain how Add works in calc.go?", Agent: "claude",
		ModelOverrides: map[string]string{"claude": "sonnet"}})
	if err != nil {
		t.Fatal(err)
	}
	rep2, err := eng.Run(context.Background(), RunOptions{Task: "Explain how Add in calc.go handles overflow?", Agent: "claude",
		SessionID: rep1.Session, ModelOverrides: map[string]string{"claude": "opus"}})
	if err != nil {
		t.Fatal(err)
	}
	if rep2.Session != rep1.Session {
		t.Fatalf("model change started another session: %s vs %s", rep2.Session, rep1.Session)
	}
	calls := taskCalls(t, e.rec)
	last := calls[len(calls)-1].Args
	if flagValue(last, "--resume") == "" || flagValue(last, "--model") != "opus" {
		t.Fatalf("resumed call: %v", last)
	}
	noted := false
	for _, n := range rep2.Route.Notes {
		if strings.Contains(n, "sonnet") && strings.Contains(n, "opus") {
			noted = true
		}
	}
	if !noted {
		t.Fatalf("model change not reported: %+v", rep2.Route)
	}
	s, _ := session.Open(e.root).Get(rep1.Session)
	if len(s.Turns) < 2 || s.Turns[0].Model != "sonnet" || s.Turns[len(s.Turns)-1].Model != "opus" {
		t.Fatalf("turn models not stored: %+v", s.Turns)
	}
	// Without an override a heavier task moves the conversation up a tier,
	// visibly...
	rep3, err := eng.Run(context.Background(), RunOptions{Task: "design the system architecture for calc", Agent: "claude", SessionID: rep1.Session})
	if err != nil {
		t.Fatal(err)
	}
	calls = taskCalls(t, e.rec)
	last = calls[len(calls)-1].Args
	if flagValue(last, "--resume") == "" || flagValue(last, "--model") != "opus" || rep3.Route.ModelSource != "auto" ||
		!strings.Contains(strings.Join(rep3.Route.Notes, "\n"), "moves up from sonnet") {
		t.Fatalf("heavier task did not move the conversation up: %v (route %+v)", last, rep3.Route)
	}
	// ...and a lighter one never moves it down.
	rep4, err := eng.Run(context.Background(), RunOptions{Task: "What does Add in calc.go return?", Agent: "claude", SessionID: rep1.Session})
	if err != nil {
		t.Fatal(err)
	}
	calls = taskCalls(t, e.rec)
	if m := flagValue(calls[len(calls)-1].Args, "--model"); m != "opus" || rep4.Route.ModelSource != "session" {
		t.Fatalf("resumed conversation moved down: %q (route %+v)", m, rep4.Route)
	}
}

func TestSmallTalkDoesNotPinConversationToFastModel(t *testing.T) {
	e := setup(t, "success")
	e.cfg.Review.CrossReview = "off"
	eng := e.engine(t)
	rep1, err := eng.Run(context.Background(), RunOptions{Task: "halo", Agent: "claude"})
	if err != nil {
		t.Fatal(err)
	}
	if rep1.Route.Model != "haiku" {
		t.Fatalf("small talk model %q", rep1.Route.Model)
	}
	rep2, err := eng.Run(context.Background(), RunOptions{Task: "Add a Sub function to calc.go next to Add", Agent: "claude", SessionID: rep1.Session, NoVerify: true})
	if err != nil {
		t.Fatal(err)
	}
	if rep2.Session != rep1.Session || rep2.Route.Model != "sonnet" {
		t.Fatalf("follow-up change: session %s/%s model %q", rep1.Session, rep2.Session, rep2.Route.Model)
	}
	s, _ := session.Open(e.root).Get(rep1.Session)
	if s.Model != "sonnet" {
		t.Fatalf("conversation model not updated: %q", s.Model)
	}
}

func agyCaps(t *testing.T, eng *Engine) provider.Capabilities {
	t.Helper()
	inst, err := eng.Providers["antigravity"].Detect(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	return inst.Capabilities
}

func TestClaudeModelAliasesPerTier(t *testing.T) {
	e := setup(t, "success")
	e.cfg.Review.CrossReview = "off"
	eng := e.engine(t)
	if _, err := eng.Run(context.Background(), RunOptions{Task: "halo", Agent: "claude"}); err != nil {
		t.Fatal(err)
	}
	calls := taskCalls(t, e.rec)
	if got := flagValue(calls[len(calls)-1].Args, "--model"); got != "haiku" {
		t.Fatalf("small talk: --model %q, want haiku", got)
	}
	if _, err := eng.Run(context.Background(), RunOptions{Task: "Add a Sub function to calc.go next to Add", Agent: "claude", NewSession: true}); err != nil {
		t.Fatal(err)
	}
	calls = taskCalls(t, e.rec)
	if got := flagValue(calls[len(calls)-1].Args, "--model"); got != "sonnet" {
		t.Fatalf("normal change: --model %q, want sonnet", got)
	}
	// The user's own tier pin, or a model chosen for the provider, wins.
	e.cfg.Router.Models = map[string]map[string]string{"claude": {"fast": ""}}
	if _, err := eng.Run(context.Background(), RunOptions{Task: "What does calc.go do?", Agent: "claude", NewSession: true}); err != nil {
		t.Fatal(err)
	}
	calls = taskCalls(t, e.rec)
	if got := flagValue(calls[len(calls)-1].Args, "--model"); got != "" {
		t.Fatalf("fast pinned to the CLI default: --model %q", got)
	}
	e.cfg.Router.Models = nil
	e.cfg.ProviderConfig("claude").Model = "my-model"
	if _, err := eng.Run(context.Background(), RunOptions{Task: "What does calc.go do?", Agent: "claude", NewSession: true}); err != nil {
		t.Fatal(err)
	}
	calls = taskCalls(t, e.rec)
	if got := flagValue(calls[len(calls)-1].Args, "--model"); got != "my-model" {
		t.Fatalf("provider model: --model %q", got)
	}
}
