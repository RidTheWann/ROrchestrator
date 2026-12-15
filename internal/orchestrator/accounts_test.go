package orchestrator

import (
	"context"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/account"
	"github.com/RidTheWann/ROrchestrator/internal/metrics"
	"github.com/RidTheWann/ROrchestrator/internal/provider/providertest"
	"github.com/RidTheWann/ROrchestrator/internal/quota"
	"github.com/RidTheWann/ROrchestrator/internal/session"
)

// addClaudeAccount registers a config-dir Claude account and, when signedIn,
// marks its profile as signed in the way the fake CLI's `auth login` does.
func addClaudeAccount(t *testing.T, eng *Engine, id string, signedIn bool) *account.Account {
	t.Helper()
	if eng.Accounts == nil {
		t.Fatal("account registry not opened")
	}
	a, err := eng.Accounts.Add(account.AddOptions{Provider: "claude", ID: id, PlanLabel: "Max"})
	if err != nil {
		t.Fatal(err)
	}
	if signedIn {
		dir, err := eng.Accounts.ProfileDir(a)
		if err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(filepath.Join(dir, ".fake-login"), []byte("ok"), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	return a
}

func TestRunUsesAccountProfileAndStampsIdentity(t *testing.T) {
	e := setup(t, "success")
	t.Setenv("FAKE_RATE_LIMIT", "1")
	eng := e.engine(t)
	a := addClaudeAccount(t, eng, "claude-max-1", true)

	rep, err := eng.Run(context.Background(), RunOptions{Task: "Explain how Add works in calc.go?"})
	if err != nil {
		t.Fatalf("%v (warnings %v)", err, rep.Warnings)
	}
	if rep.Account != "claude-max-1" {
		t.Fatalf("report account %q", rep.Account)
	}
	recs := providertest.ReadRecords(t, e.rec)
	var task *providertest.Record
	for i := range recs {
		if len(recs[i].Args) > 0 && recs[i].Args[0] != "auth" {
			task = &recs[i]
		}
	}
	if task == nil {
		t.Fatalf("no task invocation recorded: %+v", recs)
	}
	if want, _ := eng.Accounts.ProfileDir(a); task.ConfigDir != want {
		t.Fatalf("CLAUDE_CONFIG_DIR = %q, want %q", task.ConfigDir, want)
	}
	if len(task.CredentialEnv) != 0 {
		t.Fatalf("credential variables leaked into an isolated profile: %v", task.CredentialEnv)
	}
	sessions, _ := session.Open(e.root).List()
	if len(sessions) != 1 || sessions[0].AccountID != "claude-max-1" {
		t.Fatalf("session account not stamped: %+v", sessions)
	}
	ms, _ := metrics.Load(e.root)
	if len(ms) != 1 || ms[0].AccountID != "claude-max-1" {
		t.Fatalf("metrics account not stamped: %+v", ms)
	}
	// The observed rate_limit_event becomes a quota snapshot for this account.
	snaps := eng.Quota.Cached(quota.Target{Provider: "claude", Account: a}).Snapshots
	if len(snaps) == 0 || snaps[0].UsedPct == nil || *snaps[0].UsedPct < 41.9 || *snaps[0].UsedPct > 42.1 {
		t.Fatalf("rate limit not recorded as quota: %+v", snaps)
	}
	if snaps[0].Source != quota.SourceClaudeRateLimit {
		t.Fatalf("source %q", snaps[0].Source)
	}
}

func TestContinueNeverResumesAcrossAccounts(t *testing.T) {
	e := setup(t, "success")
	eng := e.engine(t)
	addClaudeAccount(t, eng, "claude-max-1", true)
	addClaudeAccount(t, eng, "claude-max-2", true)

	if _, err := eng.Run(context.Background(), RunOptions{Task: "Explain how Add works in calc.go?"}); err != nil {
		t.Fatal(err)
	}
	// Same account: continues the conversation.
	if _, err := eng.Run(context.Background(), RunOptions{Task: "Explain how Add in calc.go handles overflow?", Continue: true}); err != nil {
		t.Fatal(err)
	}
	// Different account: a fresh conversation, never --resume of max-1's id.
	rep, err := eng.Run(context.Background(), RunOptions{Task: "Explain how Add in calc.go handles negatives?", Continue: true, Account: "claude-max-2"})
	if err != nil {
		t.Fatal(err)
	}
	if rep.Account != "claude-max-2" {
		t.Fatalf("account %q", rep.Account)
	}
	var tasks []providertest.Record
	for _, r := range providertest.ReadRecords(t, e.rec) {
		if len(r.Args) > 0 && r.Args[0] != "auth" {
			tasks = append(tasks, r)
		}
	}
	if len(tasks) != 3 {
		t.Fatalf("expected 3 task calls, got %d", len(tasks))
	}
	if !strings.Contains(strings.Join(tasks[1].Args, " "), "--resume") {
		t.Fatalf("same-account continue did not resume: %v", tasks[1].Args)
	}
	if strings.Contains(strings.Join(tasks[2].Args, " "), "--resume") {
		t.Fatalf("resumed a conversation across accounts: %v", tasks[2].Args)
	}
	if !strings.HasSuffix(tasks[2].ConfigDir, filepath.Join("claude", "claude-max-2")) {
		t.Fatalf("wrong profile for explicit account: %q", tasks[2].ConfigDir)
	}
}

func TestExplicitSessionFromOtherAccountRefused(t *testing.T) {
	e := setup(t, "success")
	eng := e.engine(t)
	addClaudeAccount(t, eng, "claude-max-1", true)
	addClaudeAccount(t, eng, "claude-max-2", true)
	rep, err := eng.Run(context.Background(), RunOptions{Task: "Explain how Add works in calc.go?"})
	if err != nil {
		t.Fatal(err)
	}
	_, err = eng.Run(context.Background(), RunOptions{Task: "and subtraction?", SessionID: rep.Session, Account: "claude-max-2"})
	if err == nil || !strings.Contains(err.Error(), "claude-max-1") {
		t.Fatalf("expected cross-account resume refusal, got %v", err)
	}
}

func TestLegacySessionBelongsToNativeLogin(t *testing.T) {
	e := setup(t, "success")
	eng := e.engine(t)
	// A v0.7 conversation: no account recorded.
	if _, err := eng.Run(context.Background(), RunOptions{Task: "Explain how Add works in calc.go?"}); err != nil {
		t.Fatal(err)
	}
	sessions, _ := session.Open(e.root).List()
	if len(sessions) != 1 || sessions[0].AccountID != "" {
		t.Fatalf("native run must not stamp an account: %+v", sessions)
	}
	// Registering an isolated profile later must not adopt the legacy
	// conversation: it stays with the native login.
	addClaudeAccount(t, eng, "claude-max-1", true)
	if _, err := eng.Run(context.Background(), RunOptions{Task: "Explain how Add in calc.go handles overflow?", Continue: true}); err != nil {
		t.Fatal(err)
	}
	var tasks []providertest.Record
	for _, r := range providertest.ReadRecords(t, e.rec) {
		if len(r.Args) > 0 && r.Args[0] != "auth" {
			tasks = append(tasks, r)
		}
	}
	if len(tasks) != 2 || strings.Contains(strings.Join(tasks[1].Args, " "), "--resume") {
		t.Fatalf("legacy native session resumed under an isolated profile: %+v", tasks)
	}
	if tasks[0].ConfigDir != "" {
		t.Fatalf("native run received a profile dir: %q", tasks[0].ConfigDir)
	}
}

func TestOrphanedAccountSessionNotReassigned(t *testing.T) {
	e := setup(t, "success")
	eng := e.engine(t)
	addClaudeAccount(t, eng, "claude-max-1", true)
	addClaudeAccount(t, eng, "claude-max-2", true)
	rep, err := eng.Run(context.Background(), RunOptions{Task: "Explain how Add works in calc.go?"})
	if err != nil {
		t.Fatal(err)
	}
	if _, err := eng.Accounts.Remove("claude-max-1", false); err != nil {
		t.Fatal(err)
	}
	_, err = eng.Run(context.Background(), RunOptions{Task: "continue", SessionID: rep.Session})
	if err == nil || !strings.Contains(err.Error(), "orphaned") {
		t.Fatalf("expected orphaned-session error, got %v", err)
	}
}

func TestUnauthenticatedAccountIsNotUsable(t *testing.T) {
	e := setup(t, "success")
	eng := e.engine(t)
	addClaudeAccount(t, eng, "claude-max-1", false)
	rep, err := eng.Run(context.Background(), RunOptions{Task: "Explain how Add works in calc.go?", Account: "claude-max-1"})
	if err == nil {
		t.Fatalf("run with a signed-out profile must fail, got %+v", rep)
	}
	for _, r := range providertest.ReadRecords(t, e.rec) {
		if len(r.Args) > 0 && r.Args[0] != "auth" {
			t.Fatalf("task sent to an unauthenticated profile: %v", r.Args)
		}
	}
}

func TestDetectProvidersReportsAccount(t *testing.T) {
	e := setup(t, "success")
	eng := e.engine(t)
	addClaudeAccount(t, eng, "claude-max-1", true)
	sts := eng.DetectProviders(context.Background(), true)
	var found bool
	for _, s := range sts {
		if s.Name == "claude" {
			found = true
			if s.Account != "claude-max-1" || !s.Availability().Usable() {
				t.Fatalf("claude status %+v", s)
			}
		}
	}
	if !found {
		t.Fatal("claude missing")
	}
}
