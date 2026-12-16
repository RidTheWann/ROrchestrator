package config

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

func isolate(t *testing.T) (string, string) {
	t.Helper()
	cfgDir := t.TempDir()
	t.Setenv("RORCH_CONFIG_DIR", cfgDir)
	t.Setenv("RORCH_STATE_DIR", t.TempDir())
	return cfgDir, t.TempDir()
}

func TestDefaultsValid(t *testing.T) {
	if err := Default().Validate(); err != nil {
		t.Fatal(err)
	}
}

func TestLoadMergesUserAndProject(t *testing.T) {
	cfgDir, root := isolate(t)
	os.WriteFile(filepath.Join(cfgDir, "config.toml"), []byte(`
[general]
routing_mode = "claude"
[context]
budget_tokens = 8000
[execution]
timeout = "5m"
`), 0o600)
	os.MkdirAll(filepath.Join(root, ".rorch"), 0o700)
	os.WriteFile(ProjectConfigPath(root), []byte(`
[context]
max_files = 5
[permissions]
policy = "full"
[quality.commands]
test = [["make", "test"]]
`), 0o600)
	l, err := Load(root)
	if err != nil {
		t.Fatal(err)
	}
	if l.General.RoutingMode != "claude" || l.Context.BudgetTokens != 8000 || l.Context.MaxFiles != 5 {
		t.Fatalf("merge failed: %+v %+v", l.General, l.Context)
	}
	if l.Execution.Timeout.Duration != 5*time.Minute {
		t.Fatalf("timeout = %v", l.Execution.Timeout)
	}
	if l.Permissions.Policy != PolicyEdit || len(l.Quality.Commands.Test) != 0 {
		t.Fatal("untrusted project config must not set restricted keys")
	}
	if len(l.Warnings) != 2 {
		t.Fatalf("warnings = %v", l.Warnings)
	}
	if err := Trust(root); err != nil {
		t.Fatal(err)
	}
	l, err = Load(root)
	if err != nil {
		t.Fatal(err)
	}
	if !l.ProjectTrusted || l.Permissions.Policy != PolicyFull || len(l.Quality.Commands.Test) != 1 {
		t.Fatalf("trusted project config not applied: %+v", l.Permissions)
	}
	// Changing the file revokes trust.
	os.WriteFile(ProjectConfigPath(root), []byte("[permissions]\npolicy = \"full\"\n# edited\n"), 0o600)
	l, _ = Load(root)
	if l.ProjectTrusted || l.Permissions.Policy != PolicyEdit {
		t.Fatal("modified project config must lose trust")
	}
}

func TestUnknownKeysAndInvalidValues(t *testing.T) {
	cfgDir, _ := isolate(t)
	os.WriteFile(filepath.Join(cfgDir, "config.toml"), []byte("[general]\nrouting_mod = \"x\"\n"), 0o600)
	if _, err := Load(""); err == nil || !strings.Contains(err.Error(), "unknown configuration keys") {
		t.Fatalf("err = %v", err)
	}
	os.WriteFile(filepath.Join(cfgDir, "config.toml"), []byte("[general]\nrouting_mode = \"everything\"\n"), 0o600)
	if _, err := Load(""); err == nil {
		t.Fatal("expected validation error")
	}
	os.WriteFile(filepath.Join(cfgDir, "config.toml"), []byte("[providers.claude]\nextra_args = [\"--dangerously-skip-permissions\"]\n"), 0o600)
	if _, err := Load(""); err == nil {
		t.Fatal("dangerous extra args must be rejected")
	}
}

func TestSetGetKey(t *testing.T) {
	cfgDir, _ := isolate(t)
	p := filepath.Join(cfgDir, "config.toml")
	if err := SetKey(p, "context.budget_tokens", ParseValue("9000")); err != nil {
		t.Fatal(err)
	}
	if err := SetKey(p, "general.routing_mode", ParseValue("bogus")); err == nil {
		t.Fatal("invalid value accepted")
	}
	if err := SetKey(p, "context.exclude", ParseValue(`["*.gen.go"]`)); err != nil {
		t.Fatal(err)
	}
	l, err := Load("")
	if err != nil {
		t.Fatal(err)
	}
	v, err := GetKey(l.Config, "context.budget_tokens")
	if err != nil || v.(int64) != 9000 {
		t.Fatalf("v=%v err=%v", v, err)
	}
	if len(l.Context.Exclude) != 1 {
		t.Fatal("array not set")
	}
	if _, err := GetKey(l.Config, "nope.x"); err == nil {
		t.Fatal("expected unknown key error")
	}
}

func TestForbiddenExtraArg(t *testing.T) {
	for _, a := range []string{"--dangerously-skip-permissions", "--permission-mode=bypassPermissions", "-p", "--mode", "--resume",
		"--mcp-config", "--mcp-config=evil.json", "--plugin-dir", "--plugin-dir=./p", "--add-dir", "--add-dir=/", "--chrome",
		"--system-prompt", "--system-prompt=x", "--append-system-prompt=x", "--settings=s.json", "--allow-dangerously-skip-permissions",
		"--permission-prompt-tool=mcp__x", "--disallowedTools=", "--strict-mcp-config", " --ADD-DIR ", "--setting-sources=project"} {
		if !forbiddenExtraArg(a) {
			t.Errorf("%q should be forbidden", a)
		}
	}
	for _, a := range []string{"--model", "--effort", "high", "--verbose"} {
		if forbiddenExtraArg(a) {
			t.Errorf("%q should be allowed", a)
		}
	}
}

func TestAccountConfigValidation(t *testing.T) {
	c := Default()
	c.Accounts.DefaultAntigravity = "agy-pro-2"
	if err := c.Validate(); err == nil || !strings.Contains(err.Error(), "single native profile") {
		t.Fatalf("multi-account Antigravity config must be rejected: %v", err)
	}
	c.Accounts.DefaultAntigravity = "default"
	c.Accounts.DefaultClaude = "claude-max-2"
	if err := c.Validate(); err != nil {
		t.Fatal(err)
	}
	c.Accounts.Session.PreserveAccountAffinity = false
	if err := c.Validate(); err == nil {
		t.Fatal("disabling account affinity must be rejected")
	}
}

func TestRouterConfigValidation(t *testing.T) {
	c := Default()
	if c.Router.Mode != RouteAuto || !c.Router.ThinkingEffort.Enabled || c.Router.ThinkingEffort.Default != "medium" {
		t.Fatalf("router defaults: %+v", c.Router)
	}
	if p := c.Router.Profile("simple"); p.Effort != "low" || p.ModelTier != TierFast {
		t.Fatalf("simple profile: %+v", p)
	}
	if p := c.Router.Profile("complex"); p.Effort != "high" || p.ModelTier != TierReasoning {
		t.Fatalf("complex profile: %+v", p)
	}
	for _, mut := range []func(*Config){
		func(c *Config) { c.Router.Mode = "sometimes" },
		func(c *Config) { c.Router.ThinkingEffort.Default = "extreme" },
		func(c *Config) { c.Router.TaskProfiles = map[string]TaskProfile{"huge": {Effort: "high"}} },
		func(c *Config) { c.Router.TaskProfiles = map[string]TaskProfile{"simple": {ModelTier: "giant"}} },
		func(c *Config) { c.Router.Models = map[string]map[string]string{"openai": {"fast": "x"}} },
		func(c *Config) { c.Router.Models = map[string]map[string]string{"antigravity": {"turbo": "x"}} },
	} {
		c := Default()
		mut(c)
		if err := c.Validate(); err == nil {
			t.Errorf("invalid router config accepted: %+v", c.Router)
		}
	}
	// A partial profile keeps the defaults of its other field.
	c.Router.TaskProfiles = map[string]TaskProfile{"simple": {Effort: "medium"}}
	if p := c.Router.Profile("simple"); p.Effort != "medium" || p.ModelTier != TierFast {
		t.Fatalf("partial profile: %+v", p)
	}
	if c.Router.ModelAuto(RouteEffortAuto) || !c.Router.EffortAuto(RouteEffortAuto) || !c.Router.ModelAuto(RouteModelAuto) || c.Router.EffortAuto(RouteManual) {
		t.Fatal("routing mode semantics")
	}
}

func TestRouterConfigTOML(t *testing.T) {
	cfgDir, root := isolate(t)
	os.WriteFile(filepath.Join(cfgDir, "config.toml"), []byte(`
[router]
mode = "effort-auto"
[router.model_selection]
enabled = true
strategy = "task_complexity"
discovery_ttl = "2h"
[router.thinking_effort]
enabled = true
default = "high"
[router.task_profiles.simple]
model_tier = "fast"
effort = "medium"
[router.models.antigravity]
fast = "gemini-3-flash"
[providers.antigravity]
model_discovery = false
quota_aware_routing = false
`), 0o600)
	l, err := Load(root)
	if err != nil {
		t.Fatal(err)
	}
	r := l.Router
	if r.Mode != RouteEffortAuto || r.ThinkingEffort.Default != "high" || r.ModelSelection.DiscoveryTTL.Duration.Hours() != 2 ||
		r.Profile("simple").Effort != "medium" || r.Models["antigravity"]["fast"] != "gemini-3-flash" {
		t.Fatalf("router config: %+v", r)
	}
	if p := l.ProviderConfig("antigravity"); p.ModelDiscovery || p.QuotaAwareRouting {
		t.Fatalf("provider routing flags not loaded: %+v", p)
	}
	if !l.ProviderConfig("claude").ModelDiscovery {
		t.Fatal("unrelated provider lost its default")
	}
}

func TestProviderSelectionConfigAndV08Compat(t *testing.T) {
	// 15. A v0.8 config file without [router.provider_selection] must load unchanged.
	cfgDir, root := isolate(t)
	os.WriteFile(filepath.Join(cfgDir, "config.toml"), []byte(`
[general]
default_provider = "antigravity"
routing_mode = "auto"
auto_failover = true

[router]
mode = "auto"

[router.model_selection]
enabled = true
strategy = "task_complexity"
discovery_ttl = "6h"

[router.thinking_effort]
enabled = true
default = "medium"

[providers.claude]
enabled = true
quota_aware_routing = true
`), 0o600)
	l, err := Load(root)
	if err != nil {
		t.Fatalf("v0.8 config failed to load: %v", err)
	}
	ps := l.Router.ProviderSelection
	if ps.Strategy != ProviderStrategyIntelligent || len(ps.Priority) != 2 || ps.Priority[0] != "claude" || !ps.History.Enabled || ps.History.MinObservations != 5 {
		t.Fatalf("v0.8 defaults not preserved: %+v", ps)
	}
	if l.General.DefaultProvider != "antigravity" {
		t.Fatalf("general.default_provider = %q", l.General.DefaultProvider)
	}

	// Custom [router.provider_selection] TOML loads cleanly.
	os.WriteFile(filepath.Join(cfgDir, "config.toml"), []byte(`
[router.provider_selection]
strategy = "intelligent"
priority = ["antigravity", "claude"]
require_capabilities = ["resume", "effort"]

[router.provider_selection.task_preferences]
question = "antigravity"
architecture = "claude"
complex = "claude"
security = "claude"

[router.provider_selection.history]
enabled = true
min_observations = 8
window = "168h"
`), 0o600)
	l, err = Load(root)
	if err != nil {
		t.Fatalf("v0.9 provider_selection config failed: %v", err)
	}
	ps = l.Router.ProviderSelection
	if ps.Strategy != ProviderStrategyIntelligent || len(ps.Priority) != 2 || ps.Priority[0] != "antigravity" ||
		ps.TaskPreferences["question"] != "antigravity" || ps.TaskPreferences["security"] != "claude" ||
		len(ps.RequireCapabilities) != 2 || ps.History.MinObservations != 8 || ps.History.Window.Duration != 168*time.Hour {
		t.Fatalf("loaded provider_selection = %+v", ps)
	}

	// Invalid provider_selection values must be rejected.
	for _, mut := range []func(*Config){
		func(c *Config) { c.Router.ProviderSelection.Strategy = "magic" },
		func(c *Config) { c.Router.ProviderSelection.Priority = []string{"openai"} },
		func(c *Config) { c.Router.ProviderSelection.Priority = []string{"claude", "claude"} },
		func(c *Config) {
			c.Router.ProviderSelection.TaskPreferences = map[string]string{"unknown_task": "claude"}
		},
		func(c *Config) { c.Router.ProviderSelection.TaskPreferences = map[string]string{"bugfix": "other"} },
		func(c *Config) { c.Router.ProviderSelection.RequireCapabilities = []string{"teleport"} },
		func(c *Config) { c.Router.ProviderSelection.History.MinObservations = -1 },
		func(c *Config) { c.Router.ProviderSelection.History.Window = Duration{-time.Second} },
	} {
		c := Default()
		mut(c)
		if err := c.Validate(); err == nil {
			t.Errorf("invalid provider_selection config accepted: %+v", c.Router.ProviderSelection)
		}
	}
}

func TestPermissionPolicyNames(t *testing.T) {
	for in, want := range map[string]string{
		"manual": PolicyEdit, "edit": PolicyEdit, "auto": PolicyAuto, "read-only": PolicyReadOnly, "readonly": PolicyReadOnly,
		"bypass": PolicyFull, "full": PolicyFull, "Ultra Bypass": "", "ultra-bypass": PolicyUltra, "ultra": PolicyUltra, "yolo": "",
	} {
		if got := NormalizePolicy(in); got != want {
			t.Errorf("NormalizePolicy(%q) = %q, want %q", in, got, want)
		}
	}
	if PolicyLabel(PolicyFull) != "bypass" || PolicyLabel(PolicyUltra) != "ultra bypass" || PolicyLabel(PolicyEdit) != "manual" {
		t.Fatal("labels")
	}
	cfgDir, root := isolate(t)
	os.WriteFile(filepath.Join(cfgDir, "config.toml"), []byte("[permissions]\npolicy = \"bypass\"\n"), 0o600)
	l, err := Load(root)
	if err != nil || l.Permissions.Policy != PolicyFull {
		t.Fatalf("policy %q %v", l.Permissions.Policy, err)
	}
	os.WriteFile(filepath.Join(cfgDir, "config.toml"), []byte("[permissions]\npolicy = \"ultra\"\n"), 0o600)
	if l, err = Load(root); err != nil || l.Permissions.Policy != PolicyUltra {
		t.Fatalf("policy %v", err)
	}
}

func TestEffortIgnoresCaseAndSpace(t *testing.T) {
	for _, s := range []string{"high", "High", " HIGH ", "xHigh", "Max", "low"} {
		if !ValidEffort(s) {
			t.Errorf("ValidEffort(%q) = false", s)
		}
	}
	for _, s := range []string{"", "huge", "hi gh"} {
		if ValidEffort(s) {
			t.Errorf("ValidEffort(%q) = true", s)
		}
	}
	if got := NormalizeEffort(" XHigh "); got != "xhigh" {
		t.Errorf("NormalizeEffort = %q", got)
	}
	cfgDir, root := isolate(t)
	if err := os.WriteFile(filepath.Join(cfgDir, "config.toml"), []byte(`
[router.thinking_effort]
default = "High"
[router.task_profiles.complex]
effort = "MAX"
`), 0o600); err != nil {
		t.Fatal(err)
	}
	l, err := Load(root)
	if err != nil {
		t.Fatal(err)
	}
	if l.Router.ThinkingEffort.Default != "high" || l.Router.Profile("complex").Effort != "max" {
		t.Errorf("efforts not normalized: default=%q complex=%q", l.Router.ThinkingEffort.Default, l.Router.Profile("complex").Effort)
	}
}
