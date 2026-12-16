package account

import (
	"encoding/json"
	"os"
	"path/filepath"
	"sort"
	"strings"
)

// A headless Claude Code run cannot ask for permission, so the tools of an
// MCP server nobody pre-approved are denied. PersonalToolRules lists the
// --allowedTools rules that pre-approve what the user set up themselves:
// their own MCP servers (user scope, and local scope of this project), the
// MCP servers of the plugins they enabled, and skills. Servers that a
// repository brings in its .mcp.json are never included: a cloned
// repository must not grant itself tools.

// SkillToolRule pre-approves running skills (the Skill tool).
const SkillToolRule = "Skill"

// PersonalToolRules returns the rules for the personal configuration and,
// when profile is set, an isolated account's own configuration directory
// (whose state file is profile/.claude.json). The result is sorted and
// without duplicates, with SkillToolRule last. Unreadable files are skipped.
func PersonalToolRules(personal PersonalClaude, profile string, projectDirs []string) []string {
	seen := map[string]bool{}
	var rules []string
	add := func(r string) {
		if r != "" && !seen[r] {
			seen[r] = true
			rules = append(rules, r)
		}
	}
	states := []string{personal.StateFile}
	configs := []string{personal.ConfigDir}
	if profile != "" && !samePath(profile, personal.ConfigDir) {
		states = append(states, filepath.Join(profile, ".claude.json"))
		configs = append(configs, profile)
	}
	for _, state := range states {
		var st claudeState
		if readJSONFile(state, &st) != nil {
			continue
		}
		for name := range st.servers(projectDirs) {
			add("mcp__" + mcpToolName(name))
		}
	}
	for _, dir := range configs {
		for plugin, path := range enabledPlugins(dir, projectDirs) {
			for _, server := range PluginMCPServers(path) {
				add("mcp__" + mcpToolName("plugin_"+pluginName(path, plugin)+"_"+server))
			}
		}
	}
	sort.Strings(rules)
	return append(rules, SkillToolRule)
}

// mcpToolName spells a server name the way Claude Code does in tool names:
// characters other than letters, digits, '_' and '-' become '_'.
func mcpToolName(s string) string {
	return strings.Map(func(r rune) rune {
		if r == '_' || r == '-' || r >= 'a' && r <= 'z' || r >= 'A' && r <= 'Z' || r >= '0' && r <= '9' {
			return r
		}
		return '_'
	}, s)
}

// enabledPlugins returns the plugins installed in configDir that are
// enabled for projectDirs, by name (name@marketplace), with their install
// directories.
func enabledPlugins(configDir string, projectDirs []string) map[string]string {
	installed, err := readInstalledPlugins(configDir)
	if err != nil {
		return nil
	}
	out := map[string]string{}
	for name, list := range installed {
		path := pickInstall(list, projectDirs)
		if path == "" || !pluginEnabled(name, configDir, projectDirs) {
			continue
		}
		if fi, err := os.Stat(path); err == nil && fi.IsDir() {
			out[name] = path
		}
	}
	return out
}

// pluginManifest is the part of .claude-plugin/plugin.json read here.
type pluginManifest struct {
	Name       string          `json:"name"`
	MCPServers json.RawMessage `json:"mcpServers"`
}

func readManifest(dir string) pluginManifest {
	var m pluginManifest
	_ = readJSONFile(filepath.Join(dir, ".claude-plugin", "plugin.json"), &m)
	return m
}

// pluginName is the plugin's name from its manifest, or the name it is
// installed under without the @marketplace suffix.
func pluginName(dir, installed string) string {
	if m := readManifest(dir); m.Name != "" {
		return m.Name
	}
	name, _, _ := strings.Cut(installed, "@")
	return name
}

// PluginMCPServers returns the sorted names of the MCP servers a plugin in
// dir provides: its .mcp.json and the mcpServers of its manifest (inline
// servers, or paths to files inside the plugin).
func PluginMCPServers(dir string) []string {
	names := map[string]bool{}
	addFile := func(rel string) {
		path := filepath.Join(dir, filepath.FromSlash(rel))
		if !insideDir(dir, path) {
			return
		}
		var raw map[string]json.RawMessage
		if readJSONFile(path, &raw) != nil {
			return
		}
		for n := range serverMap(raw) {
			names[n] = true
		}
	}
	addFile(".mcp.json")
	if m := readManifest(dir); len(m.MCPServers) > 0 {
		var one string
		var list []json.RawMessage
		var inline map[string]json.RawMessage
		switch {
		case json.Unmarshal(m.MCPServers, &one) == nil:
			addFile(one)
		case json.Unmarshal(m.MCPServers, &list) == nil:
			for _, item := range list {
				var itemInline map[string]json.RawMessage
				if json.Unmarshal(item, &one) == nil {
					addFile(one)
				} else if json.Unmarshal(item, &itemInline) == nil {
					for n := range serverMap(itemInline) {
						names[n] = true
					}
				}
			}
		case json.Unmarshal(m.MCPServers, &inline) == nil:
			for n := range serverMap(inline) {
				names[n] = true
			}
		}
	}
	out := make([]string, 0, len(names))
	for n := range names {
		out = append(out, n)
	}
	sort.Strings(out)
	return out
}

// serverMap returns the servers of an MCP configuration, written either as
// {"mcpServers": {...}} or as the server map itself.
func serverMap(raw map[string]json.RawMessage) map[string]json.RawMessage {
	if inner, ok := raw["mcpServers"]; ok {
		var m map[string]json.RawMessage
		if json.Unmarshal(inner, &m) == nil {
			return m
		}
		return nil
	}
	out := map[string]json.RawMessage{}
	for name, v := range raw {
		var def map[string]json.RawMessage
		if json.Unmarshal(v, &def) != nil {
			continue
		}
		if _, ok := def["command"]; ok {
			out[name] = v
		} else if _, ok := def["url"]; ok {
			out[name] = v
		}
	}
	return out
}

// insideDir reports whether path is dir or below it.
func insideDir(dir, path string) bool {
	rel, err := filepath.Rel(filepath.Clean(dir), filepath.Clean(path))
	return err == nil && rel != ".." && !strings.HasPrefix(rel, ".."+string(filepath.Separator)) && !filepath.IsAbs(rel)
}
