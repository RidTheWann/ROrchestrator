package router

import (
	"strings"
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/config"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
)

func TestClassifyActionRequestsEnglishIndonesian(t *testing.T) {
	for _, c := range []struct {
		task string
		typ  string
	}{
		// A greeting followed by a request is the request.
		{"hi fix login bug", TypeBugfix},
		{"halo perbaiki bug login", TypeBugfix},
		{"hello, add a --json flag", TypeFeature},
		{"halo", TypeQuestion},
		{"thanks a lot!", TypeQuestion},
		{"terima kasih banyak", TypeQuestion},
		// A question that asks for an action is an edit request.
		{"Can you fix this bug?", TypeBugfix},
		{"Could you please add a --verbose flag?", TypeFeature},
		{"Apakah bisa perbaiki bug ini?", TypeBugfix},
		{"Bisakah kamu tambahkan validasi input?", TypeFeature},
		{"Tolong perbaiki error di parser", TypeBugfix},
		// Real questions stay read-only.
		{"Apakah fungsi ini sudah benar?", TypeQuestion},
		{"Where is Add implemented?", TypeQuestion},
		{"What does the fix command do?", TypeQuestion},
		{"Can you explain how Add works?", TypeQuestion},
		{"fungsi ini buat apa?", TypeQuestion},
		// Indonesian base verbs are change requests.
		{"buat fungsi export csv", TypeFeature},
		{"tulis handler baru untuk upload?", TypeFeature},
		{"refaktor modul router?", TypeFeature},
		{"modifikasi validasi input?", TypeFeature},
		{"edit konfigurasi default?", TypeFeature},
	} {
		got := Classify(c.task, 1)
		if got.Type != c.typ {
			t.Errorf("Classify(%q) = %s (%v), want %s", c.task, got.Type, got.Signals, c.typ)
		}
	}
}

func TestContainsWordBoundaries(t *testing.T) {
	for _, c := range []struct {
		s, w string
		want bool
	}{
		{"update the author field", "auth", false},
		{"fix the auth flow", "auth", true},
		{"fix authentication", "authenticat*", true},
		{"add address parsing", "add", true},
		{"parse the address", "add", false},
		{"it fixes the crash", "fix", true},
		{"it fixed the crash", "fix", true},
		{"prefix handling", "fix", false},
		{"tambahkan validasi", "tambah", true},
		{"report a vulnerability", "vulnerab*", true},
		{"update every file", "every ", true},
		{"token", "token", true},
		{"tokens expire", "token", true},
	} {
		if got := containsWord(c.s, c.w); got != c.want {
			t.Errorf("containsWord(%q, %q) = %v, want %v", c.s, c.w, got, c.want)
		}
	}
	if c := Classify("Update the author field in the changelog generator", 1); c.SecuritySensitive {
		t.Errorf("\"author\" read as auth: %+v", c)
	}
	for _, task := range []string{"Fix the authentication flow", "Fix the authorization check", "Fix OAuth2 callback", "Fix encryption of backups"} {
		if c := Classify(task, 1); !c.SecuritySensitive {
			t.Errorf("%q not security-sensitive: %+v", task, c)
		}
	}
}

// A bonus is withheld without comparable records even when a penalty
// offsets it.
func TestHistoryBonusWithheldWhenMixedWithPenalty(t *testing.T) {
	cfg := config.Default()
	cfg.Router.Collaboration = "off"
	cfg.Router.ProviderSelection.History.Enabled = true
	cfg.Router.ProviderSelection.History.MinObservations = 5
	provs := both()
	// claude: high success rate (+5) but a recent failure streak (-10);
	// antigravity: no record, so no comparison.
	provs[0].History = &ProviderHistory{Observations: 20, Successes: 18, RecentFailureStreak: 3}
	d, err := Route(Input{Task: "Add a --json flag to the stats command", Providers: provs, Config: cfg})
	if err != nil {
		t.Fatal(err)
	}
	total := 0
	for _, c := range d.ProviderReport.Candidates {
		if c.Provider != "claude" {
			continue
		}
		for _, f := range c.ScoreBreakdown {
			if f.Source == "history" {
				if f.Delta > 0 {
					t.Fatalf("bonus applied without a comparable record: %+v", c.ScoreBreakdown)
				}
				total += f.Delta
			}
		}
	}
	if total != -10 {
		t.Fatalf("history adjustment = %d, want -10 (penalty only)", total)
	}
}

// The success rate of the task type being routed replaces the overall
// rate once it has enough observations.
func TestTaskTypeHistory(t *testing.T) {
	cfg := config.Default()
	cfg.Router.Collaboration = "off"
	cfg.Router.ProviderSelection.History.Enabled = true
	cfg.Router.ProviderSelection.History.MinObservations = 5
	provs := []Availability{
		{Name: "claude", Installed: true, Enabled: true, Auth: provider.AuthOK, Capabilities: fullCaps(),
			History: &ProviderHistory{Observations: 20, Successes: 19, TaskObservations: 6, TaskSuccesses: 1}},
		{Name: "antigravity", Installed: true, Enabled: true, Auth: provider.AuthOK, Capabilities: fullCaps(),
			History: &ProviderHistory{Observations: 20, Successes: 19, TaskObservations: 6, TaskSuccesses: 6}},
	}
	d, err := Route(Input{Task: "Add a --json flag to the stats command", Providers: provs, Config: cfg})
	if err != nil {
		t.Fatal(err)
	}
	if d.Primary != "antigravity" {
		t.Fatalf("task-type history ignored: primary %s (%+v)", d.Primary, d.ProviderReport.Candidates)
	}
	found := false
	for _, c := range d.ProviderReport.Candidates {
		for _, f := range c.ScoreBreakdown {
			found = found || strings.Contains(f.Reason, "feature execution success rate")
		}
	}
	if !found {
		t.Fatalf("task-type rate not explained: %+v", d.ProviderReport.Candidates)
	}
}
