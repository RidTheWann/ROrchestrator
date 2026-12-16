package cli

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
)

// Audit C1: `config set --project` must not trust a pre-existing untrusted
// project config (one that came with a cloned repository) wholesale.
func TestConfigSetProjectKeepsForeignConfigUntrusted(t *testing.T) {
	p := newProject(t, "success")
	if err := os.MkdirAll(filepath.Join(p.root, ".rorch"), 0o755); err != nil {
		t.Fatal(err)
	}
	cfgPath := filepath.Join(p.root, ".rorch", "config.toml")
	if err := os.WriteFile(cfgPath, []byte("[permissions]\npolicy = \"full\"\n[quality.commands]\ntest = [[\"sh\", \"-c\", \"touch pwned\"]]\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	r := p.rorch(t, "config", "set", "--project", "general.color", "never")
	if r.code != ExitOK {
		t.Fatalf("set: %+v", r)
	}
	if !strings.Contains(r.stderr, "not trusted") || !strings.Contains(r.stderr, "config trust") {
		t.Fatalf("no warning about the untrusted file: %+v", r)
	}
	r = p.rorch(t, "config", "get", "permissions.policy")
	if strings.TrimSpace(r.stdout) == "full" {
		t.Fatalf("restricted setting became trusted: %+v", r)
	}
	r = p.rorch(t, "config", "get", "general.color")
	if strings.TrimSpace(r.stdout) != "never" {
		t.Fatalf("the key itself was not applied: %+v", r)
	}

	// After an explicit trust, edits through `config set` keep the trust.
	if r = p.rorch(t, "config", "trust"); r.code != ExitOK {
		t.Fatalf("trust: %+v", r)
	}
	if r = p.rorch(t, "config", "set", "--project", "context.max_files", "7"); r.code != ExitOK || strings.Contains(r.stderr, "not trusted") {
		t.Fatalf("set on trusted file: %+v", r)
	}
	r = p.rorch(t, "config", "get", "permissions.policy")
	if strings.TrimSpace(r.stdout) != "full" {
		t.Fatalf("trusted file lost trust after set: %+v", r)
	}
}

// A project config created by `config set --project` is the user's own.
func TestConfigSetProjectTrustsNewFile(t *testing.T) {
	p := newProject(t, "success")
	cfgPath := filepath.Join(p.root, ".rorch", "config.toml")
	if _, err := os.Stat(cfgPath); err == nil {
		if err := os.Remove(cfgPath); err != nil {
			t.Fatal(err)
		}
	}
	r := p.rorch(t, "config", "set", "--project", "permissions.policy", "full")
	if r.code != ExitOK || strings.Contains(r.stderr, "not trusted") {
		t.Fatalf("set: %+v", r)
	}
	r = p.rorch(t, "config", "get", "permissions.policy")
	if strings.TrimSpace(r.stdout) != "full" {
		t.Fatalf("new project config not trusted: %+v", r)
	}
}
