// Package modelcap is ROrchestrator's Model Capability Intelligence: a
// registry of the models each installed native CLI makes available and of
// what each model is known to support.
//
// Capability information only ever comes from:
//
//  1. the official model-listing command of a native CLI (account-scoped),
//  2. the CLI's own help text and detected flags (CLI-wide facts),
//  3. adapter capability declarations, and
//  4. local execution observations (a model actually ran).
//
// Nothing is inferred from a model's name except the routing tier, which is
// labelled as a heuristic. Every capability is tri-state: supported,
// unsupported or unknown. Unknown is never reported as false.
//
// The registry provides information; it never decides which provider or
// model executes a task. The provider router and the model router consume
// it.
package modelcap

import (
	"strings"
	"time"
)

// Status is a tri-state capability value.
type Status string

// Capability states.
const (
	Unknown     Status = "unknown"
	Supported   Status = "supported"
	Unsupported Status = "unsupported"
)

// Normalize maps the zero value to Unknown.
func (s Status) Normalize() Status {
	switch s {
	case Supported, Unsupported:
		return s
	}
	return Unknown
}

// Known reports whether the state is supported or unsupported.
func (s Status) Known() bool { return s.Normalize() != Unknown }

// FromBool converts a reported flag (nil = not reported).
func FromBool(b *bool) Status {
	switch {
	case b == nil:
		return Unknown
	case *b:
		return Supported
	default:
		return Unsupported
	}
}

// Availability says how ROrchestrator knows a model can be used.
type Availability string

// Availability values.
const (
	// AvailUnknown: no evidence either way.
	AvailUnknown Availability = "unknown"
	// AvailListed: the CLI's account-scoped list command reported it.
	AvailListed Availability = "listed"
	// AvailObserved: a local run with this model completed successfully.
	AvailObserved Availability = "observed"
	// AvailDocumented: the CLI's help names it as an accepted value; it is
	// not verified for the signed-in account.
	AvailDocumented Availability = "documented"
	// AvailRemoved: an earlier discovery listed it; the latest one did not.
	AvailRemoved Availability = "removed"
)

// Verified reports whether availability rests on account-scoped evidence.
func (a Availability) Verified() bool { return a == AvailListed || a == AvailObserved }

// Capability names a queryable model capability.
type Capability string

// Capabilities.
const (
	CapReasoning   Capability = "reasoning"
	CapCoding      Capability = "coding"
	CapToolCalling Capability = "tool_calling"
	CapStreaming   Capability = "streaming"
	CapVision      Capability = "vision"
)

// AllCapabilities lists the capabilities in display order.
var AllCapabilities = []Capability{CapReasoning, CapCoding, CapToolCalling, CapStreaming, CapVision}

// Tier sources.
const (
	TierPinned    = "pinned"    // [router.models.<provider>] configuration
	TierHeuristic = "heuristic" // routing hint from the official identifier
)

// Model is the capability record of one model of one execution identity.
type Model struct {
	ID          string `json:"id"`
	Provider    string `json:"provider"`
	DisplayName string `json:"display_name,omitempty"`
	// Family as reported by the CLI ("" = not reported).
	Family string `json:"family,omitempty"`
	// Tier is the routing tier (fast | balanced | reasoning) and TierSource
	// how it was assigned: a configuration pin or the identifier heuristic.
	// A tier is a routing hint, not a capability claim.
	Tier       string `json:"tier,omitempty"`
	TierSource string `json:"tier_source,omitempty"`

	ContextWindow   *int64 `json:"context_window,omitempty"`
	MaxOutputTokens *int64 `json:"max_output_tokens,omitempty"`

	Reasoning   Status `json:"reasoning"`
	Coding      Status `json:"coding"`
	ToolCalling Status `json:"tool_calling"`
	Streaming   Status `json:"streaming"`
	Vision      Status `json:"vision"`

	// SupportedEfforts are the effort levels the CLI reports for this
	// model (EffortSource "model"); empty when not reported per model.
	SupportedEfforts []string `json:"supported_efforts,omitempty"`
	EffortSource     string   `json:"effort_source,omitempty"`
	DefaultEffort    string   `json:"default_effort,omitempty"`
	// Default is true when the CLI marks the model as its default.
	Default bool `json:"default,omitempty"`

	Availability Availability `json:"availability"`
	// Verified is true when availability rests on account-scoped evidence
	// (listed by discovery, or observed in a successful run).
	Verified bool `json:"verified"`
	// Source is the discovery mechanism ("agy models", "observed run", ...).
	Source      string    `json:"source"`
	LastUpdated time.Time `json:"last_updated"`
	// Sources explains where each known capability value came from.
	Sources  map[string]string `json:"sources,omitempty"`
	Observed *Observation      `json:"observed,omitempty"`
}

// Capability returns the state of one capability.
func (m Model) Capability(c Capability) Status {
	switch c {
	case CapReasoning:
		return m.Reasoning.Normalize()
	case CapCoding:
		return m.Coding.Normalize()
	case CapToolCalling:
		return m.ToolCalling.Normalize()
	case CapStreaming:
		return m.Streaming.Normalize()
	case CapVision:
		return m.Vision.Normalize()
	}
	return Unknown
}

// Unknowns lists what is not known about the model, for display.
func (m Model) Unknowns() []string {
	var out []string
	if m.ContextWindow == nil {
		out = append(out, "context window")
	}
	if m.MaxOutputTokens == nil {
		out = append(out, "max output tokens")
	}
	for _, c := range AllCapabilities {
		if !m.Capability(c).Known() {
			out = append(out, strings.ReplaceAll(string(c), "_", " "))
		}
	}
	if len(m.SupportedEfforts) == 0 {
		out = append(out, "per-model effort levels")
	}
	return out
}

func (m *Model) normalize() {
	m.Reasoning = m.Reasoning.Normalize()
	m.Coding = m.Coding.Normalize()
	m.ToolCalling = m.ToolCalling.Normalize()
	m.Streaming = m.Streaming.Normalize()
	m.Vision = m.Vision.Normalize()
	if m.Availability == "" {
		m.Availability = AvailUnknown
	}
	m.Verified = m.Availability.Verified()
}

func (m Model) clone() Model {
	c := m
	c.SupportedEfforts = append([]string(nil), m.SupportedEfforts...)
	if m.ContextWindow != nil {
		v := *m.ContextWindow
		c.ContextWindow = &v
	}
	if m.MaxOutputTokens != nil {
		v := *m.MaxOutputTokens
		c.MaxOutputTokens = &v
	}
	if m.Sources != nil {
		c.Sources = make(map[string]string, len(m.Sources))
		for k, v := range m.Sources {
			c.Sources[k] = v
		}
	}
	if m.Observed != nil {
		o := *m.Observed
		c.Observed = &o
	}
	return c
}

// Observation counts local executions of a model.
type Observation struct {
	Successes   int       `json:"successes"`
	Failures    int       `json:"failures"`
	LastSuccess time.Time `json:"last_success,omitempty"`
	LastFailure time.Time `json:"last_failure,omitempty"`
}

// Discovery error kinds, so callers can tell a failed discovery apart from
// an unavailable model.
const (
	ErrKindUnsupported = "unsupported" // the CLI has no list command
	ErrKindAuth        = "auth"        // the CLI is not signed in
	ErrKindFormat      = "format"      // unrecognized output; nothing invented
	ErrKindCanceled    = "canceled"
	ErrKindExecution   = "execution"
)

// Snapshot is the result of the latest discovery of one identity
// (provider/account).
type Snapshot struct {
	Key       string    `json:"key"`
	Provider  string    `json:"provider"`
	Source    string    `json:"source"`
	Models    []Model   `json:"models"`
	CheckedAt time.Time `json:"checked_at"`
	// Error / ErrorKind describe a failed discovery. The previous list, if
	// any, is kept and marked stale.
	Error     string `json:"error,omitempty"`
	ErrorKind string `json:"error_kind,omitempty"`
	// Added / Removed are the changes found by the last discovery.
	Added   []string `json:"added,omitempty"`
	Removed []string `json:"removed,omitempty"`
	Stale   bool     `json:"stale,omitempty"`
}

// Find returns the model id (case-insensitive) or nil.
func (s *Snapshot) Find(id string) *Model {
	if s == nil {
		return nil
	}
	for i := range s.Models {
		if strings.EqualFold(s.Models[i].ID, id) {
			return &s.Models[i]
		}
	}
	return nil
}

// WasRemoved reports whether id was listed before and is no longer listed.
func (s *Snapshot) WasRemoved(id string) bool {
	if s == nil {
		return false
	}
	for _, r := range s.Removed {
		if strings.EqualFold(r, id) {
			return true
		}
	}
	return false
}

func (s *Snapshot) clone() *Snapshot {
	if s == nil {
		return nil
	}
	c := *s
	c.Models = make([]Model, len(s.Models))
	for i, m := range s.Models {
		c.Models[i] = m.clone()
	}
	c.Added = append([]string(nil), s.Added...)
	c.Removed = append([]string(nil), s.Removed...)
	return &c
}
