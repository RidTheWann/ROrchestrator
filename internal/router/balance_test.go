package router

import (
	"strings"
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/config"
)

func TestBalancedRoutingSpreadsTaskTypes(t *testing.T) {
	cfg := config.Default()
	for task, want := range map[string]string{
		"How does the session manager persist state?":                           "antigravity",
		"Update the README installation section":                                "antigravity",
		"Fix token validation in the OAuth login flow":                          "claude",
		"Refactor the payment module into smaller packages across the codebase": "claude",
	} {
		d, err := Route(Input{Task: task, Providers: both(), Config: cfg})
		if err != nil || d.Primary != want {
			t.Errorf("%q → %s (%v), want %s", task, d.Primary, err, want)
		}
	}
	// A configured preference replaces the built-in one.
	cfg.Router.ProviderSelection.TaskPreferences = map[string]string{TypeQuestion: "claude"}
	if d, _ := Route(Input{Task: "How does the session manager persist state?", Providers: both(), Config: cfg}); d.Primary != "claude" {
		t.Errorf("preference ignored: %s", d.Primary)
	}
	// Off: the old priority order decides.
	cfg = config.Default()
	cfg.Router.ProviderSelection.Balance = false
	if d, _ := Route(Input{Task: "How does the session manager persist state?", Providers: both(), Config: cfg}); d.Primary != "claude" {
		t.Errorf("balance off: %s", d.Primary)
	}
}

func TestBalancedRoutingLoad(t *testing.T) {
	cfg := config.Default()
	cfg.Router.Collaboration = "off"
	provs := both()
	task := "Add a --json flag to the stats command"
	if d, _ := Route(Input{Task: task, Providers: provs, Config: cfg}); d.Primary != "claude" {
		t.Fatalf("no history: %s", d.Primary)
	}
	provs[0].RecentRuns, provs[1].RecentRuns = 8, 2
	d, _ := Route(Input{Task: task, Providers: provs, Config: cfg})
	if d.Primary != "antigravity" || !strings.Contains(strings.Join(d.Reasons, "\n"), "load balance: claude handled 8 of the last 10 runs") {
		t.Fatalf("load: %s %v", d.Primary, d.Reasons)
	}
	provs[0].RecentRuns, provs[1].RecentRuns = 5, 5
	if d, _ := Route(Input{Task: task, Providers: provs, Config: cfg}); d.Primary != "claude" {
		t.Fatalf("even load: %s", d.Primary)
	}
}

func TestCollaborationOnComplexChanges(t *testing.T) {
	cfg := config.Default()
	d, err := Route(Input{Task: "Refactor the payment module into smaller packages across the codebase", Providers: both(), Config: cfg})
	if err != nil || !d.Collaborate || d.Partner != "antigravity" || d.Reviewer != "antigravity" || !d.Review {
		t.Fatalf("%+v %v", d, err)
	}
	// Small changes, questions, explicit providers and a single provider: none.
	for _, in := range []Input{
		{Task: "Add a --json flag to the stats command", Providers: both(), Config: cfg},
		{Task: "How does the session manager persist state?", Providers: both(), Config: cfg},
		{Task: "Refactor the payment module into smaller packages across the codebase", Agent: "claude", Providers: both(), Config: cfg},
		{Task: "Refactor the payment module into smaller packages across the codebase", Providers: both()[:1], Config: cfg},
	} {
		if d, _ := Route(in); d.Collaborate {
			t.Errorf("%q (agent %q, %d providers) collaborates", in.Task, in.Agent, len(in.Providers))
		}
	}
	cfg.Router.Collaboration = "always"
	if d, _ := Route(Input{Task: "Add a --json flag to the stats command", Providers: both(), Config: cfg}); !d.Collaborate {
		t.Fatal("always: no collaboration")
	}
}

func TestClassifyIndonesianAndSmallTalk(t *testing.T) {
	for task, want := range map[string]string{
		"halo":                                   TypeQuestion,
		"terima kasih banyak ya":                 TypeQuestion,
		"Thanks!":                                TypeQuestion,
		"apa itu UGC di roblox?":                 TypeQuestion,
		"jelaskan file main.go":                  TypeQuestion,
		"kenapa export.py error?":                TypeQuestion,
		"buatkan fungsi tambah di calc.go":       TypeFeature,
		"bikin script blender untuk export fbx":  TypeFeature,
		"tolong perbaiki error di export.py":     TypeBugfix,
		"rapikan kode di main.go":                TypeRefactor,
		"Hello world program in Go":              TypeFeature,
		"hi can you add a login page to the app": TypeFeature,
	} {
		if got := Classify(task, 0).Type; got != want {
			t.Errorf("Classify(%q) = %s, want %s", task, got, want)
		}
	}
	if p := Classify("halo", 0).Profile; p != ProfileSimple {
		t.Fatalf("small talk profile %s", p)
	}
}
