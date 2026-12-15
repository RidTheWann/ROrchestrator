package orchestrator

import (
	"context"
	"sync/atomic"
	"testing"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/provider"
)

func TestAuthMemoOnlyRemembersConfirmedSignIns(t *testing.T) {
	var m authMemo
	now := time.Now()
	m.put("claude", nil, provider.AuthStatus{State: provider.AuthUnknown}, now)
	if _, ok := m.get("claude", nil, now); ok {
		t.Fatal("an unknown state must never be remembered")
	}
	m.put("claude", nil, provider.AuthStatus{State: provider.AuthOK, Method: "claude.ai"}, now)
	if st, ok := m.get("claude", nil, now.Add(time.Minute)); !ok || st.State != provider.AuthOK {
		t.Fatalf("confirmed sign-in not reused: %+v %v", st, ok)
	}
	if _, ok := m.get("claude", nil, now.Add(authMemoTTL)); ok {
		t.Fatal("a remembered sign-in must expire after the TTL")
	}
	if _, ok := m.get("antigravity", nil, now); ok {
		t.Fatal("identities must not share entries")
	}
	m.put("claude", nil, provider.AuthStatus{State: provider.AuthMissing}, now)
	if _, ok := m.get("claude", nil, now); ok {
		t.Fatal("a failed check must replace a remembered sign-in")
	}
	m.put("claude", nil, provider.AuthStatus{State: provider.AuthOK}, now)
	m.forget("claude", nil)
	if _, ok := m.get("claude", nil, now); ok {
		t.Fatal("forget must drop the entry")
	}
}

// countingAuth counts sign-in checks of the provider it wraps.
type countingAuth struct {
	provider.Provider
	n *atomic.Int32
}

func (c countingAuth) AuthStatus(ctx context.Context) (provider.AuthStatus, error) {
	c.n.Add(1)
	return c.Provider.AuthStatus(ctx)
}

// Within one engine (an interactive session), detection reuses a confirmed
// sign-in instead of starting the provider CLI again; ForgetAuth (used by
// explicit status commands) asks again.
func TestEngineReusesConfirmedSignIn(t *testing.T) {
	e := setup(t, "success")
	eng := e.engine(t)
	var n atomic.Int32
	eng.Providers["claude"] = countingAuth{Provider: eng.Providers["claude"], n: &n}
	ctx := context.Background()
	st := eng.DetectProviders(ctx, true)
	if n.Load() != 1 || authOf(st, "claude") != provider.AuthOK {
		t.Fatalf("first detection: %d checks, state %s", n.Load(), authOf(st, "claude"))
	}
	st = eng.DetectProviders(ctx, true)
	if n.Load() != 1 || authOf(st, "claude") != provider.AuthOK {
		t.Fatalf("second detection re-checked sign-in: %d checks, state %s", n.Load(), authOf(st, "claude"))
	}
	eng.ForgetAuth()
	eng.DetectProviders(ctx, true)
	if n.Load() != 2 {
		t.Fatalf("ForgetAuth did not force a new check: %d checks", n.Load())
	}
	if _, err := eng.Run(ctx, RunOptions{Task: "Explain what calc.Add does", Agent: "claude"}); err != nil {
		t.Fatal(err)
	}
	if n.Load() != 2 {
		t.Fatalf("a task within the TTL re-checked sign-in: %d checks", n.Load())
	}
}

func authOf(sts []ProviderStatus, name string) provider.AuthState {
	for _, s := range sts {
		if s.Name == name {
			return s.Auth.State
		}
	}
	return ""
}

// An authentication failure during a run forgets the remembered sign-in.
func TestAuthFailureForgetsRememberedSignIn(t *testing.T) {
	e := setup(t, "auth_fail")
	eng := e.engine(t)
	var n atomic.Int32
	eng.Providers["claude"] = countingAuth{Provider: eng.Providers["claude"], n: &n}
	ctx := context.Background()
	if _, err := eng.Run(ctx, RunOptions{Task: "Explain what calc.Add does", Agent: "claude"}); err == nil {
		t.Fatal("want an authentication failure")
	}
	checks := n.Load()
	eng.DetectProviders(ctx, true)
	if n.Load() != checks+1 {
		t.Fatalf("sign-in was not re-checked after an authentication failure: %d -> %d", checks, n.Load())
	}
}
