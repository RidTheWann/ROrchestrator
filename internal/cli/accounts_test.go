package cli

import (
	"encoding/json"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/provider/providertest"
)

func decodeAny(t *testing.T, r result, v any) {
	t.Helper()
	if err := json.Unmarshal([]byte(r.stdout), v); err != nil {
		t.Fatalf("invalid JSON (%v):\n%s\nstderr: %s", err, r.stdout, r.stderr)
	}
}

type listed struct {
	Accounts []struct {
		ID         string `json:"id"`
		Provider   string `json:"provider"`
		PlanLabel  string `json:"plan_label"`
		Isolation  string `json:"isolation"`
		Default    bool   `json:"default"`
		Active     bool   `json:"active"`
		Auth       string `json:"auth"`
		ProfileDir string `json:"profile_dir"`
	} `json:"accounts"`
}

func TestAccountsLifecycleCLI(t *testing.T) {
	p := newProject(t, "success")
	noLeak := func(r result) {
		t.Helper()
		if strings.Contains(r.stdout+r.stderr, "secret@example.com") {
			t.Fatalf("account e-mail leaked:\n%s\n%s", r.stdout, r.stderr)
		}
	}

	r := p.rorch(t, "accounts", "--help")
	if r.code != ExitOK || !strings.Contains(r.stdout, "accounts add claude") {
		t.Fatalf("help: %+v", r)
	}
	r = p.rorch(t, "accounts", "list")
	if r.code != ExitOK || !strings.Contains(r.stdout, "No accounts registered") {
		t.Fatalf("empty list: %+v", r)
	}
	for _, args := range [][]string{
		{"accounts", "add", "claude", "claude-max-1", "--plan", "Max", "--no-login", "--yes"},
		{"accounts", "add", "claude", "claude-max-2", "--plan", "Max", "--no-login", "--yes"},
		{"accounts", "add", "claude", "claude-pro-1", "--plan", "Pro", "--no-login", "--yes"},
		{"accounts", "add", "antigravity", "--plan", "Pro", "--yes"},
	} {
		r = p.rorch(t, args...)
		if r.code != ExitOK {
			t.Fatalf("%v: %+v", args, r)
		}
		noLeak(r)
	}
	// Antigravity supports one native account: a second profile is refused.
	for _, args := range [][]string{
		{"accounts", "add", "antigravity", "agy-pro-2", "--plan", "Pro", "--yes"},
		{"accounts", "add", "antigravity", "--yes"},
	} {
		r = p.rorch(t, args...)
		if r.code == ExitOK || !strings.Contains(r.stderr, "not supported") {
			t.Fatalf("%v accepted: %+v", args, r)
		}
	}
	r = p.rorch(t, "accounts", "add", "claude", "Bad ID", "--yes", "--no-login")
	if r.code == ExitOK {
		t.Fatal("invalid ID accepted")
	}

	var l listed
	r = p.rorch(t, "accounts", "list", "--json")
	decodeAny(t, r, &l)
	if len(l.Accounts) != 4 {
		t.Fatalf("accounts %+v", l.Accounts)
	}
	byID := map[string]int{}
	for i, a := range l.Accounts {
		byID[a.ID] = i
	}
	max1, max2, agy1 := l.Accounts[byID["claude-max-1"]], l.Accounts[byID["claude-max-2"]], l.Accounts[byID["default"]]
	if !max1.Default || max1.Isolation != "config-dir" || max1.ProfileDir == "" || max1.PlanLabel != "Max" {
		t.Fatalf("claude-max-1 %+v", max1)
	}
	if agy1.ID != "default" || !agy1.Default || agy1.Isolation != "native" || agy1.Provider != "antigravity" {
		t.Fatalf("antigravity profile %+v", agy1)
	}
	// Profiles live in the user config dir, never in the project.
	if strings.HasPrefix(max1.ProfileDir, p.root) {
		t.Fatalf("profile inside the project: %s", max1.ProfileDir)
	}
	if _, err := os.Stat(filepath.Join(p.root, ".rorch", "accounts")); err == nil {
		t.Fatal("account data written into the project")
	}

	// Fresh status: isolated Claude profiles are not signed in yet.
	r = p.rorch(t, "accounts", "status", "--json")
	noLeak(r)
	decodeAny(t, r, &l)
	for _, a := range l.Accounts {
		switch a.ID {
		case "claude-max-1", "claude-max-2", "claude-pro-1":
			if a.Auth != "unauthenticated" {
				t.Fatalf("%s should be UNAUTHENTICATED, got %s", a.ID, a.Auth)
			}
		case "default":
			if a.Auth != "authenticated" {
				t.Fatalf("antigravity default auth %s", a.Auth)
			}
		}
	}
	// Sign in claude-max-2 the way the fake CLI's `auth login` would.
	if err := os.WriteFile(filepath.Join(max2.ProfileDir, ".fake-login"), []byte("ok"), 0o600); err != nil {
		t.Fatal(err)
	}
	r = p.rorch(t, "accounts", "status", "claude-max-2")
	if r.code != ExitOK || !strings.Contains(r.stdout, "AUTHENTICATED") {
		t.Fatalf("status after login: %+v", r)
	}
	noLeak(r)

	// Antigravity sign-in is manual: ROrchestrator only checks and instructs.
	t.Setenv("FAKE_SCENARIO", "logged_out")
	r = p.rorch(t, "accounts", "login", "default")
	t.Setenv("FAKE_SCENARIO", "success")
	if r.code != ExitOK || !strings.Contains(r.stdout, "NOT AUTHENTICATED") || !strings.Contains(r.stdout, "agy login") {
		t.Fatalf("login default: %+v", r)
	}
	r = p.rorch(t, "accounts", "status")
	for _, want := range []string{"GOOGLE ANTIGRAVITY", "Single Native Account", "NOT SUPPORTED", "Profile        : default"} {
		if !strings.Contains(r.stdout, want) {
			t.Fatalf("antigravity panel missing %q:\n%s", want, r.stdout)
		}
	}

	// RO --account pins the run to that account's profile.
	r = runRO(t, "-C", p.root, "--account", "claude-max-2", "--json", "Explain how Add works in calc.go?")
	if r.code != ExitOK {
		t.Fatalf("RO --account: %+v", r)
	}
	m := decode(t, r)
	if m["account"] != "claude-max-2" {
		t.Fatalf("report account %v", m["account"])
	}
	var task *providertest.Record
	recs := providertest.ReadRecords(t, p.rec)
	for i := range recs {
		if len(recs[i].Args) > 0 && recs[i].Args[0] != "auth" && recs[i].Args[0] != "login" && recs[i].Args[0] != "--version" && recs[i].Args[0] != "--help" {
			task = &recs[i]
		}
	}
	if task == nil || task.ConfigDir != max2.ProfileDir {
		t.Fatalf("task not run in claude-max-2's profile: %+v", task)
	}
	// A signed-out account is refused, not silently replaced.
	r = runRO(t, "-C", p.root, "--account", "claude-max-1", "Explain how Add works in calc.go?")
	if r.code == ExitOK {
		t.Fatalf("run with signed-out account succeeded: %+v", r)
	}
	r = p.rorch(t, "run", "--account", "nope", "Explain Add?")
	if r.code == ExitOK {
		t.Fatal("unknown account accepted")
	}

	// Per-account stats.
	r = p.rorch(t, "stats", "--accounts", "--json")
	if r.code != ExitOK || !strings.Contains(r.stdout, `"account_id": "claude-max-2"`) {
		t.Fatalf("stats --accounts: %+v", r)
	}
	r = p.rorch(t, "stats", "--account", "claude-max-2", "--quota")
	if r.code != ExitOK || !strings.Contains(r.stdout, "claude-max-2") || !strings.Contains(r.stdout, "Quota: N/A") {
		t.Fatalf("stats --account --quota: %+v", r)
	}

	// use / default / disable.
	r = p.rorch(t, "accounts", "use", "claude-max-2")
	if r.code != ExitOK || !strings.Contains(r.stdout, "Existing conversations keep their own account") {
		t.Fatalf("use: %+v", r)
	}
	r = p.rorch(t, "accounts", "default", "claude-pro-1")
	if r.code != ExitOK {
		t.Fatalf("default: %+v", r)
	}
	r = p.rorch(t, "accounts", "disable", "claude-pro-1")
	if r.code != ExitOK {
		t.Fatalf("disable: %+v", r)
	}
	r = p.rorch(t, "accounts", "use", "claude-pro-1")
	if r.code == ExitOK {
		t.Fatal("used a disabled account")
	}

	// Quota dashboard: Claude N/A with the dashboard link; old agy explained; not-isolated never measured.
	r = p.rorch(t, "quota", "--all", "--json")
	if r.code != ExitOK {
		t.Fatalf("quota: %+v", r)
	}
	if !strings.Contains(r.stdout, "https://claude.ai/settings/usage") || !strings.Contains(r.stdout, "1.5.22") || !strings.Contains(r.stdout, `"level": "UNSUPPORTED"`) {
		t.Fatalf("quota json:\n%s", r.stdout)
	}
	r = p.rorch(t, "quota", "--provider", "claude")
	if r.code != ExitOK || !strings.Contains(r.stdout, "RORCHESTRATOR USAGE") || !strings.Contains(r.stdout, "N/A") || strings.Contains(r.stdout, "ANTIGRAVITY") {
		t.Fatalf("quota human:\n%s", r.stdout)
	}

	// Doctor.
	r = p.rorch(t, "accounts", "doctor", "--json")
	if r.code != ExitOK || !strings.Contains(r.stdout, "multi-account NOT SUPPORTED") {
		t.Fatalf("doctor: %+v", r)
	}

	// Remove: confirmation required off-terminal; profile kept unless asked.
	r = p.rorch(t, "accounts", "remove", "claude-max-2")
	if r.code != ExitUsage {
		t.Fatalf("remove without confirmation: %+v", r)
	}
	r = p.rorch(t, "accounts", "remove", "default", "--delete-profile", "--yes")
	if r.code != ExitUsage {
		t.Fatalf("native account has no profile to delete: %+v", r)
	}
	r = p.rorch(t, "accounts", "remove", "claude-max-2", "--yes")
	if r.code != ExitOK || !strings.Contains(r.stdout, "Profile kept") {
		t.Fatalf("remove: %+v", r)
	}
	if _, err := os.Stat(filepath.Join(max2.ProfileDir, ".fake-login")); err != nil {
		t.Fatal("profile deleted without --delete-profile")
	}
	r = p.rorch(t, "accounts", "remove", "claude-max-1", "--delete-profile", "--yes")
	if r.code != ExitOK || !strings.Contains(r.stdout, "Profile directory deleted") {
		t.Fatalf("remove --delete-profile: %+v", r)
	}
	if _, err := os.Stat(max1.ProfileDir); !os.IsNotExist(err) {
		t.Fatal("profile not deleted")
	}
	// The removed account's conversation is orphaned and reported by doctor.
	r = p.rorch(t, "accounts", "doctor")
	if r.code != ExitOK || !strings.Contains(r.stdout, "Orphaned sessions") {
		t.Fatalf("doctor orphan report:\n%s", r.stdout)
	}
	for _, rec := range providertest.ReadRecords(t, p.rec) {
		if len(rec.Args) > 0 && (rec.Args[0] == "logout" || (rec.Args[0] == "login" && len(rec.Args) == 1)) {
			t.Fatalf("ROrchestrator ran %v", rec.Args)
		}
	}
}

func runRO(t *testing.T, args ...string) result {
	t.Helper()
	devnull, err := os.Open(os.DevNull)
	if err != nil {
		t.Fatal(err)
	}
	defer devnull.Close()
	var out, errb strings.Builder
	a := &App{Stdout: &out, Stderr: &errb, Stdin: devnull, ROMode: true}
	code := a.Run(args)
	return result{code: code, stdout: out.String(), stderr: errb.String()}
}
