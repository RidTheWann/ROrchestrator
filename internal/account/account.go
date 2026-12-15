// Package account separates provider *accounts* from provider *engines*.
//
// A provider ("claude", "antigravity") is the AI execution engine. An account
// is one independently authenticated identity of that provider. Accounts are
// registered by the user; nothing here is hard-coded.
//
// The registry stores metadata only. It never holds OAuth tokens, refresh
// tokens, passwords, API keys or any other credential: the official provider
// CLIs remain the authentication authorities. Isolation between accounts is
// obtained exclusively through mechanisms the native CLI supports:
//
//   - Claude Code: one CLAUDE_CONFIG_DIR per account (documented for running
//     several accounts side by side). The directory is created by
//     ROrchestrator; its contents, including the login, are written by the
//     unmodified `claude` binary during its own sign-in flow.
//   - Antigravity: the CLI documents a single sign-in shared by every
//     Antigravity surface. One account may represent that native login; any
//     further Antigravity account is registered but marked NOT ISOLATED,
//     because no supported mechanism keeps it apart.
package account

import (
	"fmt"
	"regexp"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/provider"
)

// Provider identifiers. Accounts never become providers of their own.
const (
	ProviderClaude      = "claude"
	ProviderAntigravity = "antigravity"
)

// Isolation types describe how an account's authentication is kept apart.
const (
	// IsolationConfigDir: a dedicated configuration directory passed to the
	// native CLI through its documented environment variable
	// (CLAUDE_CONFIG_DIR for Claude Code).
	IsolationConfigDir = "config-dir"
	// IsolationNative: the CLI's own global login, used unchanged. At most
	// one account per provider can represent it.
	IsolationNative = "native"
	// IsolationUnsupported: registered profile metadata only. The native CLI
	// offers no supported way to authenticate it independently, so it is
	// never invoked and its state is NOT ISOLATED.
	IsolationUnsupported = "unsupported"
)

// Status is the most recent verified authentication state of an account.
// It never contains credentials, account e-mail addresses or identifiers.
type Status struct {
	State     provider.AuthState `json:"state"`
	Method    string             `json:"method,omitempty"`
	Detail    string             `json:"detail,omitempty"`
	CheckedAt time.Time          `json:"checked_at"`
	// DirVerified is true when the CLI confirmed it used this account's
	// own configuration directory.
	DirVerified bool `json:"dir_verified,omitempty"`
}

// Account is one registered provider identity.
type Account struct {
	ID        string    `json:"id"`
	Provider  string    `json:"provider"`
	Name      string    `json:"name"`
	PlanLabel string    `json:"plan_label,omitempty"` // informational, user-supplied
	Enabled   bool      `json:"enabled"`
	Isolation string    `json:"isolation"`
	Model     string    `json:"model,omitempty"` // optional preferred model
	CreatedAt time.Time `json:"created_at"`
	UpdatedAt time.Time `json:"updated_at"`
	// LastStatus caches the last verified status for display; callers that
	// need a decision run a fresh check.
	LastStatus *Status `json:"last_status,omitempty"`
}

// Label returns "Name" or the ID when no name is set.
func (a *Account) Label() string {
	if a == nil {
		return "native login"
	}
	if a.Name != "" {
		return a.Name
	}
	return a.ID
}

// Isolated reports whether the account can be invoked with an
// authentication context of its own (or the native login it represents).
func (a *Account) Isolated() bool {
	return a != nil && a.Isolation != IsolationUnsupported
}

// State returns the cached auth state (UNKNOWN when never checked).
func (a *Account) State() provider.AuthState {
	if a == nil || a.LastStatus == nil {
		if a != nil && a.Isolation == IsolationUnsupported {
			return provider.AuthNotIsolated
		}
		return provider.AuthUnknown
	}
	return a.LastStatus.State
}

var idRe = regexp.MustCompile(`^[a-z0-9][a-z0-9._-]{0,47}$`)

// ValidateID checks an account ID: lower-case letters, digits, '.', '_' and
// '-', starting with a letter or digit, at most 48 characters. IDs become
// directory names, so path separators and ".." are impossible by design.
func ValidateID(id string) error {
	if !idRe.MatchString(id) || id == "." || id == ".." {
		return fmt.Errorf("invalid account id %q: use 1-48 lower-case letters, digits, '.', '_' or '-' (e.g. claude-max-1)", id)
	}
	return nil
}

// ValidProvider reports whether name is a known provider.
func ValidProvider(name string) bool {
	return name == ProviderClaude || name == ProviderAntigravity
}

// DisplayProvider returns the product name of a provider.
func DisplayProvider(name string) string {
	switch name {
	case ProviderClaude:
		return "Claude"
	case ProviderAntigravity:
		return "Antigravity"
	}
	return name
}

// IdentityKey is the execution identity of a provider/account pair, used to
// key interactive session maps. An empty account ID is the provider's native
// global login without a registered account.
func IdentityKey(providerName, accountID string) string {
	if accountID == "" {
		return providerName
	}
	return providerName + "/" + accountID
}

// SessionBelongs reports whether a session recorded with sessionAccount may
// be resumed under acc. Sessions created before accounts existed carry no
// account ID; they belong to the provider's native global login, so they
// match the account that represents it (or no account at all).
func SessionBelongs(sessionAccount string, acc *Account) bool {
	if acc == nil {
		return sessionAccount == ""
	}
	if sessionAccount == acc.ID {
		return true
	}
	return sessionAccount == "" && acc.Isolation == IsolationNative
}
