package cli

import (
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/provider/providertest"
)

// personalClaudeForAgy writes a personal Claude Code configuration and
// points CLAUDE_CONFIG_DIR at it.
func personalClaudeForAgy(t *testing.T) string {
	t.Helper()
	dir := t.TempDir()
	plugin := filepath.Join(dir, "plugins", "cache", "mkt", "tools", "1.0.0")
	files := map[string]string{
		filepath.Join(dir, ".claude.json"): `{"mcpServers":{
			"blender":{"command":"uvx","args":["mcp-for-blender"]},
			"exa":{"command":"npx","args":["-y","exa-mcp-server"],"env":{"EXA_API_KEY":"do-not-print-42"}},
			"legacy":{"type":"sse","url":"https://example.com/sse"}}}`,
		filepath.Join(dir, "plugins", "installed_plugins.json"): `{"version":2,"plugins":{"tools@mkt":[{"scope":"user","installPath":"` + filepath.ToSlash(plugin) + `"}]}}`,
		filepath.Join(dir, "settings.json"):                     `{"enabledPlugins":{"tools@mkt":true}}`,
		filepath.Join(plugin, ".claude-plugin", "plugin.json"):  `{"name":"tools"}`,
		filepath.Join(dir, "skills", "hello", "SKILL.md"):       "---\nname: hello\ndescription: hi\n---\nSay hi.\n",
	}
	for p, c := range files {
		os.MkdirAll(filepath.Dir(p), 0o700)
		if err := os.WriteFile(p, []byte(c), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	t.Setenv("CLAUDE_CONFIG_DIR", dir)
	return dir
}

func TestAccountsSyncAgy(t *testing.T) {
	p := newProject(t, "success")
	personalClaudeForAgy(t)
	state := filepath.Join(t.TempDir(), "agy-state.json")
	t.Setenv("FAKE_AGY_STATE", state)
	os.WriteFile(state, []byte(`{"mcp":{"blender":["blender","--","uvx","mcp-for-blender"]}}`), 0o600)

	// --dry-run shows the plan and changes nothing; secrets are never shown.
	r := p.rorch(t, "accounts", "sync-agy", "--dry-run")
	if r.code != ExitOK {
		t.Fatalf("dry run: %+v", r)
	}
	for _, want := range []string{"blender — skipped: agy already has it", "agy mcp add --env EXA_API_KEY=*** exa -- npx -y exa-mcp-server",
		"legacy — skipped: agy supports only stdio and http", "agy plugin import claude", "personal (1 skills)"} {
		if !strings.Contains(r.stdout, want) {
			t.Errorf("dry run output missing %q:\n%s", want, r.stdout)
		}
	}
	if strings.Contains(r.stdout+r.stderr, "do-not-print-42") {
		t.Fatalf("secret printed:\n%s", r.stdout)
	}
	if st := providertest.ReadAgyState(t, state); len(st.MCP) != 1 || len(st.Imports) != 0 {
		t.Fatalf("dry run changed agy: %+v", st)
	}

	// Without a terminal, a real sync needs --yes.
	if r = p.rorch(t, "accounts", "sync-agy"); r.code == ExitOK || !strings.Contains(r.stderr, "--yes") {
		t.Fatalf("unconfirmed sync: %+v", r)
	}

	r = p.rorch(t, "accounts", "sync-agy", "--yes")
	if r.code != ExitOK {
		t.Fatalf("sync: %+v", r)
	}
	st := providertest.ReadAgyState(t, state)
	if want := []string{"--env", "EXA_API_KEY=do-not-print-42", "exa", "--", "npx", "-y", "exa-mcp-server"}; !reflect.DeepEqual(st.MCP["exa"], want) {
		t.Fatalf("exa added as %q, want %q", st.MCP["exa"], want)
	}
	if !reflect.DeepEqual(st.MCP["blender"], []string{"blender", "--", "uvx", "mcp-for-blender"}) {
		t.Fatalf("agy's own server changed: %q", st.MCP["blender"])
	}
	if len(st.Imports) != 2 || st.Imports[0] != "claude" || filepath.Base(st.Imports[1]) != "personal-plugin" {
		t.Fatalf("imports %q", st.Imports)
	}
	if strings.Contains(r.stdout+r.stderr, "do-not-print-42") {
		t.Fatalf("secret printed:\n%s", r.stdout)
	}

	// A second sync finds nothing left to add.
	r = p.rorch(t, "accounts", "sync-agy", "--yes", "--json")
	if r.code != ExitOK {
		t.Fatalf("second sync: %+v", r)
	}
	var res struct {
		Steps []struct {
			Kind, Name, Status, Command string
		} `json:"steps"`
	}
	decodeAny(t, r, &res)
	for _, s := range res.Steps {
		if s.Status != "skipped" {
			t.Fatalf("second sync would change agy: %+v", res.Steps)
		}
	}
}

func TestAccountsSyncAgyFailure(t *testing.T) {
	p := newProject(t, "mcp_add_fail")
	personalClaudeForAgy(t)
	t.Setenv("FAKE_AGY_STATE", filepath.Join(t.TempDir(), "agy-state.json"))
	r := p.rorch(t, "accounts", "sync-agy", "--yes")
	if r.code == ExitOK || !strings.Contains(r.stdout, "could not save MCP configuration") || !strings.Contains(r.stderr, "agy changes failed") {
		t.Fatalf("failure not reported: %+v", r)
	}
	if strings.Contains(r.stdout+r.stderr, "do-not-print-42") {
		t.Fatalf("secret printed:\n%s\n%s", r.stdout, r.stderr)
	}
}
