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
	"time"
)

// Permission levels requested from a provider.
const (
	PermReadOnly = "read-only"
	PermEdit     = "edit"
	PermFull     = "full"
)

// AuthState is the authentication state reported by a native CLI.
type AuthState string

// Authentication states.
const (
	AuthOK      AuthState = "authenticated"
	AuthMissing AuthState = "unauthenticated"
	AuthUnknown AuthState = "unknown"
)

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

// TaskRequest is a single provider invocation.
type TaskRequest struct {
	Prompt     string
	WorkDir    string
	SessionID  string // provider session/conversation to resume; empty for new
	Model      string
	Permission string // PermReadOnly | PermEdit | PermFull
	Timeout    time.Duration
	KillGrace  time.Duration
	// AllowedTools / DisallowedTools are passed to CLIs that support tool
	// allow-lists (Claude Code). Ignored by others.
	AllowedTools    []string
	DisallowedTools []string
	ExtraArgs       []string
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
)

// Event is a provider-neutral streaming event.
type Event struct {
	Type      EventType `json:"type"`
	SessionID string    `json:"session_id,omitempty"`
	Model     string    `json:"model,omitempty"`
	Text      string    `json:"text,omitempty"`
	Tool      string    `json:"tool,omitempty"`
	Detail    string    `json:"detail,omitempty"`
	IsError   bool      `json:"is_error,omitempty"`
	Result    *Result   `json:"result,omitempty"`
	Err       error     `json:"-"`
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

// Error categories used to choose exit codes and user guidance.
var (
	ErrNotInstalled = errors.New("provider CLI not installed")
	ErrAuth         = errors.New("provider authentication required")
	ErrUnavailable  = errors.New("provider service unavailable")
	ErrUnsupported  = errors.New("feature not supported by installed provider CLI")
	ErrExecution    = errors.New("provider execution failed")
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
