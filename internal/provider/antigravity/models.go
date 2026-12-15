package antigravity

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"regexp"
	"strings"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/procexec"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
)

// Model is one entry of `agy models`: an official model identifier available
// to the signed-in account, as the CLI printed it.
type Model struct {
	ID   string `json:"id"`
	Name string `json:"name,omitempty"`
	// Efforts are the reasoning-effort levels the CLI reports for this
	// model; nil when it does not report them.
	Efforts []string `json:"efforts,omitempty"`
	// Default is true when the CLI marks the model as its default.
	Default bool `json:"default,omitempty"`
	// The fields below are filled only from JSON output that reports them;
	// they are never derived from a model's name.
	Family          string `json:"family,omitempty"`
	DefaultEffort   string `json:"default_effort,omitempty"`
	ContextWindow   *int64 `json:"context_window,omitempty"`
	MaxOutputTokens *int64 `json:"max_output_tokens,omitempty"`
	Reasoning       *bool  `json:"reasoning,omitempty"`
	ToolCalling     *bool  `json:"tool_calling,omitempty"`
	Vision          *bool  `json:"vision,omitempty"`
}

// Info converts the entry to the provider-neutral ModelInfo.
func (m Model) Info() provider.ModelInfo {
	return provider.ModelInfo{
		ID: m.ID, DisplayName: m.Name, Family: m.Family, Efforts: m.Efforts, DefaultEffort: m.DefaultEffort,
		Default: m.Default, ContextWindow: m.ContextWindow, MaxOutputTokens: m.MaxOutputTokens,
		Reasoning: m.Reasoning, ToolCalling: m.ToolCalling, Vision: m.Vision,
	}
}

// ErrModelsFormat is returned when `agy models` printed something
// ROrchestrator does not recognize. No model is invented in that case.
var ErrModelsFormat = errors.New("unrecognized `agy models` output")

// Models runs `agy models` in the adapter's environment.
func (a *Adapter) Models(ctx context.Context) ([]Model, error) {
	p, err := a.path()
	if err != nil {
		return nil, err
	}
	r, err := procexec.Run(ctx, procexec.Spec{Path: p, Args: []string{"models"}, Env: a.env(),
		Timeout: 20 * time.Second, KillGrace: time.Second, MaxStdout: 512 << 10, MaxStderr: 32 << 10})
	if err != nil {
		return nil, fmt.Errorf("agy models: %w", err)
	}
	if r.ExitCode != 0 {
		msg := strings.ToLower(string(r.Stderr) + " " + string(r.Stdout))
		switch {
		case strings.Contains(msg, "unknown command") || strings.Contains(msg, "unrecognized"):
			return nil, fmt.Errorf("%w: this agy version has no `models` command", provider.ErrUnsupported)
		case strings.Contains(msg, "not logged in") || strings.Contains(msg, "sign in") || strings.Contains(msg, "login"):
			return nil, fmt.Errorf("%w: agy is not signed in", provider.ErrAuth)
		}
		return nil, fmt.Errorf("agy models exited %d", r.ExitCode)
	}
	return ParseModels(r.Stdout)
}

var (
	modelIDRe   = regexp.MustCompile(`^[A-Za-z0-9][A-Za-z0-9._:/@-]*$`)
	headerWords = []string{"available", "models", "model", "name", "id", "usage", "current", "default model"}
	effortKeys  = []string{"efforts", "supportedEfforts", "supported_efforts", "effortLevels", "effort_levels", "reasoningEfforts", "reasoning_efforts", "thinkingLevels", "thinking_levels"}
	idKeys      = []string{"id", "model", "modelId", "model_id", "slug", "name"}
	nameKeys2   = []string{"displayName", "display_name", "label", "title", "name"}
	familyKeys  = []string{"family", "modelFamily", "model_family"}
	ctxKeys     = []string{"contextWindow", "context_window", "inputTokenLimit", "input_token_limit", "maxInputTokens", "max_input_tokens"}
	outKeys     = []string{"maxOutputTokens", "max_output_tokens", "outputTokenLimit", "output_token_limit"}
	defEffKeys  = []string{"defaultEffort", "default_effort", "defaultReasoningEffort", "default_reasoning_effort"}
	visionKeys  = []string{"vision", "supportsVision", "supports_vision", "supportsImages", "supports_images"}
	toolKeys    = []string{"toolCalling", "tool_calling", "supportsTools", "supports_tools", "functionCalling", "function_calling"}
	reasonKeys  = []string{"reasoning", "thinking", "supportsThinking", "supports_thinking", "supportsReasoning", "supports_reasoning"}
)

// ParseModels parses `agy models` output: a JSON document (array of model
// objects, or an object holding one) or a plain list with one model per
// line, identifier first. Lines that are not model entries are skipped.
// When no entry is recognized, ErrModelsFormat is returned and no model is
// invented.
func ParseModels(b []byte) ([]Model, error) {
	text := strings.TrimSpace(string(b))
	if text == "" {
		return nil, fmt.Errorf("%w: empty output", ErrModelsFormat)
	}
	if text[0] == '{' || text[0] == '[' {
		return parseModelsJSON([]byte(text))
	}
	var out []Model
	seen := map[string]bool{}
	for _, line := range strings.Split(text, "\n") {
		t := strings.TrimSpace(line)
		if t == "" || strings.HasPrefix(t, "#") || strings.Trim(t, "-=─ ") == "" {
			continue
		}
		def := false
		for _, bullet := range []string{"* ", "- ", "• ", "> "} {
			if strings.HasPrefix(t, bullet) {
				def = def || bullet == "* " || bullet == "> "
				t = strings.TrimSpace(t[len(bullet):])
			}
		}
		fields := strings.Fields(t)
		if len(fields) == 0 {
			continue
		}
		id := strings.TrimSuffix(fields[0], ",")
		if strings.HasSuffix(id, ":") || isHeaderWord(id) || !modelIDRe.MatchString(id) || !looksLikeModelID(id) {
			continue
		}
		rest := strings.TrimSpace(strings.TrimPrefix(t, fields[0]))
		if strings.Contains(strings.ToLower(rest), "(default)") || strings.Contains(strings.ToLower(rest), "[default]") {
			def = true
		}
		name := strings.TrimSpace(strings.NewReplacer("(default)", "", "[default]", "", "(current)", "").Replace(rest))
		name = strings.Trim(name, "-–— \t")
		if seen[id] {
			continue
		}
		seen[id] = true
		out = append(out, Model{ID: id, Name: name, Default: def})
	}
	if len(out) == 0 {
		return nil, fmt.Errorf("%w: no model identifiers found", ErrModelsFormat)
	}
	return out, nil
}

func isHeaderWord(s string) bool {
	l := strings.ToLower(strings.TrimSuffix(s, ":"))
	for _, h := range headerWords {
		if l == h {
			return true
		}
	}
	return false
}

// looksLikeModelID requires a letter plus a digit or separator, so prose
// words ("Available", "Use") are not taken for identifiers.
func looksLikeModelID(s string) bool {
	hasLetter, hasMark := false, false
	for _, r := range s {
		switch {
		case r >= 'a' && r <= 'z', r >= 'A' && r <= 'Z':
			hasLetter = true
		case r >= '0' && r <= '9', r == '-', r == '.', r == '_', r == '/', r == ':', r == '@':
			hasMark = true
		}
	}
	return hasLetter && hasMark
}

func parseModelsJSON(b []byte) ([]Model, error) {
	var root any
	if err := json.Unmarshal(b, &root); err != nil {
		return nil, fmt.Errorf("%w: %v", ErrModelsFormat, err)
	}
	var items []any
	switch x := root.(type) {
	case []any:
		items = x
	case map[string]any:
		for _, k := range []string{"models", "data", "items", "available"} {
			if arr, ok := x[k].([]any); ok {
				items = arr
				break
			}
		}
	}
	var out []Model
	seen := map[string]bool{}
	for _, it := range items {
		var m Model
		switch y := it.(type) {
		case string:
			m.ID = y
		case map[string]any:
			m.ID = firstString(y, idKeys)
			if n := firstString(y, nameKeys2); n != m.ID {
				m.Name = n
			}
			if d, ok := y["default"].(bool); ok {
				m.Default = d
			}
			m.Family = firstString(y, familyKeys)
			if e := strings.ToLower(firstString(y, defEffKeys)); knownEffort(e) {
				m.DefaultEffort = e
			}
			caps, _ := y["capabilities"].(map[string]any)
			m.ContextWindow = firstPositiveInt(y, caps, ctxKeys)
			m.MaxOutputTokens = firstPositiveInt(y, caps, outKeys)
			m.Vision = firstBool(y, caps, visionKeys)
			m.ToolCalling = firstBool(y, caps, toolKeys)
			m.Reasoning = firstBool(y, caps, reasonKeys)
			for _, k := range effortKeys {
				if arr, ok := y[k].([]any); ok {
					for _, e := range arr {
						if s, ok := e.(string); ok && knownEffort(s) {
							m.Efforts = append(m.Efforts, strings.ToLower(s))
						}
					}
					break
				}
			}
		}
		if m.ID == "" || !modelIDRe.MatchString(m.ID) || seen[m.ID] {
			continue
		}
		seen[m.ID] = true
		out = append(out, m)
	}
	if len(out) == 0 {
		return nil, fmt.Errorf("%w: no model entries in JSON output", ErrModelsFormat)
	}
	return out, nil
}

func knownEffort(s string) bool {
	for _, k := range provider.KnownEffortLevels {
		if strings.EqualFold(s, k) {
			return true
		}
	}
	return false
}

// firstPositiveInt returns the first positive integer value reported under
// one of keys, at the top level or in the "capabilities" object.
func firstPositiveInt(top, caps map[string]any, keys []string) *int64 {
	for _, src := range []map[string]any{top, caps} {
		for _, k := range keys {
			if f, ok := src[k].(float64); ok && f > 0 && f == float64(int64(f)) {
				v := int64(f)
				return &v
			}
		}
	}
	return nil
}

// firstBool returns the first boolean value reported under one of keys, at
// the top level or in the "capabilities" object.
func firstBool(top, caps map[string]any, keys []string) *bool {
	for _, src := range []map[string]any{top, caps} {
		for _, k := range keys {
			if b, ok := src[k].(bool); ok {
				return &b
			}
		}
	}
	return nil
}
