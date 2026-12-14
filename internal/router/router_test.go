package router

import (
	"errors"
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/config"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
)

func both() []Availability {
	return []Availability{
		{Name: "claude", Installed: true, Enabled: true, Auth: provider.AuthOK},
		{Name: "antigravity", Installed: true, Enabled: true, Auth: provider.AuthUnknown},
	}
}

func TestClassify(t *testing.T) {
	cases := []struct{ task, typ, risk string }{
		{"How does the session manager persist state?", TypeQuestion, Low},
		{"Fix the crash when the config file is empty", TypeBugfix, Low},
		{"Add a --json flag to the stats command", TypeFeature, Low},
		{"Refactor the payment module into smaller packages across the codebase", TypeRefactor, High},
		{"Fix token validation in the OAuth login flow", TypeBugfix, High},
		{"Propose an architecture for plugin providers", TypeArchitecture, Low},
		{"Update the README installation section", TypeDocs, Low},
		{"Review the current changes", TypeReview, Low},
		{"Where is Add implemented?", TypeQuestion, Low},
		{"Can you add a --verbose flag?", TypeFeature, Low},
		{"How does the login token refresh work?", TypeQuestion, Low},
	}
	for _, c := range cases {
		got := Classify(c.task, 2)
		if got.Type != c.typ || got.Risk != c.risk {
			t.Errorf("Classify(%q) = %s/%s (%v), want %s/%s", c.task, got.Type, got.Risk, got.Signals, c.typ, c.risk)
		}
	}
	if Classify("add address parsing", 1).Signals[0] != `keyword "add" → feature` {
		t.Error("word boundary")
	}
	if Classify("Rewrite the entire storage layer", 20).Complexity != High {
		t.Error("complexity")
	}
}

func TestRouteSingleProviderByDefault(t *testing.T) {
	cfg := config.Default()
	d, err := Route(Input{Task: "Add a --json flag to the stats command", Providers: both(), Config: cfg})
	if err != nil {
		t.Fatal(err)
	}
	if d.Primary != "claude" || d.Review || d.Permission != provider.PermEdit || d.Role != "implement" {
		t.Fatalf("%+v", d)
	}
	if d.BudgetTokens >= cfg.Context.BudgetTokens {
		t.Fatalf("low complexity should use a reduced budget: %d", d.BudgetTokens)
	}
}

func TestRouteSecurityAddsCrossReview(t *testing.T) {
	d, err := Route(Input{Task: "Fix password hashing in the login handler", Providers: both(), Config: config.Default()})
	if err != nil {
		t.Fatal(err)
	}
	if !d.Review || d.Reviewer != "antigravity" {
		t.Fatalf("%+v", d)
	}
	cfg := config.Default()
	cfg.Review.CrossReview = "off"
	d, _ = Route(Input{Task: "Fix password hashing in the login handler", Providers: both(), Config: cfg})
	if d.Review {
		t.Fatal("review must be off when configured off")
	}
}

func TestRouteModes(t *testing.T) {
	cfg := config.Default()
	d, err := Route(Input{Task: "fix bug", Agent: "antigravity", Providers: both(), Config: cfg})
	if err != nil || d.Primary != "antigravity" {
		t.Fatalf("%+v %v", d, err)
	}
	if _, err := Route(Input{Task: "fix bug", Mode: config.ModeManual, Providers: both(), Config: cfg}); err == nil {
		t.Fatal("manual without agent must fail")
	}
	d, _ = Route(Input{Task: "fix bug", Mode: config.ModeCrossReview, Providers: both(), Config: cfg})
	if !d.Review || d.Reviewer != "antigravity" {
		t.Fatalf("%+v", d)
	}
	only := []Availability{{Name: "antigravity", Installed: true, Enabled: true, Auth: provider.AuthOK}, {Name: "claude", Installed: false, Enabled: true}}
	d, _ = Route(Input{Task: "fix bug", Mode: config.ModeCrossReview, Providers: only, Config: cfg})
	if d.Primary != "antigravity" || d.Reviewer != "antigravity" {
		t.Fatalf("%+v", d)
	}
	if _, err := Route(Input{Task: "x", Agent: "claude", Providers: only, Config: cfg}); !errors.Is(err, ErrNoProvider) {
		t.Fatal("unavailable explicit agent must fail")
	}
	none := []Availability{{Name: "claude", Installed: true, Enabled: true, Auth: provider.AuthMissing}}
	if _, err := Route(Input{Task: "x", Providers: none, Config: cfg}); !errors.Is(err, ErrNoProvider) {
		t.Fatal("unauthenticated provider must not be routed")
	}
}

func TestRouteQuestionIsReadOnly(t *testing.T) {
	d, _ := Route(Input{Task: "Where is the retry logic implemented?", Providers: both(), Config: config.Default()})
	if d.Permission != provider.PermReadOnly || d.Role != "answer" || d.Review {
		t.Fatalf("%+v", d)
	}
}
