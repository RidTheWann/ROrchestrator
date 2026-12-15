package orchestrator

import (
	"sync"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/account"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
)

// authMemoTTL is how long a confirmed sign-in is reused before the provider
// CLI is asked again. Only a confirmed AUTHENTICATED state is remembered, so
// an unknown or failed check is always repeated; an authentication failure
// during a run forgets the identity at once.
const authMemoTTL = 10 * time.Minute

// authMemo remembers, for the lifetime of an Engine (one command, or one
// interactive session), which identities were confirmed signed in. It saves
// starting every provider CLI once per task just to ask whether it is
// signed in, which costs seconds on slow devices.
type authMemo struct {
	mu sync.Mutex
	m  map[string]authMemoEntry
}

type authMemoEntry struct {
	st provider.AuthStatus
	at time.Time
}

func authMemoKey(providerName string, a *account.Account) string {
	return providerName + "\x00" + accountID(a)
}

func (m *authMemo) get(providerName string, a *account.Account, now time.Time) (provider.AuthStatus, bool) {
	m.mu.Lock()
	defer m.mu.Unlock()
	e, ok := m.m[authMemoKey(providerName, a)]
	if !ok || now.Sub(e.at) >= authMemoTTL || now.Before(e.at) {
		return provider.AuthStatus{}, false
	}
	return e.st, true
}

func (m *authMemo) put(providerName string, a *account.Account, st provider.AuthStatus, now time.Time) {
	m.mu.Lock()
	defer m.mu.Unlock()
	key := authMemoKey(providerName, a)
	if st.State != provider.AuthOK {
		delete(m.m, key)
		return
	}
	if m.m == nil {
		m.m = map[string]authMemoEntry{}
	}
	m.m[key] = authMemoEntry{st: st, at: now}
}

func (m *authMemo) forget(providerName string, a *account.Account) {
	m.mu.Lock()
	defer m.mu.Unlock()
	delete(m.m, authMemoKey(providerName, a))
}

func (m *authMemo) clear() {
	m.mu.Lock()
	defer m.mu.Unlock()
	m.m = nil
}

// ForgetAuth discards every remembered sign-in, so the next detection asks
// each provider CLI again (used by explicit status checks).
func (e *Engine) ForgetAuth() { e.auth.clear() }
