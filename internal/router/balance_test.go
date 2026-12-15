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

func TestNeutralTasksAlternateByLoad(t *testing.T) {
	cfg := config.Default()
	cfg.Router.Collaboration = "off"
	provs := both()
	task := "Add a --json flag to the stats command" // feature, normal: no preferred provider
	provs[0].RecentRuns, provs[1].RecentRuns = 1, 0
	d, _ := Route(Input{Task: task, Providers: provs, Config: cfg})
	if d.Primary != "antigravity" || !strings.Contains(strings.Join(d.Reasons, "\n"), "fewest recent runs") {
		t.Fatalf("1/0: %s %v", d.Primary, d.Reasons)
	}
	provs[0].RecentRuns, provs[1].RecentRuns = 1, 2
	if d, _ := Route(Input{Task: task, Providers: provs, Config: cfg}); d.Primary != "claude" {
		t.Fatalf("1/2: %s", d.Primary)
	}
	// A task with a built-in preference is not moved by the neutral bonus.
	provs[0].RecentRuns, provs[1].RecentRuns = 3, 0
	if d, _ := Route(Input{Task: "Refactor the payment module into smaller packages across the codebase", Providers: provs, Config: cfg}); d.Primary != "claude" {
		t.Fatalf("complex task moved: %s", d.Primary)
	}
	// Nor is a configured preference.
	cfg.Router.ProviderSelection.TaskPreferences = map[string]string{TypeFeature: "claude"}
	if d, _ := Route(Input{Task: task, Providers: provs, Config: cfg}); d.Primary != "claude" {
		t.Fatalf("preference ignored: %s", d.Primary)
	}
	// A provider that keeps failing does not get neutral work.
	cfg = config.Default()
	cfg.Router.Collaboration = "off"
	provs = both()
	provs[0].RecentRuns = 4
	provs[1].History = &ProviderHistory{Observations: 6, Successes: 2, Errors: 4, RecentFailureStreak: 3}
	provs[0].History = &ProviderHistory{Observations: 6, Successes: 6}
	if d, _ := Route(Input{Task: task, Providers: provs, Config: cfg}); d.Primary != "claude" {
		t.Fatalf("failing provider chosen: %s", d.Primary)
	}
}

func TestHistoryBonusNeedsComparableRecords(t *testing.T) {
	cfg := config.Default()
	cfg.Router.Collaboration = "off"
	provs := both()
	// claude: many good runs; antigravity: never observed, same load.
	provs[0].History = &ProviderHistory{Observations: 8, Successes: 8, VerifiedRuns: 6, VerificationPasses: 6}
	provs[0].RecentRuns, provs[1].RecentRuns = 8, 0
	d, _ := Route(Input{Task: "Add a --json flag to the stats command", Providers: provs, Config: cfg})
	if d.Primary != "antigravity" {
		t.Fatalf("history bonus kept the first provider: %s %v", d.Primary, d.Reasons)
	}
	for _, c := range d.ProviderReport.Candidates {
		for _, f := range c.ScoreBreakdown {
			if f.Source == "history" && f.Delta > 0 {
				t.Fatalf("bonus applied without a comparable record: %+v", c)
			}
		}
	}
	// Penalties still apply.
	provs[0].History = &ProviderHistory{Observations: 8, Successes: 2, RecentFailureStreak: 3}
	provs[0].RecentRuns = 0
	d, _ = Route(Input{Task: "Explain the session manager", Providers: provs, Config: cfg})
	pen := false
	for _, c := range d.ProviderReport.Candidates {
		for _, f := range c.ScoreBreakdown {
			pen = pen || (c.Provider == "claude" && f.Source == "history" && f.Delta < 0)
		}
	}
	if !pen {
		t.Fatalf("history penalty dropped: %+v", d.ProviderReport.Candidates)
	}
}

func TestClassifyIndonesianScopeAndRisk(t *testing.T) {
	for _, c := range []struct{ task, typ, profile string }{
		{"tinjau perubahan di modul pembayaran", TypeReview, ""},
		{"rancang arsitektur plugin untuk provider baru", TypeArchitecture, ProfileCritical},
		{"perbaiki validasi kata sandi di halaman masuk", TypeBugfix, ProfileComplex},
		{"perbaiki kebocoran memori di worker", TypeBugfix, ProfileComplex},
		{"tulis ulang seluruh modul export agar lebih cepat", TypeFeature, ""},
		{"buatkan analisis menyeluruh untuk modul router", TypeFeature, ProfileExtreme},
	} {
		got := Classify(c.task, 0)
		if got.Type != c.typ || (c.profile != "" && got.Profile != c.profile) {
			t.Errorf("Classify(%q) = %s/%s (%v), want %s/%s", c.task, got.Type, got.Profile, got.Signals, c.typ, c.profile)
		}
	}
	if c := Classify("perbaiki validasi kata sandi di halaman masuk", 0); !c.SecuritySensitive {
		t.Errorf("Indonesian security keyword missed: %+v", c)
	}
	if c := Classify("tulis ulang seluruh modul export agar lebih cepat", 0); c.Complexity == Low {
		t.Errorf("Indonesian scope keyword missed: %+v", c)
	}
}
