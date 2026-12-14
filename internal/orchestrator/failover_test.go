package orchestrator

import (
	"errors"
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/config"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/router"
)

func TestPickFailoverProvider(t *testing.T) {
	cfg := config.Default()
	eng := &Engine{Cfg: cfg}
	bothUsable := []router.Availability{
		{Name: "claude", Installed: true, Enabled: true, Auth: provider.AuthOK},
		{Name: "antigravity", Installed: true, Enabled: true, Auth: provider.AuthOK},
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

	// Explicitly pinned --agent must NEVER silently fail over.
	if got := eng.pickFailoverProvider(unavailInv, RunOptions{Agent: "claude"}, bothUsable, "claude"); got != "" {
		t.Fatalf("pinned agent should not failover, got %q", got)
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
		{Name: "claude", Installed: true, Enabled: true, Auth: provider.AuthOK},
		{Name: "antigravity", Installed: true, Enabled: true, Auth: provider.AuthMissing},
	}
	if got := eng.pickFailoverProvider(unavailInv, RunOptions{}, oneUsable, "claude"); got != "" {
		t.Fatalf("unauthenticated backup should not failover, got %q", got)
	}
}
