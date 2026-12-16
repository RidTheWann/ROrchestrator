// Package claude adapts the official Claude Code CLI (`claude`).
//
// It uses only documented, detected flags: `-p/--print` with the prompt on
// stdin, `--output-format stream-json` (with `--verbose`, which print mode
// requires for stream-json), `--resume`, `--permission-mode`, `--allowedTools`,
// `--disallowedTools`, `--mcp-config`, `--plugin-dir` and `--model`. Authentication is delegated entirely to
// `claude auth status` / the CLI's own login.
package claude

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"regexp"
	"strings"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/procexec"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/security"
)

// Name is the provider identifier.
const Name = "claude"

// Adapter implements provider.Provider for Claude Code.
type Adapter struct {
	// ConfiguredPath overrides PATH lookup.
	ConfiguredPath string
	// Env, when non-nil, replaces the inherited environment of subprocesses.
	Env []string
}

// New returns a Claude Code adapter.
func New(path string) *Adapter { return &Adapter{ConfiguredPath: path} }

// Name implements provider.Provider.
func (a *Adapter) Name() string { return Name }

// WithEnv implements provider.EnvBinder: the copy runs every subprocess with
// exactly env, so an account's CLAUDE_CONFIG_DIR never leaks into the parent
// process or into concurrent invocations of other accounts.
func (a *Adapter) WithEnv(env []string) provider.Provider {
	cp := *a
	cp.Env = append([]string(nil), env...)
	return &cp
}

// Path returns the resolved executable path.
func (a *Adapter) Path() (string, error) { return a.path() }

// DisplayName implements provider.Provider.
func (a *Adapter) DisplayName() string { return "Claude Code" }

func (a *Adapter) path() (string, error) {
	return provider.LocateExecutable(a.ConfiguredPath, "claude")
}

// Detect implements provider.Provider.
func (a *Adapter) Detect(ctx context.Context) (provider.Installation, error) {
	p, err := a.path()
	if err != nil {
		return provider.Installation{}, err
	}
	return provider.CachedDetect(Name, p, func() (provider.Installation, error) {
		inst := provider.Installation{Path: p}
		v, verr, r, err := provider.VersionAndHelp(ctx, p, 15*time.Second)
		if verr == nil && v.ExitCode == 0 {
			inst.Version = provider.ParseVersion(string(v.Stdout))
		}
		help, err := provider.HelpOutput("claude", r, err)
		if err != nil {
			return inst, err
		}
		inst.Capabilities = ParseCapabilities(help)
		return inst, nil
	})
}

// ParseCapabilities derives capabilities from `claude --help` output.
func ParseCapabilities(help string) provider.Capabilities {
	flags := provider.ParseHelpFlags(help)
	c := provider.Capabilities{Flags: flags}
	c.StreamJSON = strings.Contains(help, "stream-json") && flags["--output-format"]
	c.JSONOutput = flags["--output-format"]
	c.StreamJSONInput = flags["--input-format"] && strings.Contains(help, "stream-json")
	c.Resume = flags["--resume"] || flags["-r"]
	if flags["--permission-mode"] {
		c.PermissionModes = parseChoices(help, "--permission-mode")
	}
	if flags["--effort"] {
		c.EffortLevels = provider.ParseEffortLevels(help)
	}
	if flags["--model"] {
		c.DocumentedModels = provider.ParseDocumentedModels(help)
	}
	return c
}

// DescribeModelSelection implements provider.ModelSelectionDescriber.
// Claude Code has no command that lists the models of the signed-in
// account: --model takes an alias or a full model name, validated by Claude
// Code itself. Effort levels documented for --effort apply to every model.
func (a *Adapter) DescribeModelSelection(caps provider.Capabilities) provider.ModelSelection {
	return provider.ModelSelection{
		ModelFlag:        caps.Has("--model"),
		ModelList:        false,
		EffortFlag:       caps.Has("--effort"),
		EffortLevels:     caps.EffortLevels,
		EffortPerModel:   false,
		Scope:            "invocation",
		DocumentedModels: caps.DocumentedModels,
		Note:             "Claude Code has no command that lists models; --model takes an alias or a full model name, checked by Claude Code itself",
	}
}

// AssessCapabilities maps Claude Code's detected CLI flags into a
// provider-neutral CapabilityProfile.
func (a *Adapter) AssessCapabilities(caps provider.Capabilities) provider.CapabilityProfile {
	detected := len(caps.Flags) > 0 || caps.StreamJSON
	headless := caps.StreamJSON && (caps.Has("-p") || caps.Has("--print"))
	return provider.CapabilityProfile{
		Detected:       detected,
		Headless:       headless,
		StreamJSON:     caps.StreamJSON,
		ReadOnly:       headless,
		Edit:           headless,
		FullAccess:     headless && caps.HasMode("bypassPermissions"),
		Resume:         caps.Resume,
		ModelSelection: caps.Has("--model"),
		Effort:         caps.Has("--effort"),
		ModelDiscovery: caps.ModelsCommand,
	}
}

var quotedRe = regexp.MustCompile(`"([A-Za-z]+)"`)

// parseChoices extracts the quoted values of the "(choices: ...)" list that
// follows flag in help text.
func parseChoices(help, flag string) []string {
	i := strings.Index(help, flag)
	if i < 0 {
		return nil
	}
	rest := help[i:]
	if len(rest) > 800 {
		rest = rest[:800]
	}
	j := strings.Index(rest, "choices:")
	if j < 0 {
		return nil
	}
	rest = rest[j:]
	if k := strings.Index(rest, ")"); k >= 0 {
		rest = rest[:k]
	}
	var out []string
	for _, m := range quotedRe.FindAllStringSubmatch(rest, -1) {
		out = append(out, m[1])
	}
	return out
}

// authJSON is the subset of `claude auth status --json` that ROrchestrator
// reads. Account identifiers and e-mail addresses are deliberately not
// decoded so they can never be logged or displayed.
type authJSON struct {
	LoggedIn        *bool   `json:"loggedIn"`
	AuthMethod      string  `json:"authMethod"`
	APIProvider     string  `json:"apiProvider"`
	ConfigDirectory string  `json:"configDirectory"`
	LoginExpiresAt  *string `json:"loginExpiresAt"`
}

// AuthStatus implements provider.Provider.
func (a *Adapter) AuthStatus(ctx context.Context) (provider.AuthStatus, error) {
	p, err := a.path()
	if err != nil {
		return provider.AuthStatus{State: provider.AuthUnknown}, err
	}
	r, err := procexec.Run(ctx, procexec.Spec{Path: p, Args: []string{"auth", "status", "--json"}, Env: a.Env,
		Timeout: 20 * time.Second, KillGrace: time.Second, MaxStdout: 256 << 10})
	if err != nil {
		return provider.AuthStatus{State: provider.AuthUnknown, Detail: "auth status check failed: " + err.Error()}, nil
	}
	return ParseAuthStatus(r.Stdout, r.ExitCode), nil
}

// ParseAuthStatus interprets `claude auth status --json` output. A login
// whose reported end date has passed is not a valid sign-in.
func ParseAuthStatus(stdout []byte, exitCode int) provider.AuthStatus {
	return parseAuthStatusAt(stdout, exitCode, time.Now())
}

func parseAuthStatusAt(stdout []byte, exitCode int, now time.Time) provider.AuthStatus {
	var aj authJSON
	if err := json.Unmarshal(stdout, &aj); err != nil || aj.LoggedIn == nil {
		if exitCode != 0 {
			return provider.AuthStatus{State: provider.AuthUnknown, Detail: fmt.Sprintf("`claude auth status` exited %d with unrecognized output", exitCode)}
		}
		return provider.AuthStatus{State: provider.AuthUnknown, Detail: "unrecognized `claude auth status` output"}
	}
	st := provider.AuthStatus{Method: aj.AuthMethod}
	if aj.APIProvider != "" && aj.APIProvider != "firstParty" {
		st.Detail = "provider: " + aj.APIProvider
	}
	switch {
	case !*aj.LoggedIn:
		st.State = provider.AuthMissing
		st.Detail = "run `claude` and sign in, or `claude auth login`"
	case loginExpired(aj.LoginExpiresAt, now):
		st.State = provider.AuthExpired
		st.Detail = "the stored sign-in has passed its expected end date: run `claude` and sign in again, or `claude auth login`"
	default:
		st.State = provider.AuthOK
	}
	return st
}

// loginExpired reports whether a reported loginExpiresAt lies before now.
// A missing or unparseable value is not treated as expired.
func loginExpired(expiresAt *string, now time.Time) bool {
	if expiresAt == nil || *expiresAt == "" {
		return false
	}
	t, err := time.Parse(time.RFC3339, *expiresAt)
	return err == nil && t.Before(now)
}

// ProfileAuth is the verified state of one CLAUDE_CONFIG_DIR profile.
type ProfileAuth struct {
	provider.AuthStatus
	// ConfigDirectory is the directory the CLI reported using ("" when the
	// installed version does not report it).
	ConfigDirectory string `json:"config_directory,omitempty"`
	// DirVerified is true when the CLI confirmed it used the expected
	// profile directory.
	DirVerified bool `json:"dir_verified"`
}

// ProfileAuthMethod is the only `claude auth status` authMethod that is a
// login stored inside the configuration directory itself. The others
// (oauth_token, api_key, api_key_helper, third_party) come from environment
// variables or settings that apply regardless of CLAUDE_CONFIG_DIR, so they
// do not prove that the profile has its own sign-in.
const ProfileAuthMethod = "claude.ai"

// ParseProfileAuth interprets `claude auth status --json` for an account
// profile. expectDir is the absolute CLAUDE_CONFIG_DIR the child received;
// when empty the account uses the CLI's own global login and no isolation
// is checked. now is injected for tests.
func ParseProfileAuth(stdout []byte, exitCode int, expectDir string, now time.Time) ProfileAuth {
	var aj authJSON
	if err := json.Unmarshal(stdout, &aj); err != nil || aj.LoggedIn == nil {
		st := parseAuthStatusAt(stdout, exitCode, now)
		return ProfileAuth{AuthStatus: st}
	}
	out := ProfileAuth{ConfigDirectory: aj.ConfigDirectory}
	out.Method = aj.AuthMethod
	if expectDir != "" && aj.ConfigDirectory != "" {
		out.DirVerified = samePath(aj.ConfigDirectory, expectDir)
		if !out.DirVerified {
			out.State = provider.AuthNotIsolated
			out.Detail = "the CLI reported a different configuration directory than this profile; the profile is not isolated"
			return out
		}
	}
	if !*aj.LoggedIn {
		out.State = provider.AuthMissing
		out.Detail = "not signed in: run `RO accounts login <id>`"
		return out
	}
	if loginExpired(aj.LoginExpiresAt, now) {
		out.State = provider.AuthExpired
		out.Detail = "the stored sign-in has passed its expected end date: run `RO accounts login <id>`"
		return out
	}
	if expectDir != "" && aj.AuthMethod != "" && aj.AuthMethod != ProfileAuthMethod {
		out.State = provider.AuthNotIsolated
		out.Detail = fmt.Sprintf("signed in through %q, which comes from the environment or settings rather than this profile's own login", aj.AuthMethod)
		return out
	}
	out.State = provider.AuthOK
	if expectDir != "" && aj.ConfigDirectory == "" {
		out.Detail = "this claude version does not report its configuration directory; isolation could not be confirmed"
	}
	return out
}

func samePath(a, b string) bool {
	ca, cb := filepath.Clean(a), filepath.Clean(b)
	if ca == cb {
		return true
	}
	ra, err1 := filepath.EvalSymlinks(ca)
	rb, err2 := filepath.EvalSymlinks(cb)
	return err1 == nil && err2 == nil && ra == rb
}

// ProfileAuthStatus runs `claude auth status --json` under env and verifies
// the profile directory.
func (a *Adapter) ProfileAuthStatus(ctx context.Context, expectDir string) (ProfileAuth, error) {
	p, err := a.path()
	if err != nil {
		return ProfileAuth{AuthStatus: provider.AuthStatus{State: provider.AuthUnavailable, Detail: err.Error()}}, err
	}
	r, err := procexec.Run(ctx, procexec.Spec{Path: p, Args: []string{"auth", "status", "--json"}, Env: a.env(),
		Timeout: 20 * time.Second, KillGrace: time.Second, MaxStdout: 256 << 10})
	if err != nil {
		return ProfileAuth{AuthStatus: provider.AuthStatus{State: provider.AuthUnknown, Detail: "auth status check failed: " + err.Error()}}, nil
	}
	return ParseProfileAuth(r.Stdout, r.ExitCode, expectDir, time.Now()), nil
}

// LoginArgs is the official interactive sign-in command.
func LoginArgs() []string { return []string{"auth", "login"} }

// BrowserToolRule pre-approves the Claude in Chrome tools.
const BrowserToolRule = "mcp__claude-in-chrome"

// BuildArgs constructs the argv for a task. Only flags present in caps are
// used; the prompt itself is sent on stdin so it never appears in process
// listings and is not limited by argument-length limits.
func BuildArgs(req provider.TaskRequest, caps provider.Capabilities) ([]string, error) {
	if !caps.Has("-p") && !caps.Has("--print") {
		return nil, fmt.Errorf("%w: claude print mode (-p) not detected", provider.ErrUnsupported)
	}
	if !caps.StreamJSON {
		return nil, fmt.Errorf("%w: claude --output-format stream-json not detected", provider.ErrUnsupported)
	}
	args := []string{"-p"}
	if req.MCPConfig != "" {
		if !caps.Has("--mcp-config") {
			return nil, fmt.Errorf("%w: claude --mcp-config not detected", provider.ErrUnsupported)
		}
		// --mcp-config takes a variadic list, so another flag must follow it.
		args = append(args, "--mcp-config", req.MCPConfig)
	}
	if len(req.PluginDirs) > 0 && !caps.Has("--plugin-dir") {
		return nil, fmt.Errorf("%w: claude --plugin-dir not detected", provider.ErrUnsupported)
	}
	for _, d := range req.PluginDirs {
		args = append(args, "--plugin-dir", d)
	}
	args = append(args, "--output-format", "stream-json")
	if caps.Has("--verbose") {
		args = append(args, "--verbose")
	}
	if req.SessionID != "" {
		if !caps.Resume {
			return nil, fmt.Errorf("%w: claude --resume not detected", provider.ErrUnsupported)
		}
		args = append(args, "--resume", req.SessionID)
	}
	if req.Model != "" && caps.Has("--model") {
		args = append(args, "--model", req.Model)
	}
	if req.Effort != "" {
		if !caps.Has("--effort") {
			return nil, fmt.Errorf("%w: claude --effort not detected", provider.ErrUnsupported)
		}
		args = append(args, "--effort", req.Effort)
	}
	allowed := append([]string(nil), req.AllowedTools...)
	disallowed := append([]string(nil), req.DisallowedTools...)
	mode := ""
	switch req.Permission {
	case provider.PermReadOnly:
		// Read-only: only read/search tools are pre-approved and every
		// mutating tool is explicitly denied.
		allowed = []string{"Read", "Grep", "Glob"}
		disallowed = append(disallowed, "Edit", "Write", "MultiEdit", "NotebookEdit", "Bash", "WebFetch")
		if caps.HasMode("dontAsk") {
			mode = "dontAsk"
		} else if caps.HasMode("plan") {
			mode = "plan"
		}
	case provider.PermFull, provider.PermUltra:
		if !caps.HasMode("bypassPermissions") {
			return nil, fmt.Errorf("%w: claude permission mode bypassPermissions not detected", provider.ErrUnsupported)
		}
		mode = "bypassPermissions"
		if req.Permission == provider.PermUltra {
			// Ultra bypass: no deny rules either.
			disallowed = nil
		}
	case provider.PermAuto:
		switch {
		case caps.HasMode("auto"):
			mode = "auto"
		case caps.HasMode("acceptEdits"):
			mode = "acceptEdits"
		}
	default: // edit
		if caps.HasMode("acceptEdits") {
			mode = "acceptEdits"
		}
	}
	if req.Browser && req.Permission != provider.PermReadOnly {
		if !caps.Has("--chrome") {
			return nil, fmt.Errorf("%w: claude --chrome not detected (update Claude Code with `claude update`)", provider.ErrUnsupported)
		}
		args = append(args, "--chrome")
		if !provider.IsBypass(req.Permission) {
			// The browser tools cannot be approved in a headless run.
			allowed = append(allowed, BrowserToolRule)
		}
	}
	if mode != "" {
		args = append(args, "--permission-mode", mode)
	}
	if caps.Has("--permission-prompts") && !provider.IsBypass(req.Permission) {
		// Nobody can answer prompts in a headless run: deny instead of hang.
		args = append(args, "--permission-prompts", "none")
	}
	if len(allowed) > 0 && (caps.Has("--allowedTools") || caps.Has("--allowed-tools")) {
		args = append(args, "--allowedTools", strings.Join(allowed, ","))
	}
	if len(disallowed) > 0 && (caps.Has("--disallowedTools") || caps.Has("--disallowed-tools")) {
		args = append(args, "--disallowedTools", strings.Join(disallowed, ","))
	}
	args = append(args, req.ExtraArgs...)
	return args, nil
}

// Execute implements provider.Provider.
func (a *Adapter) Execute(ctx context.Context, req provider.TaskRequest) (<-chan provider.Event, error) {
	inst, err := a.Detect(ctx)
	if err != nil {
		return nil, err
	}
	args, err := BuildArgs(req, inst.Capabilities)
	if err != nil {
		return nil, err
	}
	spec := procexec.Spec{
		Path: inst.Path, Args: args, Dir: req.WorkDir, Env: a.env(),
		Stdin: strings.NewReader(req.Prompt), Timeout: req.Timeout, KillGrace: req.KillGrace,
	}
	return provider.StreamRun(ctx, spec, &Parser{resumeID: req.SessionID}), nil
}

func (a *Adapter) env() []string {
	if a.Env != nil {
		return a.Env
	}
	return os.Environ()
}

// Parser converts Claude Code stream-json lines into provider events.
type Parser struct {
	resumeID  string
	sessionID string
	result    *provider.Result
	text      strings.Builder
	usage     msgUsage
	badLines  int
}

// msgUsage totals the usage of a run's assistant messages. Claude Code
// emits one stream-json line per content block of a message, each carrying
// the usage of the whole message, so usage is kept per message ID (the
// latest report wins) instead of being added up line by line.
type msgUsage struct {
	byID  map[string]provider.Usage
	order []string
	anon  provider.Usage // messages without an ID
}

func (m *msgUsage) record(id string, u provider.Usage) {
	if id == "" {
		m.anon.Add(u)
		return
	}
	if m.byID == nil {
		m.byID = map[string]provider.Usage{}
	}
	if _, ok := m.byID[id]; !ok {
		m.order = append(m.order, id)
	}
	m.byID[id] = u
}

func (m *msgUsage) total() provider.Usage {
	t := m.anon
	for _, id := range m.order {
		t.Add(m.byID[id])
	}
	return t
}

type streamLine struct {
	Type              string          `json:"type"`
	Subtype           string          `json:"subtype"`
	SessionID         string          `json:"session_id"`
	Model             string          `json:"model"`
	Message           *message        `json:"message"`
	Result            *string         `json:"result"`
	IsError           bool            `json:"is_error"`
	NumTurns          int             `json:"num_turns"`
	DurationMS        int64           `json:"duration_ms"`
	TotalCostUSD      *float64        `json:"total_cost_usd"`
	Usage             *usageJSON      `json:"usage"`
	PermissionDenials json.RawMessage `json:"permission_denials"`
	Errors            []string        `json:"errors"`
	RateLimitInfo     *rateLimitJSON  `json:"rate_limit_info"`
}

// rateLimitJSON is the documented SDKRateLimitInfo payload of a
// `rate_limit_event` stream-json message.
type rateLimitJSON struct {
	Status        string   `json:"status"`
	ResetsAt      *float64 `json:"resetsAt"`
	RateLimitType string   `json:"rateLimitType"`
	Utilization   *float64 `json:"utilization"`
}

// toInfo converts the payload without inventing values. The CLI documents
// utilization as the fraction of the window used (usually 0-1; above 1 when
// usage runs past a window's cap), so it is scaled to a percentage as is.
func (r *rateLimitJSON) toInfo() *provider.RateLimitInfo {
	if r == nil || r.Status == "" {
		return nil
	}
	info := &provider.RateLimitInfo{Status: r.Status, Window: r.RateLimitType}
	if r.ResetsAt != nil && *r.ResetsAt > 0 {
		t := time.Unix(int64(*r.ResetsAt), 0).UTC()
		info.ResetAt = &t
	}
	if r.Utilization != nil && *r.Utilization >= 0 {
		u := *r.Utilization * 100
		info.UsedPct = &u
	}
	return info
}

type message struct {
	ID      string          `json:"id"`
	Content json.RawMessage `json:"content"`
	Usage   *usageJSON      `json:"usage"`
}

type contentBlock struct {
	Type      string          `json:"type"`
	Text      string          `json:"text"`
	Name      string          `json:"name"`
	Input     json.RawMessage `json:"input"`
	IsError   bool            `json:"is_error"`
	ToolUseID string          `json:"tool_use_id"`
}

type usageJSON struct {
	InputTokens              int64  `json:"input_tokens"`
	OutputTokens             int64  `json:"output_tokens"`
	CacheReadInputTokens     *int64 `json:"cache_read_input_tokens"`
	CacheCreationInputTokens *int64 `json:"cache_creation_input_tokens"`
}

func (u *usageJSON) toUsage() provider.Usage {
	if u == nil {
		return provider.Usage{}
	}
	out := provider.Usage{
		Reported:     true,
		InputTokens:  u.InputTokens,
		OutputTokens: u.OutputTokens,
	}
	if u.CacheReadInputTokens != nil {
		out.CacheReadTokens = *u.CacheReadInputTokens
		out.CacheReadReported = true
	}
	if u.CacheCreationInputTokens != nil {
		out.CacheWriteTokens = *u.CacheCreationInputTokens
		out.CacheWriteReported = true
	}
	out.TotalTokens = out.InputTokens + out.OutputTokens + out.CacheReadTokens + out.CacheWriteTokens
	return out
}

// Line implements provider.StreamParser.
func (p *Parser) Line(line []byte, truncated bool) []provider.Event {
	line = trimSpace(line)
	if len(line) == 0 {
		return nil
	}
	if truncated {
		return []provider.Event{{Type: provider.EventWarning, Detail: "oversized stream line truncated"}}
	}
	var sl streamLine
	if err := json.Unmarshal(line, &sl); err != nil {
		p.badLines++
		return nil
	}
	if sl.SessionID != "" {
		p.sessionID = sl.SessionID
	}
	switch sl.Type {
	case "system":
		if sl.Subtype == "init" {
			return []provider.Event{{Type: provider.EventInit, SessionID: sl.SessionID, Model: sl.Model}}
		}
	case "rate_limit_event":
		if info := sl.RateLimitInfo.toInfo(); info != nil {
			return []provider.Event{{Type: provider.EventRateLimit, RateLimit: info}}
		}
	case "assistant":
		return p.assistant(sl)
	case "user":
		return p.toolResults(sl)
	case "result":
		res := &provider.Result{
			IsError: sl.IsError || (sl.Subtype != "" && sl.Subtype != "success"), Status: sl.Subtype,
			SessionID: firstNonEmpty(sl.SessionID, p.sessionID), NumTurns: sl.NumTurns,
			Duration: time.Duration(sl.DurationMS) * time.Millisecond,
		}
		if sl.Result != nil {
			res.Text = *sl.Result
		} else if len(sl.Errors) > 0 {
			res.Text = strings.Join(sl.Errors, "; ")
		}
		if sl.Usage != nil {
			res.Usage = sl.Usage.toUsage()
		} else {
			res.Usage = p.usage.total()
		}
		if sl.TotalCostUSD != nil {
			res.Usage.CostUSD, res.Usage.CostReported = *sl.TotalCostUSD, true
		}
		res.PermissionDenials = parseDenials(sl.PermissionDenials)
		p.result = res
	}
	return nil
}

func (p *Parser) assistant(sl streamLine) []provider.Event {
	if sl.Message == nil {
		return nil
	}
	if sl.Message.Usage != nil {
		p.usage.record(sl.Message.ID, sl.Message.Usage.toUsage())
	}
	var blocks []contentBlock
	if err := json.Unmarshal(sl.Message.Content, &blocks); err != nil {
		return nil
	}
	var evs []provider.Event
	for _, b := range blocks {
		switch b.Type {
		case "text":
			if b.Text != "" {
				p.text.WriteString(b.Text)
				evs = append(evs, provider.Event{Type: provider.EventText, Text: b.Text})
			}
		case "tool_use":
			evs = append(evs, provider.Event{Type: provider.EventToolUse, Tool: b.Name, Detail: summarizeToolInput(b.Input)})
		}
	}
	return evs
}

func (p *Parser) toolResults(sl streamLine) []provider.Event {
	if sl.Message == nil {
		return nil
	}
	var blocks []contentBlock
	if err := json.Unmarshal(sl.Message.Content, &blocks); err != nil {
		return nil
	}
	var evs []provider.Event
	for _, b := range blocks {
		if b.Type == "tool_result" && b.IsError {
			evs = append(evs, provider.Event{Type: provider.EventToolResult, IsError: true})
		}
	}
	return evs
}

// Finish implements provider.StreamParser.
func (p *Parser) Finish(res procexec.Result, runErr error) provider.Event {
	stderr := security.Redact(strings.TrimSpace(string(res.Stderr)))
	if p.result != nil {
		p.result.ExitCode = res.ExitCode
		p.result.StderrTail = tail(stderr, 2000)
		if p.result.Duration == 0 {
			p.result.Duration = res.Duration
		}
		if runErr != nil {
			return provider.Event{Type: provider.EventError, Result: p.result, Err: errors.Join(provider.ErrExecution, runErr)}
		}
		if p.result.IsError {
			cat := provider.ClassifyStderr(p.result.Text + "\n" + stderr)
			return provider.Event{Type: provider.EventError, Result: p.result,
				Err: fmt.Errorf("%w: %s", cat, provider.Truncate(firstNonEmpty(p.result.Text, p.result.Status), 300))}
		}
		return provider.Event{Type: provider.EventResult, Result: p.result}
	}
	partial := &provider.Result{
		Text: p.text.String(), IsError: true, SessionID: firstNonEmpty(p.sessionID, p.resumeID),
		Usage: p.usage.total(), Duration: res.Duration, ExitCode: res.ExitCode, StderrTail: tail(stderr, 2000),
	}
	var err error
	switch {
	case runErr != nil:
		err = errors.Join(provider.ErrExecution, runErr)
	case provider.CrashDetail(res, stderr) != "":
		err = fmt.Errorf("%w: %s", provider.ErrCrashed, provider.CrashDetail(res, stderr))
	default:
		cat := provider.ClassifyStderr(stderr)
		msg := provider.Truncate(lastLine(stderr), 300)
		if msg == "" {
			msg = fmt.Sprintf("claude exited with code %d without a result", res.ExitCode)
		}
		if p.badLines > 0 {
			msg += fmt.Sprintf(" (%d unparseable output lines)", p.badLines)
		}
		err = fmt.Errorf("%w: %s", cat, msg)
	}
	return provider.Event{Type: provider.EventError, Result: partial, Err: err}
}

// summarizeToolInput extracts a short, redacted description of a tool call.
func summarizeToolInput(raw json.RawMessage) string {
	var m map[string]any
	if json.Unmarshal(raw, &m) != nil {
		return ""
	}
	for _, k := range []string{"file_path", "path", "command", "pattern", "url", "description"} {
		if v, ok := m[k].(string); ok && v != "" {
			return provider.Truncate(security.Redact(v), 120)
		}
	}
	return ""
}

func parseDenials(raw json.RawMessage) []string {
	if len(raw) == 0 {
		return nil
	}
	var items []map[string]any
	if json.Unmarshal(raw, &items) != nil {
		return nil
	}
	var out []string
	for _, it := range items {
		name, _ := it["tool_name"].(string)
		if name == "" {
			name = "tool"
		}
		detail := ""
		if in, ok := it["tool_input"]; ok {
			b, _ := json.Marshal(in)
			detail = summarizeToolInput(b)
		}
		if detail != "" {
			name += ": " + detail
		}
		out = append(out, name)
	}
	return out
}

func trimSpace(b []byte) []byte {
	return []byte(strings.TrimSpace(string(b)))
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
