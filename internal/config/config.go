// Package config loads, merges, validates and persists ROrchestrator
// configuration. Configuration never contains provider credentials: providers
// authenticate through their own native CLIs.
package config

import (
	"fmt"
	"strings"
	"time"
)

// Routing modes.
const (
	ModeAuto        = "auto"
	ModeClaude      = "claude"
	ModeAntigravity = "antigravity"
	ModeManual      = "manual"
	ModeCrossReview = "cross-review"
)

// Permission policies.
const (
	PolicyReadOnly = "read-only"
	PolicyEdit     = "edit"
	PolicyAuto     = "auto"
	PolicyFull     = "full"
	PolicyUltra    = "ultra"
)

// NormalizePolicy maps the names people use for permission policies to
// the canonical ones: "manual" → "edit", "bypass" → "full",
// "ultra-bypass" → "ultra", "readonly" → "read-only". It returns "" for an
// unknown name.
func NormalizePolicy(s string) string {
	switch strings.ToLower(strings.TrimSpace(s)) {
	case "read-only", "readonly", "read_only", "ro", "plan":
		return PolicyReadOnly
	case "edit", "manual", "accept-edits", "acceptedits":
		return PolicyEdit
	case "auto":
		return PolicyAuto
	case "full", "bypass", "bypass-permissions", "bypasspermissions":
		return PolicyFull
	case "ultra", "ultra-bypass", "ultrabypass", "ultra_bypass":
		return PolicyUltra
	}
	return ""
}

// PolicyLabel is the name shown to people for a permission policy.
func PolicyLabel(perm string) string {
	switch perm {
	case PolicyReadOnly:
		return "read-only"
	case PolicyAuto:
		return "auto"
	case PolicyFull:
		return "bypass"
	case PolicyUltra:
		return "ultra bypass"
	}
	return "manual"
}

// Duration is a time.Duration that (un)marshals as a Go duration string.
type Duration struct{ time.Duration }

// UnmarshalText implements encoding.TextUnmarshaler.
func (d *Duration) UnmarshalText(b []byte) error {
	v, err := time.ParseDuration(strings.TrimSpace(string(b)))
	if err != nil {
		return fmt.Errorf("invalid duration %q: %w", b, err)
	}
	d.Duration = v
	return nil
}

// MarshalText implements encoding.TextMarshaler.
func (d Duration) MarshalText() ([]byte, error) { return []byte(d.String()), nil }

// Config is the complete effective configuration.
type Config struct {
	General      General              `toml:"general"`
	Context      Context              `toml:"context"`
	Optimization Optimization         `toml:"optimization"`
	Cache        Cache                `toml:"cache"`
	REPL         REPL                 `toml:"repl"`
	Session      Session              `toml:"session"`
	Execution    Execution            `toml:"execution"`
	Arena        Arena                `toml:"arena"`
	Permissions  Permissions          `toml:"permissions"`
	Computer     Computer             `toml:"computer"`
	Review       Review               `toml:"review"`
	Quality      Quality              `toml:"quality"`
	Analytics    Analytics            `toml:"analytics"`
	Storage      Storage              `toml:"storage"`
	Security     Security             `toml:"security"`
	Accounts     Accounts             `toml:"accounts"`
	Router       ModelRouting         `toml:"router"`
	Providers    map[string]*Provider `toml:"providers"`
}

// Model routing modes ([router] mode).
const (
	RouteManual     = "manual"      // the user chooses model and effort
	RouteAuto       = "auto"        // ROrchestrator chooses both
	RouteModelAuto  = "model-auto"  // automatic model, manual effort
	RouteEffortAuto = "effort-auto" // automatic effort, manual model
)

// Model tiers used by task profiles.
const (
	TierFast      = "fast"
	TierBalanced  = "balanced"
	TierReasoning = "reasoning"
)

// Provider routing strategies ([router.provider_selection] strategy).
const (
	ProviderStrategyIntelligent = "intelligent" // task-aware preferences, capabilities, quota, optional local history
	ProviderStrategyPriority    = "priority"    // strict configured provider priority order after eligibility
	ProviderStrategyDefault     = "default"     // v0.8 behavior: general.default_provider, then priority order
)

// ModelRouting configures automatic routing: provider selection under
// [router.provider_selection] and model/effort selection under
// [router.model_selection] / [router.thinking_effort]. The two routing stages
// remain strictly separate subsystems.
type ModelRouting struct {
	Mode string `toml:"mode"`
	// Collaboration lets two providers work on one task: the partner drafts
	// a plan, the primary implements it, the partner reviews and the primary
	// fixes what the review found. auto (complex or high-risk changes) |
	// always (every change) | off.
	Collaboration     string            `toml:"collaboration"`
	ProviderSelection ProviderSelection `toml:"provider_selection"`
	ModelSelection    ModelSelection    `toml:"model_selection"`
	ThinkingEffort    ThinkingEffort    `toml:"thinking_effort"`
	// TaskProfiles maps a profile (simple, normal, complex, critical,
	// extreme) to a model tier and effort level.
	TaskProfiles map[string]TaskProfile `toml:"task_profiles"`
	// Models optionally pins a model per provider and tier, e.g.
	// [router.models.antigravity] fast = "<id from agy models>".
	Models map[string]map[string]string `toml:"models"`
}

// ProviderSelection configures the Intelligent Provider Router. Preferences
// express user routing objectives without making unsupported claims about
// provider superiority.
type ProviderSelection struct {
	// Strategy controls automatic provider ranking: intelligent | priority | default.
	Strategy string `toml:"strategy"`
	// Priority sets the deterministic fallback/tie-break order of eligible
	// providers (default: ["claude", "antigravity"]).
	Priority []string `toml:"priority"`
	// TaskPreferences maps a task category (question, bugfix, feature,
	// refactor, architecture, review, test, docs), task profile (simple,
	// normal, complex, critical, extreme), or "security" to a preferred
	// provider ("claude", "antigravity", or "auto").
	TaskPreferences map[string]string `toml:"task_preferences"`
	// Balance spreads work over the providers: built-in task preferences
	// for task types you set none for (questions, docs and tests to
	// antigravity; complex, critical and security work to claude), and a
	// bonus for a provider that handled few of the recent runs.
	Balance bool `toml:"balance"`
	// RequireCapabilities lists capabilities a provider must confirm before
	// automatic selection (e.g. "resume", "model_selection", "effort").
	RequireCapabilities []string `toml:"require_capabilities"`
	// History configures optional local historical-performance awareness.
	History ProviderHistoryConfig `toml:"history"`
}

// ProviderHistoryConfig controls local historical-performance signals in
// provider ranking. Observations come solely from local .rorch/ logs.
type ProviderHistoryConfig struct {
	Enabled         bool     `toml:"enabled"`
	MinObservations int      `toml:"min_observations"`
	Window          Duration `toml:"window"`
}

// DefaultProviderSelection returns the built-in provider selection defaults,
// preserving backward-compatible ordering when no preferences are configured.
func DefaultProviderSelection() ProviderSelection {
	return ProviderSelection{
		Strategy: ProviderStrategyIntelligent,
		Priority: []string{"claude", "antigravity"},
		Balance:  true,
		History: ProviderHistoryConfig{
			Enabled:         true,
			MinObservations: 5,
			Window:          Duration{30 * 24 * time.Hour},
		},
	}
}

// ModelSelection configures automatic model choice.
type ModelSelection struct {
	Enabled  bool   `toml:"enabled"`
	Strategy string `toml:"strategy"` // task_complexity
	// DiscoveryTTL is how long a discovered model list is reused.
	DiscoveryTTL Duration `toml:"discovery_ttl"`
}

// ThinkingEffort configures automatic reasoning effort.
type ThinkingEffort struct {
	Enabled bool `toml:"enabled"`
	// Default is used for ambiguous tasks ("" = let the CLI decide).
	Default string `toml:"default"`
}

// TaskProfile is the model tier and effort of a task profile.
type TaskProfile struct {
	ModelTier string `toml:"model_tier"`
	Effort    string `toml:"effort"`
}

// DefaultTaskProfiles are the built-in profiles.
func DefaultTaskProfiles() map[string]TaskProfile {
	return map[string]TaskProfile{
		"simple":   {ModelTier: TierFast, Effort: "low"},
		"normal":   {ModelTier: TierBalanced, Effort: "medium"},
		"complex":  {ModelTier: TierReasoning, Effort: "high"},
		"critical": {ModelTier: TierReasoning, Effort: "xhigh"},
		"extreme":  {ModelTier: TierReasoning, Effort: "max"},
	}
}

// Profile returns a task profile, completing fields the configuration left
// empty from the built-in profile of the same name.
func (r ModelRouting) Profile(name string) TaskProfile {
	def := DefaultTaskProfiles()[name]
	p, ok := r.TaskProfiles[name]
	if !ok {
		return def
	}
	if p.ModelTier == "" {
		p.ModelTier = def.ModelTier
	}
	if p.Effort == "" {
		p.Effort = def.Effort
	}
	return p
}

// ModelAuto reports whether the mode chooses models automatically.
func (r ModelRouting) ModelAuto(mode string) bool {
	if mode == "" {
		mode = r.Mode
	}
	return r.ModelSelection.Enabled && (mode == RouteAuto || mode == RouteModelAuto)
}

// EffortAuto reports whether the mode chooses effort automatically.
func (r ModelRouting) EffortAuto(mode string) bool {
	if mode == "" {
		mode = r.Mode
	}
	return r.ThinkingEffort.Enabled && (mode == RouteAuto || mode == RouteEffortAuto)
}

// Accounts configure multi-account behaviour. The account registry itself
// (which accounts exist, their isolation and defaults) lives separately in
// <user config>/accounts/registry.json. This section is honoured only from
// the user config: a project config can never change it, trusted or not.
type Accounts struct {
	Enabled bool `toml:"enabled"`
	// DefaultClaude / DefaultAntigravity override the registry default.
	DefaultClaude      string `toml:"default_claude"`
	DefaultAntigravity string `toml:"default_antigravity"`
	// AutoSelection lets a NEW conversation skip a preferred account that
	// is disabled, verified as signed out, or verified as out of quota. It
	// never switches the account of an existing conversation.
	AutoSelection bool `toml:"auto_selection"`
	// Inherit chooses what an isolated Claude Code account (its own
	// CLAUDE_CONFIG_DIR) takes over from your personal Claude Code
	// configuration for each run.
	Inherit AccountInherit `toml:"inherit"`
	Quota   AccountQuota   `toml:"quota"`
	Session AccountSession `toml:"session"`
}

// AccountInherit selects what isolated Claude Code accounts inherit from the
// personal Claude Code configuration (the one `claude` uses outside
// ROrchestrator). The account's own configuration wins on a name clash, and
// the personal configuration is only read.
type AccountInherit struct {
	// MCPServers: user-scope servers, and local-scope servers of the project.
	MCPServers bool `toml:"mcp_servers"`
	// Plugins: installed plugins enabled for the project (with their MCP
	// servers, skills, commands, agents and hooks).
	Plugins bool `toml:"plugins"`
	// Skills: personal skills, commands and agents (as plugin "personal").
	Skills bool `toml:"skills"`
}

// AccountQuota controls quota monitoring.
type AccountQuota struct {
	Enabled         bool     `toml:"enabled"`
	RefreshInterval Duration `toml:"refresh_interval"`
	ShowStatusBar   bool     `toml:"show_status_bar"`
}

// AccountSession controls account affinity of conversations.
type AccountSession struct {
	// PreserveAccountAffinity keeps a conversation on the account that
	// started it. It cannot be turned off: resuming a native session with a
	// different account is never allowed. The key is kept for clarity.
	PreserveAccountAffinity bool `toml:"preserve_account_affinity"`
}

// DefaultAccount returns the configured default account for a provider.
func (a Accounts) DefaultAccount(providerName string) string {
	switch providerName {
	case "claude":
		return a.DefaultClaude
	case "antigravity":
		return a.DefaultAntigravity
	}
	return ""
}

// General settings.
type General struct {
	DefaultProvider string `toml:"default_provider"` // auto|claude|antigravity
	RoutingMode     string `toml:"routing_mode"`     // auto|claude|antigravity|manual|cross-review
	AutoFailover    bool   `toml:"auto_failover"`    // automatically fail over in auto mode on rate-limit/unavailable
	LogLevel        string `toml:"log_level"`        // error|warn|info|debug
	Color           string `toml:"color"`            // auto|always|never
}

// Context retrieval budget preferences.
type Context struct {
	BudgetTokens      int      `toml:"budget_tokens"`
	MaxFiles          int      `toml:"max_files"`
	FullFileMaxTokens int      `toml:"full_file_max_tokens"`
	MaxIndexFileBytes int64    `toml:"max_index_file_bytes"`
	IncludeProjectMap bool     `toml:"include_project_map"`
	IncludeMemory     bool     `toml:"include_memory"`
	Exclude           []string `toml:"exclude"`
}

// Optimization toggles for the token saver engine.
type Optimization struct {
	SmartRetrieval  bool `toml:"smart_retrieval"`
	Deduplication   bool `toml:"deduplication"`
	Compression     bool `toml:"compression"`
	SessionDedup    bool `toml:"session_dedup"`
	OutputFiltering bool `toml:"output_filtering"`
	ContextCache    bool `toml:"context_cache"`
}

// Cache settings control ROrchestrator's local artifact cache (.rorch/cache).
// This is strictly local and independent of provider-managed prompt caching.
type Cache struct {
	Enabled    bool     `toml:"enabled"`
	MaxSizeMB  int      `toml:"max_size_mb"`
	MaxEntries int      `toml:"max_entries"`
	TTL        Duration `toml:"ttl"`
}

// REPL settings control interactive terminal mode (`RO`).
// Prompt history stays in memory by default; persistent history is opt-in and
// stored outside the project directory with 0600 permissions.
type REPL struct {
	PersistHistory bool `toml:"persist_history"`
	MaxHistory     int  `toml:"max_history"`
	// ShowChatHeader draws the header panel at startup.
	ShowChatHeader bool `toml:"show_chat_header"`
	// ShowStatusBar draws the provider/account/quota status line above the
	// prompt.
	ShowStatusBar bool `toml:"show_status_bar"`
}

// Session settings.
type Session struct {
	AutoReuse   bool     `toml:"auto_reuse"`
	ReuseWindow Duration `toml:"reuse_window"`
	MaxSessions int      `toml:"max_sessions"`
	// RetentionDays deletes sessions not updated for this many days
	// (0 = keep; archived sessions are always kept).
	RetentionDays int `toml:"retention_days"`
	// TransferBudgetTokens caps the session context package sent when work
	// continues in a new native session (cross-provider transfer or a lost
	// native session).
	TransferBudgetTokens int `toml:"transfer_budget_tokens"`
	// InterruptedAfter is how long an execution started on another machine
	// may run before it is reported as interrupted (0 = execution.timeout
	// plus five minutes). On this machine a crashed process is detected
	// immediately.
	InterruptedAfter Duration `toml:"interrupted_after"`
}

// InterruptedAfterOr returns the interruption threshold for an execution
// timeout.
func (s Session) InterruptedAfterOr(timeout time.Duration) time.Duration {
	if s.InterruptedAfter.Duration > 0 {
		return s.InterruptedAfter.Duration
	}
	return timeout + 5*time.Minute
}

// Execution limits.
type Execution struct {
	Timeout       Duration `toml:"timeout"`
	ReviewTimeout Duration `toml:"review_timeout"`
	KillGrace     Duration `toml:"kill_grace"`
	Isolation     string   `toml:"isolation"` // none|worktree
}

// Arena isolation modes ([arena] isolation).
const (
	ArenaAuto     = "auto"     // a git worktree in a git repository with a commit, otherwise a copy
	ArenaWorktree = "worktree" // always a git worktree
	ArenaCopy     = "copy"     // always a copy of the project directory (no git needed)
)

// Arena settings for the Dual-Agent Arena (RO compete, /compete).
type Arena struct {
	// Isolation chooses how each competitor is isolated: auto | worktree | copy.
	Isolation string `toml:"isolation"`
	// CopyMaxMB bounds the files copied into each sandbox in copy mode.
	CopyMaxMB int `toml:"copy_max_mb"`
}

// Permissions control what agents may do.
type Permissions struct {
	Policy                string   `toml:"policy"`
	ClaudeAllowedTools    []string `toml:"claude_allowed_tools"`
	ClaudeDisallowedTools []string `toml:"claude_disallowed_tools"`
	// AllowPersonalTools pre-approves, in Claude Code runs that edit, the
	// tools you set up yourself: your MCP servers (user scope and local scope
	// of the project), the MCP servers of your enabled plugins, and skills.
	// A headless run cannot ask, so without it they are denied. Servers from
	// a repository's .mcp.json are never included.
	AllowPersonalTools bool `toml:"allow_personal_tools"`
}

// Computer controls tools that operate outside the project.
type Computer struct {
	// Browser starts Claude Code with Claude in Chrome (--chrome), so it can
	// open pages, click, type and read them in your Chrome. Needs the Claude
	// in Chrome extension. Not used by read-only runs.
	Browser bool `toml:"browser"`
}

// Review settings.
type Review struct {
	CrossReview string `toml:"cross_review"` // off|auto|always
	Reviewer    string `toml:"reviewer"`     // auto|claude|antigravity
}

// Quality verification settings.
type Quality struct {
	Enabled        bool     `toml:"enabled"`
	RunBuild       bool     `toml:"run_build"`
	RunTests       bool     `toml:"run_tests"`
	RunLint        bool     `toml:"run_lint"`
	MaxFixAttempts int      `toml:"max_fix_attempts"`
	CommandTimeout Duration `toml:"command_timeout"`
	Commands       Commands `toml:"commands"`
}

// Commands override auto-detected verification commands. Each command is an
// argv array; no shell is involved.
type Commands struct {
	Build [][]string `toml:"build"`
	Test  [][]string `toml:"test"`
	Lint  [][]string `toml:"lint"`
}

// Analytics settings. Analytics are local-only.
type Analytics struct {
	Enabled bool `toml:"enabled"`
}

// Storage settings.
type Storage struct {
	RetentionDays int  `toml:"retention_days"`
	KeepFullLogs  bool `toml:"keep_full_logs"`
}

// Security settings.
type Security struct {
	AllowShellCommands bool `toml:"allow_shell_commands"`
	DetectInjection    bool `toml:"detect_injection"`
}

// Provider settings for one provider CLI.
type Provider struct {
	Enabled   bool     `toml:"enabled"`
	Path      string   `toml:"path"`
	Model     string   `toml:"model"`
	ExtraArgs []string `toml:"extra_args"`
	// ModelDiscovery lists the models available to the signed-in account
	// with the CLI's own command (`agy models`) when the CLI offers one.
	ModelDiscovery bool `toml:"model_discovery"`
	// QuotaAwareRouting skips models whose reported quota is exhausted.
	QuotaAwareRouting bool `toml:"quota_aware_routing"`
}

// Default returns the built-in default configuration.
func Default() *Config {
	return &Config{
		General: General{DefaultProvider: "auto", RoutingMode: ModeAuto, AutoFailover: true, LogLevel: "info", Color: "auto"},
		Context: Context{
			BudgetTokens: 12000, MaxFiles: 12, FullFileMaxTokens: 2500,
			MaxIndexFileBytes: 512 << 10, IncludeProjectMap: true, IncludeMemory: true,
		},
		Optimization: Optimization{
			SmartRetrieval: true, Deduplication: true, Compression: true,
			SessionDedup: true, OutputFiltering: true, ContextCache: true,
		},
		Cache:     Cache{Enabled: true, MaxSizeMB: 256, MaxEntries: 10000, TTL: Duration{7 * 24 * time.Hour}},
		REPL:      REPL{PersistHistory: false, MaxHistory: 500, ShowChatHeader: true, ShowStatusBar: true},
		Session:   Session{AutoReuse: false, ReuseWindow: Duration{2 * time.Hour}, MaxSessions: 200, TransferBudgetTokens: 1200},
		Execution: Execution{Timeout: Duration{30 * time.Minute}, ReviewTimeout: Duration{10 * time.Minute}, KillGrace: Duration{10 * time.Second}, Isolation: "none"},
		Arena:     Arena{Isolation: ArenaAuto, CopyMaxMB: 2048},
		Permissions: Permissions{
			Policy:             PolicyEdit,
			AllowPersonalTools: true,
			ClaudeDisallowedTools: []string{
				"Bash(rm -rf:*)", "Bash(sudo:*)", "Bash(git push:*)", "Bash(git reset --hard:*)",
				"Bash(curl:*)", "Bash(wget:*)",
			},
		},
		Review:    Review{CrossReview: "auto", Reviewer: "auto"},
		Quality:   Quality{Enabled: true, RunBuild: true, RunTests: true, RunLint: true, MaxFixAttempts: 2, CommandTimeout: Duration{10 * time.Minute}},
		Analytics: Analytics{Enabled: true},
		Storage:   Storage{RetentionDays: 30, KeepFullLogs: true},
		Security:  Security{AllowShellCommands: false, DetectInjection: true},
		Accounts: Accounts{Enabled: true, Inherit: AccountInherit{MCPServers: true, Plugins: true, Skills: true},
			Quota:   AccountQuota{Enabled: true, RefreshInterval: Duration{5 * time.Minute}, ShowStatusBar: true},
			Session: AccountSession{PreserveAccountAffinity: true}},
		Router: ModelRouting{Mode: RouteAuto,
			Collaboration:     "auto",
			ProviderSelection: DefaultProviderSelection(),
			ModelSelection:    ModelSelection{Enabled: true, Strategy: "task_complexity", DiscoveryTTL: Duration{6 * time.Hour}},
			ThinkingEffort:    ThinkingEffort{Enabled: true, Default: "medium"},
			TaskProfiles:      DefaultTaskProfiles()},
		Providers: map[string]*Provider{
			"claude":      {Enabled: true, ModelDiscovery: true, QuotaAwareRouting: true},
			"antigravity": {Enabled: true, ModelDiscovery: true, QuotaAwareRouting: true},
		},
	}
}

// NormalizeEffort returns the canonical spelling of an effort level:
// surrounding space trimmed and lower case ("High " becomes "high").
func NormalizeEffort(s string) string {
	return strings.ToLower(strings.TrimSpace(s))
}

// ValidEffort reports whether s is a recognized effort level, ignoring case
// and surrounding space. Use NormalizeEffort for the value to pass on.
func ValidEffort(s string) bool {
	switch NormalizeEffort(s) {
	case "low", "medium", "high", "xhigh", "max":
		return true
	}
	return false
}

// ValidProviderStrategy reports whether s is a recognized provider routing strategy.
func ValidProviderStrategy(s string) bool {
	switch s {
	case ProviderStrategyIntelligent, ProviderStrategyPriority, ProviderStrategyDefault:
		return true
	}
	return false
}

// ValidProviderPreferenceKey reports whether k is a recognized task type,
// task profile, or special key for [router.provider_selection.task_preferences].
func ValidProviderPreferenceKey(k string) bool {
	switch k {
	case "question", "bugfix", "feature", "refactor", "architecture", "review", "test", "docs",
		"simple", "normal", "complex", "critical", "extreme",
		"security":
		return true
	}
	return false
}

// ValidCapabilityName reports whether c is a recognized provider capability
// name for [router.provider_selection] require_capabilities.
func ValidCapabilityName(c string) bool {
	switch c {
	case "headless", "stream_json", "read_only", "edit", "full_access",
		"resume", "model_selection", "effort", "model_discovery":
		return true
	}
	return false
}

// Validate checks enum values and ranges.
func (c *Config) Validate() error {
	var errs []string
	oneOf := func(field, v string, allowed ...string) {
		for _, a := range allowed {
			if v == a {
				return
			}
		}
		errs = append(errs, fmt.Sprintf("%s=%q must be one of %s", field, v, strings.Join(allowed, ", ")))
	}
	oneOf("general.default_provider", c.General.DefaultProvider, "auto", "claude", "antigravity")
	oneOf("general.routing_mode", c.General.RoutingMode, ModeAuto, ModeClaude, ModeAntigravity, ModeManual, ModeCrossReview)
	oneOf("general.log_level", c.General.LogLevel, "error", "warn", "info", "debug")
	oneOf("general.color", c.General.Color, "auto", "always", "never")
	oneOf("permissions.policy", c.Permissions.Policy, PolicyReadOnly, PolicyEdit, PolicyAuto, PolicyFull, PolicyUltra)
	oneOf("review.cross_review", c.Review.CrossReview, "off", "auto", "always")
	if c.Router.Collaboration != "" {
		oneOf("router.collaboration", c.Router.Collaboration, "off", "auto", "always")
	}
	oneOf("review.reviewer", c.Review.Reviewer, "auto", "claude", "antigravity")
	oneOf("execution.isolation", c.Execution.Isolation, "none", "worktree")
	oneOf("arena.isolation", c.Arena.Isolation, ArenaAuto, ArenaWorktree, ArenaCopy)
	if c.Arena.CopyMaxMB < 1 || c.Arena.CopyMaxMB > 1<<20 {
		errs = append(errs, "arena.copy_max_mb must be between 1 and 1048576")
	}
	if c.Context.BudgetTokens < 500 || c.Context.BudgetTokens > 400000 {
		errs = append(errs, "context.budget_tokens must be between 500 and 400000")
	}
	if c.Context.MaxFiles < 1 || c.Context.MaxFiles > 200 {
		errs = append(errs, "context.max_files must be between 1 and 200")
	}
	if c.Context.FullFileMaxTokens < 100 {
		errs = append(errs, "context.full_file_max_tokens must be at least 100")
	}
	if c.Cache.MaxSizeMB < 0 || c.Cache.MaxSizeMB > 16384 {
		errs = append(errs, "cache.max_size_mb must be between 0 and 16384")
	}
	if c.Cache.MaxEntries < 0 {
		errs = append(errs, "cache.max_entries must not be negative")
	}
	if c.Cache.TTL.Duration < 0 {
		errs = append(errs, "cache.ttl must not be negative")
	}
	if c.REPL.MaxHistory < 0 || c.REPL.MaxHistory > 10000 {
		errs = append(errs, "repl.max_history must be between 0 and 10000")
	}
	if c.Quality.MaxFixAttempts < 0 || c.Quality.MaxFixAttempts > 10 {
		errs = append(errs, "quality.max_fix_attempts must be between 0 and 10")
	}
	if c.Execution.Timeout.Duration <= 0 {
		errs = append(errs, "execution.timeout must be positive")
	}
	if c.Quality.CommandTimeout.Duration <= 0 {
		errs = append(errs, "quality.command_timeout must be positive")
	}
	if c.Accounts.Quota.RefreshInterval.Duration < 0 {
		errs = append(errs, "accounts.quota.refresh_interval must not be negative")
	}
	if !c.Accounts.Session.PreserveAccountAffinity {
		errs = append(errs, "accounts.session.preserve_account_affinity cannot be false: a conversation is never resumed with another account")
	}
	for _, d := range []struct{ key, v string }{{"accounts.default_claude", c.Accounts.DefaultClaude}, {"accounts.default_antigravity", c.Accounts.DefaultAntigravity}} {
		if d.v != "" && !validAccountID(d.v) {
			errs = append(errs, fmt.Sprintf("%s=%q is not a valid account id", d.key, d.v))
		}
	}
	oneOf("router.mode", c.Router.Mode, RouteManual, RouteAuto, RouteModelAuto, RouteEffortAuto)
	ps := c.Router.ProviderSelection
	if ps.Strategy != "" && !ValidProviderStrategy(ps.Strategy) {
		errs = append(errs, fmt.Sprintf("router.provider_selection.strategy=%q must be one of %s, %s, %s",
			ps.Strategy, ProviderStrategyIntelligent, ProviderStrategyPriority, ProviderStrategyDefault))
	}
	seenPrio := map[string]bool{}
	for _, p := range ps.Priority {
		if p != "claude" && p != "antigravity" {
			errs = append(errs, fmt.Sprintf("router.provider_selection.priority: unknown provider %q", p))
		} else if seenPrio[p] {
			errs = append(errs, fmt.Sprintf("router.provider_selection.priority: duplicate provider %q", p))
		}
		seenPrio[p] = true
	}
	for k, v := range ps.TaskPreferences {
		if !ValidProviderPreferenceKey(k) {
			errs = append(errs, fmt.Sprintf("router.provider_selection.task_preferences.%s: unknown task key", k))
		}
		if v != "" && v != "auto" && v != "claude" && v != "antigravity" {
			errs = append(errs, fmt.Sprintf("router.provider_selection.task_preferences.%s=%q must be auto, claude or antigravity", k, v))
		}
	}
	for _, capName := range ps.RequireCapabilities {
		if !ValidCapabilityName(capName) {
			errs = append(errs, fmt.Sprintf("router.provider_selection.require_capabilities: unknown capability %q", capName))
		}
	}
	if ps.History.MinObservations < 0 || ps.History.MinObservations > 10000 {
		errs = append(errs, "router.provider_selection.history.min_observations must be between 0 and 10000")
	}
	if ps.History.Window.Duration < 0 {
		errs = append(errs, "router.provider_selection.history.window must not be negative")
	}
	if s := c.Router.ModelSelection.Strategy; s != "" && s != "task_complexity" {
		errs = append(errs, fmt.Sprintf("router.model_selection.strategy=%q is not supported (task_complexity)", s))
	}
	if c.Session.RetentionDays < 0 {
		errs = append(errs, "session.retention_days must not be negative")
	}
	if b := c.Session.TransferBudgetTokens; b < 0 || b > 20000 {
		errs = append(errs, "session.transfer_budget_tokens must be between 0 and 20000")
	}
	if c.Session.InterruptedAfter.Duration < 0 {
		errs = append(errs, "session.interrupted_after must not be negative")
	}
	if c.Router.ModelSelection.DiscoveryTTL.Duration < 0 {
		errs = append(errs, "router.model_selection.discovery_ttl must not be negative")
	}
	if d := c.Router.ThinkingEffort.Default; d != "" && !ValidEffort(d) {
		errs = append(errs, fmt.Sprintf("router.thinking_effort.default=%q must be low, medium, high, xhigh or max", d))
	}
	for name, p := range c.Router.TaskProfiles {
		if _, ok := DefaultTaskProfiles()[name]; !ok {
			errs = append(errs, fmt.Sprintf("router.task_profiles.%s: unknown profile (simple, normal, complex, critical, extreme)", name))
		}
		if p.Effort != "" && !ValidEffort(p.Effort) {
			errs = append(errs, fmt.Sprintf("router.task_profiles.%s.effort=%q must be low, medium, high, xhigh or max", name, p.Effort))
		}
		if t := p.ModelTier; t != "" && t != TierFast && t != TierBalanced && t != TierReasoning {
			errs = append(errs, fmt.Sprintf("router.task_profiles.%s.model_tier=%q must be fast, balanced or reasoning", name, t))
		}
	}
	for prov, tiers := range c.Router.Models {
		if prov != "claude" && prov != "antigravity" {
			errs = append(errs, fmt.Sprintf("router.models.%s: unknown provider", prov))
		}
		for t := range tiers {
			if t != TierFast && t != TierBalanced && t != TierReasoning {
				errs = append(errs, fmt.Sprintf("router.models.%s.%s: tier must be fast, balanced or reasoning", prov, t))
			}
		}
	}
	if v := c.Accounts.DefaultAntigravity; v != "" && v != "default" {
		errs = append(errs, fmt.Sprintf("accounts.default_antigravity=%q is not supported: Antigravity has a single native profile named \"default\" (multiple Antigravity accounts are not supported)", v))
	}
	if c.Storage.RetentionDays < 0 {
		errs = append(errs, "storage.retention_days must not be negative")
	}
	for name, p := range c.Providers {
		if p == nil {
			continue
		}
		if name != "claude" && name != "antigravity" {
			errs = append(errs, fmt.Sprintf("providers.%s: unknown provider", name))
		}
		for _, a := range p.ExtraArgs {
			if forbiddenExtraArg(a) {
				errs = append(errs, fmt.Sprintf("providers.%s.extra_args: %q is not allowed; use permissions.policy=\"full\" instead", name, a))
			}
		}
	}
	for _, group := range [][][]string{c.Quality.Commands.Build, c.Quality.Commands.Test, c.Quality.Commands.Lint} {
		for _, argv := range group {
			if len(argv) == 0 {
				errs = append(errs, "quality.commands entries must be non-empty argv arrays")
			}
		}
	}
	if len(errs) > 0 {
		return fmt.Errorf("invalid configuration:\n  - %s", strings.Join(errs, "\n  - "))
	}
	return nil
}

func validAccountID(id string) bool {
	if len(id) == 0 || len(id) > 48 {
		return false
	}
	for i, r := range id {
		ok := (r >= 'a' && r <= 'z') || (r >= '0' && r <= '9') || (i > 0 && (r == '.' || r == '_' || r == '-'))
		if !ok {
			return false
		}
	}
	return true
}

// forbiddenExtraArg blocks flags that would silently bypass permission
// controls, authentication or account handling, widen what an agent can
// reach (extra directories, MCP servers, plugins, the browser), replace the
// prompts ROrchestrator sends, or that ROrchestrator manages itself. Both
// `--flag value` and `--flag=value` spellings are caught.
func forbiddenExtraArg(a string) bool {
	l := strings.ToLower(strings.TrimSpace(a))
	if strings.Contains(l, "dangerously") || strings.Contains(l, "bypasspermissions") ||
		strings.Contains(l, "bypass-permissions") {
		return true
	}
	name, _, _ := strings.Cut(l, "=")
	switch name {
	case "-p", "--print", "--prompt", "--permission-mode", "--mode", "--resume", "-r",
		"--continue", "-c", "--conversation", "--output-format", "--input-format",
		"--api-key", "--settings", "--setting-sources", "--allowedtools", "--allowed-tools",
		"--disallowedtools", "--disallowed-tools", "--permission-prompt-tool", "--permission-prompts",
		"--mcp-config", "--strict-mcp-config", "--plugin-dir", "--add-dir", "--chrome", "--no-chrome",
		"--system-prompt", "--system-prompt-file", "--append-system-prompt", "--append-system-prompt-file",
		"--session-id", "--fork-session", "--config-dir", "--user-data-dir", "--account", "--profile":
		return true
	}
	return false
}

// ProviderConfig returns the provider settings, never nil.
func (c *Config) ProviderConfig(name string) *Provider {
	if p, ok := c.Providers[name]; ok && p != nil {
		return p
	}
	return &Provider{Enabled: true}
}
