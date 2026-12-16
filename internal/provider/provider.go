// Package provider defines the common interface that every AI CLI adapter
// implements, plus shared types for normalized streaming events, usage
// accounting and capability detection.
//
// Adapters orchestrate the provider's own official CLI. They never read,
// copy or proxy provider credentials: authentication is entirely handled by
// the native CLI.
package provider

import (
	"context"
	"errors"
	"regexp"
	"strings"
	"time"
)

// Permission levels requested from a provider.
//
//   - PermReadOnly: read and search only.
//   - PermEdit ("manual"): file edits are approved; other tools only when
//     pre-approved by an allow rule.
//   - PermAuto: the CLI's own auto mode approves safe actions (falls back
//     to PermEdit behaviour when the CLI has no auto mode).
//   - PermFull ("bypass"): every permission check is skipped, but the
//     configured deny rules still apply.
//   - PermUltra ("ultra bypass"): like PermFull, and the deny rules are
//     dropped too.
const (
	PermReadOnly = "read-only"
	PermEdit     = "edit"
	PermAuto     = "auto"
	PermFull     = "full"
	PermUltra    = "ultra"
)

// Permissions lists every permission level, safest first.
var Permissions = []string{PermReadOnly, PermEdit, PermAuto, PermFull, PermUltra}

// IsBypass reports whether perm skips the CLI's permission checks (PermFull
// or PermUltra). Such runs need an explicit confirmation.
func IsBypass(perm string) bool { return perm == PermFull || perm == PermUltra }

// AuthState is the authentication state reported by a native CLI.
type AuthState string

// Authentication states.
const (
	AuthOK      AuthState = "authenticated"
	AuthMissing AuthState = "unauthenticated"
	AuthUnknown AuthState = "unknown"
	// AuthChecking is a transient display state while a status probe runs.
	AuthChecking AuthState = "checking"
	// AuthExpired means the native CLI reported a stored login whose
	// expected end date has passed.
	AuthExpired AuthState = "expired"
	// AuthUnavailable means the CLI is missing or its status command could
	// not be run for this account.
	AuthUnavailable AuthState = "unavailable"
	// AuthNotIsolated means the account has no authentication context of
	// its own: the native CLI offers no supported way to keep it apart from
	// another login, so its state cannot be verified independently.
	AuthNotIsolated AuthState = "not_isolated"
	// AuthNotInstalled means the provider's CLI executable was not found.
	AuthNotInstalled AuthState = "not_installed"
)

// Label returns the upper-case display label of an auth state
// (AUTHENTICATED, NOT ISOLATED, ...).
func (s AuthState) Label() string {
	if s == "" {
		return "UNKNOWN"
	}
	return strings.ToUpper(strings.ReplaceAll(string(s), "_", " "))
}

// Blocking reports whether the state rules out invoking the account.
func (s AuthState) Blocking() bool {
	switch s {
	case AuthMissing, AuthExpired, AuthUnavailable, AuthNotIsolated, AuthNotInstalled:
		return true
	}
	return false
}

// AuthStatus summarizes authentication without ever containing credentials,
// account identifiers or e-mail addresses.
type AuthStatus struct {
	State  AuthState `json:"state"`
	Method string    `json:"method,omitempty"`
	Detail string    `json:"detail,omitempty"`
}

// Installation describes a detected provider CLI.
type Installation struct {
	Path         string       `json:"path"`
	Version      string       `json:"version"`
	Capabilities Capabilities `json:"capabilities"`
}

// Capabilities are the features detected from the installed CLI's help text.
// Adapters only use flags that were detected, so older or newer CLI versions
// degrade gracefully instead of failing on unknown flags.
type Capabilities struct {
	Flags           map[string]bool `json:"flags"`
	StreamJSON      bool            `json:"stream_json"`
	JSONOutput      bool            `json:"json_output"`
	StreamJSONInput bool            `json:"stream_json_input"`
	Resume          bool            `json:"resume"`
	PermissionModes []string        `json:"permission_modes,omitempty"`
	// EffortLevels are the reasoning-effort values the CLI's help lists for
	// --effort (empty when the flag or its values were not detected).
	EffortLevels []string `json:"effort_levels,omitempty"`
	// ModelsCommand is true when the CLI lists a command that prints the
	// models available to the signed-in account (`agy models`).
	ModelsCommand bool `json:"models_command,omitempty"`
	// UsageCommand is true when the CLI lists a command that reports quota
	// usage (`agy usage`).
	UsageCommand bool `json:"usage_command,omitempty"`
	// DocumentedModels are model values the help text of --model names as
	// accepted (examples such as aliases). They are not verified against
	// the signed-in account.
	DocumentedModels []string `json:"documented_models,omitempty"`
}

var quotedValueRe = regexp.MustCompile(`['"]([A-Za-z0-9][A-Za-z0-9._\-\[\]]*)['"]`)

// ParseDocumentedModels extracts the quoted example values the help text
// lists in the description of --model (for example 'sonnet' or 'opus').
// Nothing is returned when the help text names none.
func ParseDocumentedModels(help string) []string {
	lines := strings.Split(help, "\n")
	var out []string
	seen := map[string]bool{}
	for i, l := range lines {
		t := strings.TrimSpace(l)
		if !strings.HasPrefix(t, "--model") || (len(t) > 7 && t[7] != ' ' && t[7] != '=' && t[7] != '<') {
			continue
		}
		text := t
		for j := i + 1; j < len(lines) && j <= i+3; j++ {
			n := strings.TrimSpace(lines[j])
			if strings.HasPrefix(n, "-") || n == "" {
				break
			}
			text += " " + n
		}
		for _, m := range quotedValueRe.FindAllStringSubmatch(text, -1) {
			v := m[1]
			if seen[v] || strings.EqualFold(v, "model") {
				continue
			}
			seen[v] = true
			out = append(out, v)
		}
	}
	return out
}

// KnownEffortLevels is the ordered set of reasoning-effort values ROrchestrator
// recognizes, from least to most reasoning.
var KnownEffortLevels = []string{"low", "medium", "high", "xhigh", "max"}

var effortWordRe = regexp.MustCompile(`[A-Za-z]+`)

// ParseEffortLevels extracts the effort values listed next to --effort in
// help text. Only values in KnownEffortLevels are accepted, in canonical
// order; nothing is returned when none is listed.
func ParseEffortLevels(help string) []string {
	lines := strings.Split(help, "\n")
	for i, l := range lines {
		if !strings.Contains(l, "--effort") {
			continue
		}
		text := l
		for j := i + 1; j < len(lines) && j <= i+2; j++ {
			t := strings.TrimSpace(lines[j])
			if strings.HasPrefix(t, "-") {
				break
			}
			text += " " + t
		}
		seen := map[string]bool{}
		for _, w := range effortWordRe.FindAllString(text, -1) {
			seen[strings.ToLower(w)] = true
		}
		var out []string
		for _, k := range KnownEffortLevels {
			if seen[k] {
				out = append(out, k)
			}
		}
		return out
	}
	return nil
}

// Has reports whether a flag was detected.
func (c Capabilities) Has(flag string) bool { return c.Flags[flag] }

// HasMode reports whether a permission mode value was detected.
func (c Capabilities) HasMode(m string) bool {
	for _, x := range c.PermissionModes {
		if x == m {
			return true
		}
	}
	return false
}

// CapabilityProfile is a provider-neutral summary of what an installed CLI can
// actually execute. Adapters populate it from their detected CLI flags so
// generic routing logic stays independent of individual CLI implementations.
type CapabilityProfile struct {
	// Detected is true only when CLI capability detection actually ran and
	// observed the CLI's supported features. A zero profile (Detected == false)
	// represents an unknown capability state and must never be treated as
	// confirmed availability.
	Detected       bool `json:"detected"`
	Headless       bool `json:"headless"`
	StreamJSON     bool `json:"stream_json"`
	ReadOnly       bool `json:"read_only"`
	Edit           bool `json:"edit"`
	FullAccess     bool `json:"full_access"`
	Resume         bool `json:"resume"`
	ModelSelection bool `json:"model_selection"`
	Effort         bool `json:"effort"`
	ModelDiscovery bool `json:"model_discovery"`
}

// SupportsPermission reports whether the profile supports executing with the
// given permission level (PermReadOnly, PermEdit, PermFull).
func (p CapabilityProfile) SupportsPermission(perm string) bool {
	switch perm {
	case PermReadOnly:
		return p.ReadOnly
	case PermFull, PermUltra:
		return p.FullAccess
	case PermEdit, PermAuto, "":
		return p.Edit
	default:
		return false
	}
}

// HasCapability reports whether a named capability is confirmed supported.
func (p CapabilityProfile) HasCapability(name string) bool {
	switch name {
	case "headless":
		return p.Headless
	case "stream_json":
		return p.StreamJSON
	case "read_only":
		return p.ReadOnly
	case "edit":
		return p.Edit
	case "full_access":
		return p.FullAccess
	case "resume":
		return p.Resume
	case "model_selection":
		return p.ModelSelection
	case "effort":
		return p.Effort
	case "model_discovery":
		return p.ModelDiscovery
	default:
		return false
	}
}

// CapabilityAssessor is optionally implemented by provider adapters to map
// their CLI-specific detected flags into a provider-neutral CapabilityProfile.
type CapabilityAssessor interface {
	AssessCapabilities(caps Capabilities) CapabilityProfile
}

// BasicCapabilityProfile derives a conservative CapabilityProfile when an
// adapter does not implement CapabilityAssessor directly.
func BasicCapabilityProfile(caps Capabilities) CapabilityProfile {
	detected := len(caps.Flags) > 0 || caps.StreamJSON
	headless := caps.StreamJSON
	return CapabilityProfile{
		Detected:       detected,
		Headless:       headless,
		StreamJSON:     caps.StreamJSON,
		ReadOnly:       headless && (caps.HasMode("plan") || caps.HasMode("dontAsk")),
		Edit:           headless,
		FullAccess:     headless && (caps.HasMode("bypassPermissions") || caps.Has("--dangerously-skip-permissions")),
		Resume:         caps.Resume,
		ModelSelection: caps.Has("--model"),
		Effort:         caps.Has("--effort"),
		ModelDiscovery: caps.ModelsCommand,
	}
}

// TaskRequest is a single provider invocation.
type TaskRequest struct {
	Prompt    string
	WorkDir   string
	SessionID string // provider session/conversation to resume; empty for new
	Model     string
	// Effort is the reasoning-effort level (--effort); empty sends none.
	Effort     string
	Permission string // PermReadOnly | PermEdit | PermFull
	Timeout    time.Duration
	KillGrace  time.Duration
	// AllowedTools / DisallowedTools are passed to CLIs that support tool
	// allow-lists (Claude Code). Ignored by others.
	AllowedTools    []string
	DisallowedTools []string
	// MCPConfig is a JSON file of extra MCP servers and PluginDirs are extra
	// plugin directories, for CLIs that support them for one session
	// (Claude Code --mcp-config and --plugin-dir). Ignored by others.
	MCPConfig  string
	PluginDirs []string
	// Browser turns on Claude in Chrome (Claude Code --chrome): the agent
	// can open pages, click, type and read them in the user's Chrome.
	// Ignored by others and by read-only runs.
	Browser   bool
	ExtraArgs []string
}

// EventType classifies normalized agent events.
type EventType string

// Event types.
const (
	EventInit       EventType = "init"
	EventText       EventType = "text"
	EventToolUse    EventType = "tool_use"
	EventToolResult EventType = "tool_result"
	EventWarning    EventType = "warning"
	EventResult     EventType = "result"
	EventError      EventType = "error"
	// EventRateLimit carries plan rate-limit information that the native
	// CLI itself reported in its machine-readable output.
	EventRateLimit EventType = "rate_limit"
)

// RateLimitInfo is plan rate-limit state exactly as a native CLI reported
// it. Optional values are nil when the CLI did not report them; they are
// never filled in by estimation.
type RateLimitInfo struct {
	// Status is the CLI's own verdict: allowed | allowed_warning | rejected.
	Status string `json:"status"`
	// Window names the limit (five_hour, seven_day, seven_day_opus, ...).
	Window string `json:"window,omitempty"`
	// UsedPct is the share of the window used, 0-100, when reported.
	UsedPct *float64   `json:"used_pct,omitempty"`
	ResetAt *time.Time `json:"reset_at,omitempty"`
}

// Event is a provider-neutral streaming event.
type Event struct {
	Type      EventType      `json:"type"`
	SessionID string         `json:"session_id,omitempty"`
	Model     string         `json:"model,omitempty"`
	Text      string         `json:"text,omitempty"`
	Tool      string         `json:"tool,omitempty"`
	Detail    string         `json:"detail,omitempty"`
	IsError   bool           `json:"is_error,omitempty"`
	Result    *Result        `json:"result,omitempty"`
	RateLimit *RateLimitInfo `json:"rate_limit,omitempty"`
	Err       error          `json:"-"`
}

// Usage holds provider-reported token metrics. Reported is false when the
// provider exposed no usage data; values are then zero and must not be
// presented as measurements. Individual optional metrics (cache read, cache
// write, thinking, cost) carry their own *Reported flags so unavailable
// provider fields are reported honestly as not reported rather than zero.
type Usage struct {
	Reported           bool    `json:"reported"`
	InputTokens        int64   `json:"input_tokens"`
	OutputTokens       int64   `json:"output_tokens"`
	CacheReadTokens    int64   `json:"cache_read_tokens"`
	CacheReadReported  bool    `json:"cache_read_reported,omitempty"`
	CacheWriteTokens   int64   `json:"cache_write_tokens"`
	CacheWriteReported bool    `json:"cache_write_reported,omitempty"`
	ThinkingTokens     int64   `json:"thinking_tokens"`
	ThinkingReported   bool    `json:"thinking_reported,omitempty"`
	TotalTokens        int64   `json:"total_tokens"`
	CostUSD            float64 `json:"cost_usd,omitempty"`
	CostReported       bool    `json:"cost_reported,omitempty"`
}

// Add accumulates another usage record.
func (u *Usage) Add(o Usage) {
	u.Reported = u.Reported || o.Reported
	u.InputTokens += o.InputTokens
	u.OutputTokens += o.OutputTokens
	u.CacheReadTokens += o.CacheReadTokens
	u.CacheReadReported = u.CacheReadReported || o.CacheReadReported
	u.CacheWriteTokens += o.CacheWriteTokens
	u.CacheWriteReported = u.CacheWriteReported || o.CacheWriteReported
	u.ThinkingTokens += o.ThinkingTokens
	u.ThinkingReported = u.ThinkingReported || o.ThinkingReported
	u.TotalTokens += o.TotalTokens
	u.CostUSD += o.CostUSD
	u.CostReported = u.CostReported || o.CostReported
}

// Result is the terminal outcome of an invocation.
type Result struct {
	Text              string        `json:"text"`
	IsError           bool          `json:"is_error"`
	Status            string        `json:"status,omitempty"`
	SessionID         string        `json:"session_id,omitempty"`
	Usage             Usage         `json:"usage"`
	NumTurns          int           `json:"num_turns,omitempty"`
	Duration          time.Duration `json:"duration"`
	ExitCode          int           `json:"exit_code"`
	StderrTail        string        `json:"stderr_tail,omitempty"`
	PermissionDenials []string      `json:"permission_denials,omitempty"`
}

// Provider is implemented by every AI CLI adapter.
type Provider interface {
	// Name is the stable identifier ("claude", "antigravity").
	Name() string
	// DisplayName is the human-readable product name.
	DisplayName() string
	// Detect locates the CLI and detects version and capabilities.
	Detect(ctx context.Context) (Installation, error)
	// AuthStatus queries the native CLI for its authentication state.
	AuthStatus(ctx context.Context) (AuthStatus, error)
	// Execute starts a task; when req.SessionID is set the provider session
	// is resumed. The returned channel is closed after exactly one terminal
	// event (EventResult or EventError).
	Execute(ctx context.Context, req TaskRequest) (<-chan Event, error)
}

// EnvBinder is implemented by adapters that can run under a specific
// account's authentication context. WithEnv returns a copy of the adapter
// whose subprocesses receive exactly env (never the parent's environment
// mutated in place).
type EnvBinder interface {
	WithEnv(env []string) Provider
}

// Error categories used to choose exit codes and user guidance.
var (
	ErrNotInstalled = errors.New("provider CLI not installed")
	ErrAuth         = errors.New("provider authentication required")
	ErrUnavailable  = errors.New("provider service unavailable")
	ErrUnsupported  = errors.New("feature not supported by installed provider CLI")
	ErrExecution    = errors.New("provider execution failed")
	// ErrCrashed is returned when the provider CLI program itself crashed
	// (a runtime panic or a fatal signal) before producing a result.
	ErrCrashed = errors.New("provider CLI crashed")
	// ErrNotIsolated is returned when an account cannot be used because the
	// native CLI has no supported way to authenticate it independently.
	ErrNotIsolated = errors.New("account has no independent authentication context")
)

// Resume is a convenience wrapper that resumes a provider session.
func Resume(ctx context.Context, p Provider, sessionID string, req TaskRequest) (<-chan Event, error) {
	req.SessionID = sessionID
	return p.Execute(ctx, req)
}

// Collect drains an event channel, invoking onEvent for each event, and
// returns the terminal result or error.
func Collect(ch <-chan Event, onEvent func(Event)) (*Result, error) {
	var res *Result
	var err error
	for ev := range ch {
		if onEvent != nil {
			onEvent(ev)
		}
		switch ev.Type {
		case EventResult:
			res = ev.Result
		case EventError:
			err = ev.Err
			if ev.Result != nil {
				res = ev.Result
			}
		}
	}
	if res == nil && err == nil {
		err = errors.Join(ErrExecution, errors.New("provider produced no result"))
	}
	return res, err
}
