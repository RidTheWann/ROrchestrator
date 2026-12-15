package account

import (
	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/provider/antigravity"
)

// Capabilities declares what a provider's official CLI supports for account
// management. Each provider states its own capabilities; features are never
// enabled merely to make providers look uniform. A future official
// multi-account mechanism is added by changing these declarations (and the
// isolation it needs), not by working around the CLI.
type Capabilities struct {
	Provider string `json:"provider"`
	// SupportsMultipleAccounts: several accounts can be signed in at the same
	// time through a documented mechanism.
	SupportsMultipleAccounts bool `json:"supports_multiple_accounts"`
	// SupportsAccountSwitching: ROrchestrator may pick a different account
	// for a new conversation (never inside an existing one).
	SupportsAccountSwitching bool `json:"supports_account_switching"`
	// SupportsManagedLogin: ROrchestrator may launch the CLI's official
	// sign-in when the user explicitly asks for it. When false the user
	// signs in manually and ROrchestrator only checks the status.
	SupportsManagedLogin bool `json:"supports_managed_login"`
	// SupportsQuotaMonitoring: the CLI offers a documented machine-readable
	// quota command. Detected from the installed version when known.
	SupportsQuotaMonitoring bool   `json:"supports_quota_monitoring"`
	QuotaSource             string `json:"quota_source"`
	// SupportsNativeSessionResume: the installed CLI documents resuming a
	// conversation by ID (detected from its help text when known).
	SupportsNativeSessionResume bool `json:"supports_native_session_resume"`
	// Detected is false when the values are static declarations made
	// without inspecting the installed CLI.
	Detected bool   `json:"detected"`
	Notes    string `json:"notes,omitempty"`
}

// StaticCapabilities returns the provider's declared capabilities without
// inspecting the installed CLI.
func StaticCapabilities(providerName string) Capabilities {
	switch providerName {
	case ProviderClaude:
		return Capabilities{Provider: providerName, SupportsMultipleAccounts: true, SupportsAccountSwitching: true,
			SupportsManagedLogin: true, SupportsQuotaMonitoring: false,
			QuotaSource: "rate-limit events emitted by Claude Code during runs; full plan usage at " + "https://claude.ai/settings/usage",
			Notes:       "each account signs in inside its own CLAUDE_CONFIG_DIR with Claude Code's official login"}
	case ProviderAntigravity:
		return Capabilities{Provider: providerName, SupportsMultipleAccounts: false, SupportsAccountSwitching: false,
			SupportsManagedLogin: false, SupportsQuotaMonitoring: false, QuotaSource: "`agy usage --json` (agy " + antigravity.UsageMinVersion + "+)",
			Notes: "single native account managed by agy; sign in and out manually with `agy login` / `agy logout`"}
	}
	return Capabilities{Provider: providerName}
}

// DetectCapabilities refines the static declaration with what the installed
// CLI reports (version and help text).
func DetectCapabilities(providerName string, inst provider.Installation) Capabilities {
	c := StaticCapabilities(providerName)
	if inst.Path == "" {
		return c
	}
	c.Detected = true
	c.SupportsNativeSessionResume = inst.Capabilities.Resume
	if providerName == ProviderAntigravity {
		ok, _ := antigravity.UsageSupport(inst, "")
		c.SupportsQuotaMonitoring = ok
	}
	return c
}

// AntigravityProfile returns the single native Antigravity profile: the
// registered one, or an unregistered placeholder describing agy's own login.
func AntigravityProfile(reg *Registry) *Account {
	if reg != nil {
		if accs := reg.ForProvider(ProviderAntigravity); len(accs) > 0 {
			return accs[0]
		}
	}
	return &Account{ID: AntigravityProfileID, Provider: ProviderAntigravity, Isolation: IsolationNative, Enabled: true}
}
