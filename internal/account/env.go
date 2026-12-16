package account

import (
	"fmt"
	"os"
	"path/filepath"
	"strings"

	"github.com/RidTheWann/ROrchestrator/internal/provider"
)

// claudeCredentialEnv lists environment variables that make Claude Code
// authenticate with something other than the configuration directory's own
// login (documented precedence: API key, auth token, OAuth token and named
// profiles rank above the /login credentials). They are removed from an
// isolated account's child environment so the account really uses its own
// profile; CLAUDE_CONFIG_DIR itself is replaced.
var claudeCredentialEnv = []string{
	"CLAUDE_CONFIG_DIR",
	"ANTHROPIC_API_KEY",
	"ANTHROPIC_AUTH_TOKEN",
	"CLAUDE_CODE_OAUTH_TOKEN",
	"ANTHROPIC_PROFILE",
}

// claudeRedirectEnv lists environment variables that send Claude Code to
// another backend or endpoint (Amazon Bedrock, Google Vertex AI, Microsoft
// Foundry, a custom base URL or gateway headers) instead of the Anthropic
// account the profile signed in to. An isolated account must use its own
// login, so they are removed from its child environment too.
var claudeRedirectEnv = []string{
	"CLAUDE_CODE_USE_BEDROCK",
	"CLAUDE_CODE_USE_VERTEX",
	"CLAUDE_CODE_USE_FOUNDRY",
	"CLAUDE_CODE_SKIP_BEDROCK_AUTH",
	"CLAUDE_CODE_SKIP_VERTEX_AUTH",
	"CLAUDE_CODE_SKIP_FOUNDRY_AUTH",
	"ANTHROPIC_BASE_URL",
	"ANTHROPIC_BEDROCK_BASE_URL",
	"ANTHROPIC_VERTEX_BASE_URL",
	"ANTHROPIC_VERTEX_PROJECT_ID",
	"ANTHROPIC_FOUNDRY_BASE_URL",
	"ANTHROPIC_FOUNDRY_RESOURCE",
	"ANTHROPIC_FOUNDRY_API_KEY",
	"ANTHROPIC_CUSTOM_HEADERS",
	"AWS_BEARER_TOKEN_BEDROCK",
}

// isolatedStripEnv is everything removed from an isolated account's child
// environment.
var isolatedStripEnv = append(append([]string{}, claudeCredentialEnv...), claudeRedirectEnv...)

// SensitiveEnvNames are variables whose values are never printed in
// diagnostics (names only). They are all removed from isolated profiles.
var SensitiveEnvNames = append([]string{}, isolatedStripEnv...)

// Env returns the child-process environment for an account, derived from
// base (normally os.Environ()). It never modifies the parent process.
//
//   - nil account or native isolation: nil, meaning "inherit unchanged".
//   - config-dir: base without credential and backend-redirect variables,
//     plus the account's absolute CLAUDE_CONFIG_DIR.
//   - unsupported: provider.ErrNotIsolated.
func Env(a *Account, profileDir string, base []string) ([]string, error) {
	if a == nil || a.Isolation == IsolationNative {
		return nil, nil
	}
	switch a.Isolation {
	case IsolationConfigDir:
		if a.Provider != ProviderClaude {
			return nil, fmt.Errorf("%w: config-dir isolation is only supported for Claude Code", provider.ErrNotIsolated)
		}
		if profileDir == "" || !isAbs(profileDir) {
			return nil, fmt.Errorf("account %s: profile directory must be an absolute path", a.ID)
		}
		out := make([]string, 0, len(base)+1)
		for _, kv := range base {
			name, _, _ := strings.Cut(kv, "=")
			if isOneOf(name, isolatedStripEnv) {
				continue
			}
			out = append(out, kv)
		}
		return append(out, "CLAUDE_CONFIG_DIR="+profileDir), nil
	}
	return nil, fmt.Errorf("%w: %s (%s) cannot be authenticated independently by the %s CLI",
		provider.ErrNotIsolated, a.ID, a.Label(), DisplayProvider(a.Provider))
}

func isOneOf(name string, list []string) bool {
	for _, x := range list {
		if strings.EqualFold(name, x) {
			return true
		}
	}
	return false
}

func isAbs(p string) bool { return filepath.IsAbs(p) }

// EnvFor resolves the environment for an account in the registry, creating
// its profile directory when needed.
func (r *Registry) EnvFor(a *Account) ([]string, error) {
	if a == nil || a.Isolation != IsolationConfigDir {
		return Env(a, "", os.Environ())
	}
	dir, err := r.ProfileDir(a)
	if err != nil {
		return nil, err
	}
	return Env(a, dir, os.Environ())
}
