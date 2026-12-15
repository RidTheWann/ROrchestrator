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
	for _, a := range []string{"--dangerously-skip-permissions", "--permission-mode=bypassPermissions", "-p", "--mode", "--resume"} {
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
