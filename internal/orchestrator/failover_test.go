package orchestrator

import (
	"context"
	"errors"
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/config"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/router"
)

func testCaps() *provider.CapabilityProfile {
	return &provider.CapabilityProfile{
		Detected:       true,
		Headless:       true,
		StreamJSON:     true,
		ReadOnly:       true,
		Edit:           true,
		FullAccess:     true,
		Resume:         true,
		ModelSelection: true,
		Effort:         true,
	}
}

func TestClassifyFailureCategories(t *testing.T) {
	cases := []struct {
		name   string
		inv    Invocation
		ctxErr error
		want   FailureCategory
	}{
		{"unavailable before exec (not installed)", Invocation{Status: "error", err: provider.ErrNotInstalled, Error: "not found"}, nil, FailureUnavailableBeforeExec},
		{"unavailable before exec (unsupported)", Invocation{Status: "error", err: provider.ErrUnsupported, Error: "flag missing"}, nil, FailureUnavailableBeforeExec},
		{"auth sentinel", Invocation{Status: "error", err: provider.ErrAuth, Error: "please sign in"}, nil, FailureAuth},
		{"auth textual 401", Invocation{Status: "error", Error: "HTTP 401 Unauthorized"}, nil, FailureAuth},
		{"rate limit 429", Invocation{Status: "error", err: provider.ErrUnavailable, Error: "HTTP 429 Too Many Requests"}, nil, FailureRateLimitOrQuota},
		{"quota exceeded", Invocation{Status: "error", Error: "quota exceeded for this window"}, nil, FailureRateLimitOrQuota},
		{"temporary 503", Invocation{Status: "error", err: provider.ErrUnavailable, Error: "503 Service Unavailable"}, nil, FailureTemporary},
		{"temporary overloaded", Invocation{Status: "error", Error: "server overloaded (529)"}, nil, FailureTemporary},
		{"generic execution error", Invocation{Status: "error", err: provider.ErrExecution, Error: "unexpected JSON"}, nil, FailureTaskExecution},
		{"canceled", Invocation{Status: "canceled", Error: "context canceled"}, context.Canceled, FailureCanceled},
	}
	for _, tc := range cases {
		got, _ := ClassifyFailure(tc.inv, tc.ctxErr)
		if got != tc.want {
			t.Errorf("%s: ClassifyFailure = %q, want %q", tc.name, got, tc.want)
		}
	}
}

func TestPickFailoverProvider(t *testing.T) {
	cfg := config.Default()
	eng := &Engine{Cfg: cfg}
	bothUsable := []router.Availability{
		{Name: "claude", Installed: true, Enabled: true, Auth: provider.AuthOK, Capabilities: testCaps()},
		{Name: "antigravity", Installed: true, Enabled: true, Auth: provider.AuthOK, Capabilities: testCaps()},
	}

	unavailInv := Invocation{
		Provider: "claude",
		Status:   "error",
		Error:    "rate limit exceeded (429)",
		err:      provider.ErrUnavailable,
	}

	// Auto mode with retryable availability error fails over cleanly to backup provider.
	if got := eng.pickFailoverProvider(unavailInv, RunOptions{}, bothUsable, "claude"); got != "antigravity" {
		t.Fatalf("got %q, want antigravity", got)
	}

	// Textual rate-limit error even without ErrUnavailable sentinel still triggers failover.
	rateLimitInv := Invocation{Provider: "claude", Status: "error", Error: "HTTP 429 Too Many Requests"}
	if got := eng.pickFailoverProvider(rateLimitInv, RunOptions{}, bothUsable, "claude"); got != "antigravity" {
		t.Fatalf("rate-limit text got %q, want antigravity", got)
	}

	// Auth failure must NEVER silently fail over.
	authInv := Invocation{Provider: "claude", Status: "error", Error: "HTTP 401 Unauthorized", err: provider.ErrAuth}
	if got := eng.pickFailoverProvider(authInv, RunOptions{}, bothUsable, "claude"); got != "" {
		t.Fatalf("auth failure must not silently failover, got %q", got)
	}

	// Explicitly pinned --agent must NEVER silently fail over.
	if got := eng.pickFailoverProvider(unavailInv, RunOptions{Agent: "claude"}, bothUsable, "claude"); got != "" {
		t.Fatalf("pinned agent should not failover, got %q", got)
	}

	// Explicitly pinned --account must NEVER silently fail over.
	if got := eng.pickFailoverProvider(unavailInv, RunOptions{Account: "claude-max-1"}, bothUsable, "claude"); got != "" {
		t.Fatalf("pinned account should not failover, got %q", got)
	}

	// Resumed session must NEVER silently switch providers.
	if backup, _, _ := eng.selectFailover(unavailInv, RunOptions{}, router.Decision{}, bothUsable, "claude", true, nil); backup != "" {
		t.Fatalf("resumed session must not failover, got %q", backup)
	}

	// Non-retryable generic error must not fail over.
	genericErr := Invocation{Provider: "claude", Status: "error", Error: "syntax error in response", err: errors.New("boom")}
	if got := eng.pickFailoverProvider(genericErr, RunOptions{}, bothUsable, "claude"); got != "" {
		t.Fatalf("generic error should not failover, got %q", got)
	}

	// Disabled auto_failover must not fail over.
	cfgOff := config.Default()
	cfgOff.General.AutoFailover = false
	engOff := &Engine{Cfg: cfgOff}
	if got := engOff.pickFailoverProvider(unavailInv, RunOptions{}, bothUsable, "claude"); got != "" {
		t.Fatalf("disabled auto_failover got %q, want empty", got)
	}

	// Backup provider not signed in -> cannot fail over.
	oneUsable := []router.Availability{
		{Name: "claude", Installed: true, Enabled: true, Auth: provider.AuthOK, Capabilities: testCaps()},
		{Name: "antigravity", Installed: true, Enabled: true, Auth: provider.AuthMissing, Capabilities: testCaps()},
	}
	if got := eng.pickFailoverProvider(unavailInv, RunOptions{}, oneUsable, "claude"); got != "" {
		t.Fatalf("unauthenticated backup should not failover, got %q", got)
	}

	// Backup provider with unknown auth -> cannot fail over.
	unknownAuthBackup := []router.Availability{
		{Name: "claude", Installed: true, Enabled: true, Auth: provider.AuthOK, Capabilities: testCaps()},
		{Name: "antigravity", Installed: true, Enabled: true, Auth: provider.AuthUnknown, Capabilities: testCaps()},
	}
	if got := eng.pickFailoverProvider(unavailInv, RunOptions{}, unknownAuthBackup, "claude"); got != "" {
		t.Fatalf("unknown-auth backup should not failover, got %q", got)
	}

	// Backup provider with exhausted quota -> cannot fail over.
	exhaustedBackup := []router.Availability{
		{Name: "claude", Installed: true, Enabled: true, Auth: provider.AuthOK, Capabilities: testCaps()},
		{Name: "antigravity", Installed: true, Enabled: true, Auth: provider.AuthOK, Capabilities: testCaps(), QuotaLevel: router.QuotaExhausted},
	}
	if got := eng.pickFailoverProvider(unavailInv, RunOptions{}, exhaustedBackup, "claude"); got != "" {
		t.Fatalf("exhausted-quota backup should not failover, got %q", got)
	}

	// Already attempted provider must not be retried (prevents infinite loops).
	if backup, _, _ := eng.selectFailover(unavailInv, RunOptions{}, router.Decision{}, bothUsable, "claude", false, map[string]bool{"claude": true, "antigravity": true}); backup != "" {
		t.Fatalf("already-attempted backup must not be retried, got %q", backup)
	}
}
