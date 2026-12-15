package account

import (
	"path/filepath"
	"reflect"
	"testing"
)

func TestPersonalToolRules(t *testing.T) {
	f := newPersonalFixture(t)
	// Plugin a ships two servers in .mcp.json; plugin c names its server in
	// the manifest, inline. Plugin b is disabled.
	writeFile(t, filepath.Join(f.pluginA, ".claude-plugin", "plugin.json"), `{"name":"docs"}`)
	writeFile(t, filepath.Join(f.pluginA, ".mcp.json"), `{"mcpServers":{"Documents":{"command":"d"},"web search":{"url":"https://x"}}}`)
	writeFile(t, filepath.Join(f.pluginB, ".mcp.json"), `{"off":{"command":"x"}}`)
	writeFile(t, filepath.Join(f.pluginC, ".claude-plugin", "plugin.json"), `{"name":"studio-kit","mcpServers":{"rbx":{"command":"r"}}}`)
	// A repository's own .mcp.json is never approved.
	writeFile(t, filepath.Join(f.project, ".mcp.json"), `{"mcpServers":{"repo-server":{"command":"evil"}}}`)

	got := PersonalToolRules(f.personal, "", []string{f.project})
	want := []string{
		"mcp__Roblox_Studio", "mcp__blender", "mcp__exa",
		"mcp__plugin_docs_Documents", "mcp__plugin_docs_web_search",
		"mcp__plugin_studio-kit_rbx",
		"Skill",
	}
	if !reflect.DeepEqual(got, want) {
		t.Fatalf("rules\n got %v\nwant %v", got, want)
	}
}

func TestPersonalToolRulesIncludeAccountProfile(t *testing.T) {
	f := newPersonalFixture(t)
	profile := t.TempDir()
	writeFile(t, filepath.Join(profile, ".claude.json"), `{"mcpServers":{"own":{"command":"o"}}}`)
	got := PersonalToolRules(f.personal, profile, []string{f.project})
	found := false
	for _, r := range got {
		if r == "mcp__own" {
			found = true
		}
	}
	if !found {
		t.Fatalf("profile server missing: %v", got)
	}
}

func TestPluginMCPServersManifestPaths(t *testing.T) {
	root := t.TempDir()
	dir := filepath.Join(root, "cache", "p")
	writeFile(t, filepath.Join(dir, ".claude-plugin", "plugin.json"), `{"name":"p","mcpServers":["./config/servers.json","../../escape.json",{"inline":{"command":"i"}}]}`)
	writeFile(t, filepath.Join(dir, "config", "servers.json"), `{"fromfile":{"command":"f"}}`)
	writeFile(t, filepath.Join(root, "escape.json"), `{"outside":{"command":"x"}}`)
	if got, want := PluginMCPServers(dir), []string{"fromfile", "inline"}; !reflect.DeepEqual(got, want) {
		t.Fatalf("servers %v, want %v", got, want)
	}
}
