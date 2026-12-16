// Package antigravity adapts the official Google Antigravity CLI (`agy`).
//
// Documented headless features used (https://antigravity.google/docs/cli/headless/):
//   - `--input-format stream-json --output-format stream-json`, with the prompt
//     written to stdin as {"event":"user","message":{"content":"..."}}; when
//     stream-json input is not available, `-p <prompt>` is used instead.
//   - `--conversation <id>` to resume a conversation.
//   - `--mode plan|accept-edits` and `--dangerously-skip-permissions` (only for
//     the explicit "full" policy).
//   - `agy login --status` (exit 0 when signed in, 1 otherwise).
//
// Authentication is handled solely by `agy`; this adapter never reads the
// CLI's settings or credential storage.
package antigravity

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"strings"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/procexec"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/security"
)

// Name is the provider identifier.
const Name = "antigravity"

// maxArgPrompt is the largest prompt sent as an argv element. Linux limits a
// single argument to 128 KiB; stay well below it.
const maxArgPrompt = 96 << 10

// Adapter implements provider.Provider for the Antigravity CLI.
type Adapter struct {
	ConfiguredPath string
	Env            []string
}

// New returns an Antigravity adapter.
func New(path string) *Adapter { return &Adapter{ConfiguredPath: path} }

// Name implements provider.Provider.
func (a *Adapter) Name() string { return Name }

// WithEnv implements provider.EnvBinder.
func (a *Adapter) WithEnv(env []string) provider.Provider {
	cp := *a
	cp.Env = append([]string(nil), env...)
	return &cp
}

// Path returns the resolved executable path.
func (a *Adapter) Path() (string, error) { return a.path() }

// DisplayName implements provider.Provider.
func (a *Adapter) DisplayName() string { return "Antigravity" }

func (a *Adapter) path() (string, error) { return provider.LocateExecutable(a.ConfiguredPath, "agy") }

func (a *Adapter) env() []string {
	if a.Env != nil {
		return a.Env
	}
	return os.Environ()
}

// Detect implements provider.Provider.
func (a *Adapter) Detect(ctx context.Context) (provider.Installation, error) {
	p, err := a.path()
	if err != nil {
		return provider.Installation{}, err
	}
	return provider.CachedDetect(Name, p, func() (provider.Installation, error) {
		inst := provider.Installation{Path: p, Version: "unknown"}
		// A version flag is not documented; try it and fall back gracefully.
		vr, verr, r, err := provider.VersionAndHelp(ctx, p, 15*time.Second)
		if verr == nil && vr.ExitCode == 0 {
			if v := provider.ParseVersion(string(vr.Stdout) + " " + string(vr.Stderr)); v != "" {
				inst.Version = v
			}
		}
		help, err := provider.HelpOutput("agy", r, err)
		if err != nil {
			return inst, err
		}
		inst.Capabilities = ParseCapabilities(help)
		return inst, nil
	})
}

// ParseCapabilities derives capabilities from `agy --help` output.
func ParseCapabilities(help string) provider.Capabilities {
	flags := provider.ParseHelpFlags(help)
	c := provider.Capabilities{Flags: flags}
	c.StreamJSON = flags["--output-format"] && strings.Contains(help, "stream-json")
	c.JSONOutput = flags["--output-format"]
	c.StreamJSONInput = flags["--input-format"] && strings.Contains(help, "stream-json")
	c.Resume = flags["--conversation"]
	if flags["--effort"] {
		c.EffortLevels = provider.ParseEffortLevels(help)
	}
	c.ModelsCommand = commandListed(help, "models")
	c.UsageCommand = commandListed(help, "usage")
	if flags["--mode"] {
		for _, m := range []string{"accept-edits", "auto", "plan"} {
			if strings.Contains(help, m) {
				c.PermissionModes = append(c.PermissionModes, m)
			}
		}
	}
	return c
}

// AssessCapabilities maps Antigravity CLI's detected flags into a
// provider-neutral CapabilityProfile.
func (a *Adapter) AssessCapabilities(caps provider.Capabilities) provider.CapabilityProfile {
	detected := len(caps.Flags) > 0 || caps.StreamJSON
	headless := caps.StreamJSON && (caps.StreamJSONInput || caps.Has("-p") || caps.Has("--print") || caps.Has("--prompt"))
	return provider.CapabilityProfile{
		Detected:       detected,
		Headless:       headless,
		StreamJSON:     caps.StreamJSON,
		ReadOnly:       headless && caps.HasMode("plan"),
		Edit:           headless,
		FullAccess:     headless && caps.Has("--dangerously-skip-permissions"),
		Resume:         caps.Resume,
		ModelSelection: caps.Has("--model"),
		Effort:         caps.Has("--effort"),
		ModelDiscovery: caps.ModelsCommand,
	}
}

// DescribeModelSelection implements provider.ModelSelectionDescriber.
// `agy models` reports the models of the signed-in account and, per model,
// the effort levels it accepts, so efforts are validated per model.
func (a *Adapter) DescribeModelSelection(caps provider.Capabilities) provider.ModelSelection {
	sel := provider.ModelSelection{
		ModelFlag:      caps.Has("--model"),
		ModelList:      caps.ModelsCommand,
		EffortFlag:     caps.Has("--effort"),
		EffortLevels:   caps.EffortLevels,
		EffortPerModel: true,
		Scope:          "invocation",
	}
	if !caps.ModelsCommand {
		sel.Note = "this agy version does not list models (`agy models` not found); only an explicit --model is passed through"
	}
	return sel
}

// ModelListSource implements provider.ModelLister.
func (a *Adapter) ModelListSource() string { return "agy models" }

// ListModels implements provider.ModelLister by running `agy models`.
func (a *Adapter) ListModels(ctx context.Context) ([]provider.ModelInfo, error) {
	ms, err := a.Models(ctx)
	if err != nil {
		return nil, err
	}
	out := make([]provider.ModelInfo, 0, len(ms))
	for _, m := range ms {
		out = append(out, m.Info())
	}
	return out, nil
}

// AuthStatus implements provider.Provider using `agy login --status`.
func (a *Adapter) AuthStatus(ctx context.Context) (provider.AuthStatus, error) {
	p, err := a.path()
	if err != nil {
		return provider.AuthStatus{State: provider.AuthUnknown}, err
	}
	r, err := procexec.Run(ctx, procexec.Spec{Path: p, Args: []string{"login", "--status"}, Env: a.env(),
		Timeout: 20 * time.Second, KillGrace: time.Second, MaxStdout: 64 << 10})
	if err != nil {
		return provider.AuthStatus{State: provider.AuthUnknown, Detail: "auth status check failed: " + err.Error()}, nil
	}
	return ParseAuthStatus(r.ExitCode), nil
}

// ParseAuthStatus maps the documented exit codes of `agy login --status`.
func ParseAuthStatus(exitCode int) provider.AuthStatus {
	switch exitCode {
	case 0:
		return provider.AuthStatus{State: provider.AuthOK, Method: "native"}
	case 1:
		return provider.AuthStatus{State: provider.AuthMissing,
			Detail: "not signed in: run `agy login` manually"}
	default:
		return provider.AuthStatus{State: provider.AuthUnknown, Detail: fmt.Sprintf("`agy login --status` exited %d", exitCode)}
	}
}

// Invocation is the argv plus optional stdin for a task.
type Invocation struct {
	Args  []string
	Stdin []byte
}

// BuildInvocation constructs the argv/stdin for a task.
func BuildInvocation(req provider.TaskRequest, caps provider.Capabilities) (Invocation, error) {
	if !caps.StreamJSON {
		return Invocation{}, fmt.Errorf("%w: agy --output-format stream-json not detected", provider.ErrUnsupported)
	}
	var inv Invocation
	if caps.StreamJSONInput {
		msg, err := json.Marshal(map[string]any{"event": "user", "message": map[string]any{"content": req.Prompt}})
		if err != nil {
			return inv, err
		}
		inv.Args = []string{"--input-format", "stream-json", "--output-format", "stream-json"}
		inv.Stdin = append(msg, '\n')
	} else {
		if !caps.Has("-p") && !caps.Has("--print") && !caps.Has("--prompt") {
			return inv, fmt.Errorf("%w: agy headless mode (-p) not detected", provider.ErrUnsupported)
		}
		if len(req.Prompt) > maxArgPrompt {
			return inv, fmt.Errorf("%w: prompt of %d bytes exceeds the argument size limit and this agy version lacks --input-format stream-json; lower context.budget_tokens", provider.ErrUnsupported, len(req.Prompt))
		}
		inv.Args = []string{"-p", argPrompt(req.Prompt), "--output-format", "stream-json"}
	}
	if req.SessionID != "" {
		if !caps.Resume {
			return inv, fmt.Errorf("%w: agy --conversation not detected", provider.ErrUnsupported)
		}
		inv.Args = append(inv.Args, "--conversation", req.SessionID)
	}
	if req.Effort != "" {
		if !caps.Has("--effort") {
			return Invocation{}, fmt.Errorf("%w: agy --effort not detected", provider.ErrUnsupported)
		}
		inv.Args = append(inv.Args, "--effort", req.Effort)
	}
	if req.Model != "" && caps.Has("--model") {
		inv.Args = append(inv.Args, "--model", req.Model)
	}
	switch req.Permission {
	case provider.PermReadOnly:
		if !caps.HasMode("plan") {
			return inv, fmt.Errorf("%w: agy --mode plan (read-only) not detected", provider.ErrUnsupported)
		}
		inv.Args = append(inv.Args, "--mode", "plan")
	case provider.PermFull, provider.PermUltra:
		if !caps.Has("--dangerously-skip-permissions") {
			return inv, fmt.Errorf("%w: agy --dangerously-skip-permissions not detected", provider.ErrUnsupported)
		}
		inv.Args = append(inv.Args, "--dangerously-skip-permissions")
	case provider.PermAuto:
		if caps.HasMode("auto") {
			inv.Args = append(inv.Args, "--mode", "auto")
		} else if caps.HasMode("accept-edits") {
			inv.Args = append(inv.Args, "--mode", "accept-edits")
		}
	default:
		if caps.HasMode("accept-edits") {
			inv.Args = append(inv.Args, "--mode", "accept-edits")
		}
	}
	inv.Args = append(inv.Args, req.ExtraArgs...)
	return inv, nil
}

// argPrompt keeps a prompt passed as the value of -p from being parsed as
// an option: a prompt that starts with "-" gets a leading space, which
// changes nothing for the model.
func argPrompt(prompt string) string {
	if strings.HasPrefix(prompt, "-") {
		return " " + prompt
	}
	return prompt
}

// Execute implements provider.Provider.
func (a *Adapter) Execute(ctx context.Context, req provider.TaskRequest) (<-chan provider.Event, error) {
	inst, err := a.Detect(ctx)
	if err != nil {
		return nil, err
	}
	inv, err := BuildInvocation(req, inst.Capabilities)
	if err != nil {
		return nil, err
	}
	spec := procexec.Spec{Path: inst.Path, Args: inv.Args, Dir: req.WorkDir, Env: a.env(),
		Timeout: req.Timeout, KillGrace: req.KillGrace}
	if inv.Stdin != nil {
		spec.Stdin = bytes.NewReader(inv.Stdin)
	}
	return provider.StreamRun(ctx, spec, &Parser{resumeID: req.SessionID}), nil
}

// stepUsage totals the usage reported by step updates. agy sends several
// updates for one step (state changes, text deltas), each of which may
// repeat that step's usage, so usage is kept per step index (the latest
// report wins) instead of being added up update by update.
type stepUsage struct {
	byStep map[int]provider.Usage
	order  []int
}

func (s *stepUsage) record(step int, u provider.Usage) {
	if s.byStep == nil {
		s.byStep = map[int]provider.Usage{}
	}
	if _, ok := s.byStep[step]; !ok {
		s.order = append(s.order, step)
	}
	s.byStep[step] = u
}

func (s *stepUsage) total() provider.Usage {
	var t provider.Usage
	for _, i := range s.order {
		t.Add(s.byStep[i])
	}
	return t
}

// Parser converts agy stream-json events into provider events.
type Parser struct {
	resumeID  string
	sessionID string
	text      strings.Builder
	result    *provider.Result
	usage     stepUsage
	toolSeen  map[int]bool
	badLines  int
}

type envelope struct {
	Event          string          `json:"event"`
	ConversationID string          `json:"conversation_id"`
	Init           *initInfo       `json:"init"`
	StepUpdate     *stepUpdate     `json:"step_update"`
	Result         *resultInfo     `json:"result"`
	Raw            json.RawMessage `json:"-"`
}

type initInfo struct {
	Model          string `json:"model"`
	PermissionMode string `json:"permission_mode"`
}

type stepUpdate struct {
	ConversationID string     `json:"conversation_id"`
	StepIndex      int        `json:"step_index"`
	State          string     `json:"state"`
	StepType       string     `json:"step_type"`
	ToolName       string     `json:"tool_name"`
	TextDelta      string     `json:"text_delta"`
	ToolInfo       *toolInfo  `json:"tool_info"`
	Usage          *usageJSON `json:"usage"`
}

type toolInfo struct {
	Name       string          `json:"name"`
	Parameters json.RawMessage `json:"parameters"`
	Error      *struct {
		Type    string `json:"type"`
		Message string `json:"message"`
	} `json:"error"`
}

type resultInfo struct {
	ConversationID  string     `json:"conversation_id"`
	Status          string     `json:"status"`
	Response        string     `json:"response"`
	Error           string     `json:"error"`
	DurationSeconds float64    `json:"duration_seconds"`
	NumTurns        int        `json:"num_turns"`
	Usage           *usageJSON `json:"usage"`
}

// usageJSON mirrors the documented Antigravity headless CLI usage payload.
// Cache write tokens are not documented in agy's output format, so
// CacheWriteReported remains false unless officially exposed.
type usageJSON struct {
	InputTokens     int64  `json:"input_tokens"`
	OutputTokens    int64  `json:"output_tokens"`
	ThinkingTokens  *int64 `json:"thinking_tokens"`
	CacheReadTokens *int64 `json:"cache_read_tokens"`
	TotalTokens     int64  `json:"total_tokens"`
}

func (u *usageJSON) toUsage() provider.Usage {
	if u == nil {
		return provider.Usage{}
	}
	out := provider.Usage{
		Reported:     true,
		InputTokens:  u.InputTokens,
		OutputTokens: u.OutputTokens,
		TotalTokens:  u.TotalTokens,
	}
	if u.ThinkingTokens != nil {
		out.ThinkingTokens = *u.ThinkingTokens
		out.ThinkingReported = true
	}
	if u.CacheReadTokens != nil {
		out.CacheReadTokens = *u.CacheReadTokens
		out.CacheReadReported = true
	}
	if out.TotalTokens == 0 && (out.InputTokens > 0 || out.OutputTokens > 0) {
		out.TotalTokens = out.InputTokens + out.OutputTokens
	}
	return out
}

// Line implements provider.StreamParser.
func (p *Parser) Line(line []byte, truncated bool) []provider.Event {
	line = bytes.TrimSpace(line)
	if len(line) == 0 {
		return nil
	}
	if truncated {
		return []provider.Event{{Type: provider.EventWarning, Detail: "oversized stream line truncated"}}
	}
	var env envelope
	if err := json.Unmarshal(line, &env); err != nil {
		p.badLines++
		return nil
	}
	if env.ConversationID != "" {
		p.sessionID = env.ConversationID
	}
	switch env.Event {
	case "init":
		ev := provider.Event{Type: provider.EventInit, SessionID: env.ConversationID}
		if env.Init != nil {
			ev.Model = env.Init.Model
		}
		return []provider.Event{ev}
	case "step_update":
		return p.step(env.StepUpdate)
	case "result":
		if env.Result == nil {
			return nil
		}
		r := env.Result
		usage := p.usage.total()
		if r.Usage != nil {
			usage = r.Usage.toUsage()
		}
		res := &provider.Result{
			Text: r.Response, Status: r.Status, IsError: r.Status != "SUCCESS",
			SessionID: firstNonEmpty(r.ConversationID, p.sessionID), NumTurns: r.NumTurns,
			Duration: time.Duration(r.DurationSeconds * float64(time.Second)), Usage: usage,
		}
		if res.IsError && r.Error != "" {
			res.Text = firstNonEmpty(r.Response, r.Error)
			res.StderrTail = security.Redact(r.Error)
		}
		p.result = res
	}
	return nil
}

func (p *Parser) step(s *stepUpdate) []provider.Event {
	if s == nil {
		return nil
	}
	if s.ConversationID != "" {
		p.sessionID = s.ConversationID
	}
	if s.Usage != nil {
		p.usage.record(s.StepIndex, s.Usage.toUsage())
	}
	switch s.StepType {
	case "agent_response":
		if s.TextDelta != "" {
			p.text.WriteString(s.TextDelta)
			return []provider.Event{{Type: provider.EventText, Text: s.TextDelta}}
		}
	case "tool":
		if p.toolSeen == nil {
			p.toolSeen = map[int]bool{}
		}
		var evs []provider.Event
		name := s.ToolName
		if name == "" && s.ToolInfo != nil {
			name = s.ToolInfo.Name
		}
		if !p.toolSeen[s.StepIndex] {
			p.toolSeen[s.StepIndex] = true
			detail := ""
			if s.ToolInfo != nil {
				detail = summarizeParams(s.ToolInfo.Parameters)
			}
			evs = append(evs, provider.Event{Type: provider.EventToolUse, Tool: name, Detail: detail})
		}
		if s.ToolInfo != nil && s.ToolInfo.Error != nil {
			evs = append(evs, provider.Event{Type: provider.EventToolResult, Tool: name, IsError: true,
				Detail: provider.Truncate(security.Redact(s.ToolInfo.Error.Message), 200)})
		}
		return evs
	}
	return nil
}

// Finish implements provider.StreamParser.
func (p *Parser) Finish(res procexec.Result, runErr error) provider.Event {
	stderr := security.Redact(strings.TrimSpace(string(res.Stderr)))
	denials := permissionNotices(stderr)
	if p.result != nil {
		p.result.ExitCode = res.ExitCode
		if p.result.StderrTail == "" {
			p.result.StderrTail = tail(stderr, 2000)
		}
		p.result.PermissionDenials = denials
		if p.result.Duration == 0 {
			p.result.Duration = res.Duration
		}
		if runErr != nil {
			return provider.Event{Type: provider.EventError, Result: p.result, Err: errors.Join(provider.ErrExecution, runErr)}
		}
		if p.result.IsError {
			cat := provider.ClassifyStderr(p.result.Text + "\n" + stderr)
			return provider.Event{Type: provider.EventError, Result: p.result,
				Err: fmt.Errorf("%w: agy status %s: %s", cat, p.result.Status, provider.Truncate(p.result.Text, 300))}
		}
		return provider.Event{Type: provider.EventResult, Result: p.result}
	}
	partial := &provider.Result{Text: p.text.String(), IsError: true, SessionID: firstNonEmpty(p.sessionID, p.resumeID),
		Usage: p.usage.total(), Duration: res.Duration, ExitCode: res.ExitCode, StderrTail: tail(stderr, 2000), PermissionDenials: denials}
	if runErr != nil {
		return provider.Event{Type: provider.EventError, Result: partial, Err: errors.Join(provider.ErrExecution, runErr)}
	}
	if d := provider.CrashDetail(res, stderr); d != "" {
		return provider.Event{Type: provider.EventError, Result: partial, Err: fmt.Errorf("%w: %s", provider.ErrCrashed, d)}
	}
	msg := lastLine(stderr)
	if msg == "" {
		msg = fmt.Sprintf("agy exited with code %d without a result", res.ExitCode)
	}
	if p.badLines > 0 {
		msg += fmt.Sprintf(" (%d unparseable output lines)", p.badLines)
	}
	return provider.Event{Type: provider.EventError, Result: partial,
		Err: fmt.Errorf("%w: %s", provider.ClassifyStderr(stderr), provider.Truncate(msg, 300))}
}

// permissionNotices extracts soft-deny notices that agy prints to stderr when
// an action needed approval that a headless run cannot grant.
func permissionNotices(stderr string) []string {
	var out []string
	for _, l := range strings.Split(stderr, "\n") {
		ll := strings.ToLower(l)
		if strings.Contains(ll, "permission") && (strings.Contains(ll, "denied") || strings.Contains(ll, "not granted") || strings.Contains(ll, "requires approval")) {
			// Long enough to keep agy's own advice (an example allow rule).
			out = append(out, provider.Truncate(strings.TrimSpace(l), 600))
		}
	}
	return out
}

func summarizeParams(raw json.RawMessage) string {
	var m map[string]any
	if json.Unmarshal(raw, &m) != nil {
		return ""
	}
	for _, k := range []string{"path", "file_path", "AbsolutePath", "TargetFile", "command", "CommandLine", "query", "url"} {
		if v, ok := m[k].(string); ok && v != "" {
			return provider.Truncate(security.Redact(v), 120)
		}
	}
	return ""
}

func firstNonEmpty(vals ...string) string {
	for _, v := range vals {
		if v != "" {
			return v
		}
	}
	return ""
}

func tail(s string, n int) string {
	if len(s) <= n {
		return s
	}
	return "…" + s[len(s)-n:]
}

func lastLine(s string) string {
	lines := strings.Split(strings.TrimSpace(s), "\n")
	return strings.TrimSpace(lines[len(lines)-1])
}
