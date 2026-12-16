package account

import (
	"encoding/json"
	"os"
	"path/filepath"
	"reflect"
	"runtime"
	"strings"
	"sync"
	"testing"
	"time"
)

func writeFile(t *testing.T, path, content string) {
	t.Helper()
	if err := os.MkdirAll(filepath.Dir(path), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(path, []byte(content), 0o600); err != nil {
		t.Fatal(err)
	}
}

func mustJSON(t *testing.T, v any) string {
	t.Helper()
	b, err := json.Marshal(v)
	if err != nil {
		t.Fatal(err)
	}
	return string(b)
}

// personalFixture is a personal Claude Code configuration with MCP servers,
// plugins and skills, and a project directory.
type personalFixture struct {
	personal PersonalClaude
	project  string
	pluginA  string // user scope, enabled
	pluginB  string // user scope, disabled
	pluginC  string // local scope for project, enabled in the project
}

func newPersonalFixture(t *testing.T) personalFixture {
	t.Helper()
	root := t.TempDir()
	f := personalFixture{
		personal: PersonalClaude{ConfigDir: filepath.Join(root, "home", ".claude"), StateFile: filepath.Join(root, "home", ".claude.json")},
		project:  filepath.Join(root, "proj"),
	}
	cache := filepath.Join(f.personal.ConfigDir, "plugins", "cache", "mkt")
	f.pluginA, f.pluginB, f.pluginC = filepath.Join(cache, "a", "1.0.0"), filepath.Join(cache, "b", "1.0.0"), filepath.Join(cache, "c", "2.0.0")
	for _, d := range []string{f.pluginA, f.pluginB, f.pluginC} {
		writeFile(t, filepath.Join(d, ".claude-plugin", "plugin.json"), `{"name":"x"}`)
	}
	// Local-scope keys use the other separator, as Claude Code may on Windows.
	projectKey := strings.ReplaceAll(f.project, string(filepath.Separator), `\`)
	if runtime.GOOS != "windows" {
		projectKey = f.project + "/"
	}
	writeFile(t, f.personal.StateFile, mustJSON(t, map[string]any{
		"numStartups": 3,
		"mcpServers": map[string]any{
			"blender": map[string]any{"command": "uvx", "args": []string{"blender-mcp"}},
			"exa":     map[string]any{"command": "npx", "args": []string{"exa-mcp"}, "env": map[string]string{"EXA_API_KEY": "secret"}},
		},
		"projects": map[string]any{
			projectKey:            map[string]any{"mcpServers": map[string]any{"Roblox_Studio": map[string]any{"command": "studio-mcp"}}},
			"/some/other/project": map[string]any{"mcpServers": map[string]any{"elsewhere": map[string]any{"command": "x"}}},
		},
	}))
	writeFile(t, filepath.Join(f.personal.ConfigDir, "plugins", "installed_plugins.json"), mustJSON(t, map[string]any{
		"version": 2,
		"plugins": map[string]any{
			"a@mkt":       []map[string]string{{"scope": "user", "installPath": f.pluginA}},
			"b@mkt":       []map[string]string{{"scope": "user", "installPath": f.pluginB}},
			"c@mkt":       []map[string]string{{"scope": "local", "installPath": f.pluginC, "projectPath": f.project}},
			"other@mkt":   []map[string]string{{"scope": "project", "installPath": f.pluginA, "projectPath": "/elsewhere"}},
			"missing@mkt": []map[string]string{{"scope": "user", "installPath": filepath.Join(cache, "gone")}},
		},
	}))
	writeFile(t, filepath.Join(f.personal.ConfigDir, "settings.json"),
		`{"enabledPlugins":{"a@mkt":true,"b@mkt":false,"other@mkt":true,"missing@mkt":true}}`)
	writeFile(t, filepath.Join(f.project, ".claude", "settings.local.json"), `{"enabledPlugins":{"c@mkt":true}}`)
	writeFile(t, filepath.Join(f.personal.ConfigDir, "skills", "hello", "SKILL.md"), "---\nname: hello\ndescription: hi\n---\nSay hi.\n")
	writeFile(t, filepath.Join(f.personal.ConfigDir, "skills", "hello", "ref", "notes.md"), "notes")
	writeFile(t, filepath.Join(f.personal.ConfigDir, "commands", "ship.md"), "Ship it.")
	writeFile(t, filepath.Join(f.personal.ConfigDir, "skills", ".hidden", "SKILL.md"), "ignored")
	return f
}

func allInherit() InheritOptions {
	return InheritOptions{MCPServers: true, Plugins: true, Personal: true}
}

func TestPrepareInheritedEverything(t *testing.T) {
	f := newPersonalFixture(t)
	r := openTemp(t)
	a, err := r.Add(AddOptions{Provider: ProviderClaude, ID: "claude-max-1"})
	if err != nil {
		t.Fatal(err)
	}
	in, err := r.PrepareInherited(a, f.personal, []string{f.project, ""}, allInherit())
	if err != nil || len(in.Problems) != 0 {
		t.Fatalf("%v %v", err, in.Problems)
	}
	if want := []string{"Roblox_Studio", "blender", "exa"}; !reflect.DeepEqual(in.MCPServers, want) {
		t.Fatalf("servers %v, want %v", in.MCPServers, want)
	}
	profile, _ := r.ProfileDir(a)
	if dir, name := filepath.Split(in.MCPConfig); filepath.Clean(dir) != filepath.Join(profile, InheritDirName) ||
		!strings.HasPrefix(name, inheritedMCPPrefix) || !strings.HasSuffix(name, ".json") {
		t.Fatalf("mcp config %q, want %s/mcp-<hash>.json", in.MCPConfig, filepath.Join(profile, InheritDirName))
	}
	var cfg struct {
		MCPServers map[string]map[string]any `json:"mcpServers"`
	}
	b, err := os.ReadFile(in.MCPConfig)
	if err != nil || json.Unmarshal(b, &cfg) != nil {
		t.Fatalf("read %v: %s", err, b)
	}
	if cfg.MCPServers["exa"]["env"].(map[string]any)["EXA_API_KEY"] != "secret" || cfg.MCPServers["blender"]["command"] != "uvx" {
		t.Fatalf("server definitions not kept: %s", b)
	}
	if runtime.GOOS != "windows" {
		if fi, _ := os.Stat(in.MCPConfig); fi.Mode().Perm() != 0o600 {
			t.Fatalf("mcp config mode %v (it can hold API keys)", fi.Mode().Perm())
		}
	}
	if want := []string{"a@mkt", "c@mkt"}; !reflect.DeepEqual(in.Plugins, want) {
		t.Fatalf("plugins %v, want %v", in.Plugins, want)
	}
	if len(in.PluginDirs) != 3 {
		t.Fatalf("plugin dirs %v", in.PluginDirs)
	}
	personalPlugin := in.PluginDirs[2]
	if dir, name := filepath.Split(personalPlugin); filepath.Clean(dir) != filepath.Join(profile, InheritDirName) || !strings.HasPrefix(name, personalPluginDir+"-") {
		t.Fatalf("personal plugin %q", personalPlugin)
	}
	if want := []string{f.pluginA, f.pluginC, personalPlugin}; !reflect.DeepEqual(in.PluginDirs, want) {
		t.Fatalf("plugin dirs %v, want %v", in.PluginDirs, want)
	}
	if in.Personal["skills"] != 1 || in.Personal["commands"] != 1 || in.Personal["agents"] != 0 {
		t.Fatalf("personal counts %v", in.Personal)
	}
	for rel, want := range map[string]string{
		"skills/hello/SKILL.md":      "Say hi.",
		"skills/hello/ref/notes.md":  "notes",
		"commands/ship.md":           "Ship it.",
		".claude-plugin/plugin.json": `"name": "personal"`,
	} {
		b, err := os.ReadFile(filepath.Join(personalPlugin, filepath.FromSlash(rel)))
		if err != nil || !strings.Contains(string(b), want) {
			t.Fatalf("%s: %v %q", rel, err, b)
		}
	}
	if _, err := os.Stat(filepath.Join(personalPlugin, "skills", ".hidden")); !os.IsNotExist(err) {
		t.Fatal("hidden entries must not be copied")
	}
}

func TestPrepareInheritedProfileWins(t *testing.T) {
	f := newPersonalFixture(t)
	r := openTemp(t)
	a, _ := r.Add(AddOptions{Provider: ProviderClaude, ID: "claude-max-1"})
	profile, _ := r.ProfileDir(a)
	writeFile(t, filepath.Join(profile, ".claude.json"), `{"mcpServers":{"blender":{"command":"mine"}}}`)
	writeFile(t, filepath.Join(profile, "plugins", "installed_plugins.json"),
		mustJSON(t, map[string]any{"version": 2, "plugins": map[string]any{"a@mkt": []map[string]string{{"scope": "user", "installPath": "/x"}}}}))
	in, err := r.PrepareInherited(a, f.personal, []string{f.project}, allInherit())
	if err != nil {
		t.Fatal(err)
	}
	if want := []string{"Roblox_Studio", "exa"}; !reflect.DeepEqual(in.MCPServers, want) {
		t.Fatalf("servers %v, want %v", in.MCPServers, want)
	}
	if want := []string{"c@mkt"}; !reflect.DeepEqual(in.Plugins, want) {
		t.Fatalf("plugins %v, want %v", in.Plugins, want)
	}
}

func TestPrepareInheritedOptionsAndOtherProject(t *testing.T) {
	f := newPersonalFixture(t)
	r := openTemp(t)
	a, _ := r.Add(AddOptions{Provider: ProviderClaude, ID: "claude-max-1"})
	in, err := r.PrepareInherited(a, f.personal, []string{f.project}, allInherit())
	if err != nil || in.MCPConfig == "" {
		t.Fatalf("%v %+v", err, in)
	}
	// Turning everything off passes nothing on, but keeps what an earlier
	// (possibly still running) run uses.
	first := in
	in, err = r.PrepareInherited(a, f.personal, []string{f.project}, InheritOptions{})
	if err != nil || !in.Empty() {
		t.Fatalf("%v %+v", err, in)
	}
	for _, p := range append([]string{first.MCPConfig}, first.PluginDirs...) {
		if _, err := os.Stat(p); err != nil {
			t.Fatalf("%s removed while another run may use it: %v", p, err)
		}
	}
	// In another project only user-scope items apply.
	in, err = r.PrepareInherited(a, f.personal, []string{t.TempDir()}, InheritOptions{MCPServers: true, Plugins: true})
	if err != nil {
		t.Fatal(err)
	}
	if want := []string{"blender", "exa"}; !reflect.DeepEqual(in.MCPServers, want) {
		t.Fatalf("servers %v, want %v", in.MCPServers, want)
	}
	if want := []string{"a@mkt"}; !reflect.DeepEqual(in.Plugins, want) {
		t.Fatalf("plugins %v, want %v", in.Plugins, want)
	}
}

func TestPrepareInheritedOnlyForIsolatedClaude(t *testing.T) {
	f := newPersonalFixture(t)
	r := openTemp(t)
	native, err := r.Add(AddOptions{Provider: ProviderClaude, ID: "claude-native", Native: true})
	if err != nil {
		t.Fatal(err)
	}
	for _, a := range []*Account{nil, native, {ID: "default", Provider: ProviderAntigravity, Isolation: IsolationNative}} {
		in, err := r.PrepareInherited(a, f.personal, []string{f.project}, allInherit())
		if err != nil || !in.Empty() {
			t.Fatalf("%v: %v %+v", a, err, in)
		}
	}
}

func TestPrepareInheritedNothingPersonal(t *testing.T) {
	r := openTemp(t)
	a, _ := r.Add(AddOptions{Provider: ProviderClaude, ID: "claude-max-1"})
	home := t.TempDir()
	in, err := r.PrepareInherited(a, PersonalClaude{ConfigDir: filepath.Join(home, ".claude"), StateFile: filepath.Join(home, ".claude.json")}, []string{home}, allInherit())
	if err != nil || !in.Empty() || len(in.Problems) != 0 {
		t.Fatalf("%v %+v", err, in)
	}
}

func TestPrepareInheritedBrokenStateIsAProblem(t *testing.T) {
	f := newPersonalFixture(t)
	writeFile(t, f.personal.StateFile, "{not json")
	r := openTemp(t)
	a, _ := r.Add(AddOptions{Provider: ProviderClaude, ID: "claude-max-1"})
	in, err := r.PrepareInherited(a, f.personal, []string{f.project}, allInherit())
	if err != nil {
		t.Fatal(err)
	}
	if in.MCPConfig != "" || len(in.Problems) != 1 || !strings.HasPrefix(in.Problems[0], "MCP servers:") {
		t.Fatalf("%+v", in)
	}
	if len(in.Plugins) != 2 {
		t.Fatalf("plugins must still be inherited: %+v", in)
	}
}

func TestPersonalPluginRebuildsOnlyOnChange(t *testing.T) {
	f := newPersonalFixture(t)
	dest := filepath.Join(t.TempDir(), InheritDirName, personalPluginDir)
	os.MkdirAll(filepath.Dir(dest), 0o700)
	if _, _, err := syncPersonalPlugin(f.personal.ConfigDir, dest); err != nil {
		t.Fatal(err)
	}
	marker := filepath.Join(dest, "marker")
	writeFile(t, marker, "x")
	if _, _, err := syncPersonalPlugin(f.personal.ConfigDir, dest); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(marker); err != nil {
		t.Fatal("an unchanged source must not be copied again")
	}
	skill := filepath.Join(f.personal.ConfigDir, "skills", "hello", "SKILL.md")
	writeFile(t, skill, "changed")
	later := time.Now().Add(time.Minute)
	os.Chtimes(skill, later, later)
	if _, _, err := syncPersonalPlugin(f.personal.ConfigDir, dest); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(marker); !os.IsNotExist(err) {
		t.Fatal("a changed source must be copied again")
	}
	if b, _ := os.ReadFile(filepath.Join(dest, "skills", "hello", "SKILL.md")); string(b) != "changed" {
		t.Fatalf("copy not updated: %q", b)
	}
}

func TestPersonalPluginFollowsSkillLinks(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("symbolic links need extra privileges on Windows")
	}
	cfg := filepath.Join(t.TempDir(), ".claude")
	checkout := t.TempDir()
	writeFile(t, filepath.Join(checkout, "SKILL.md"), "linked skill")
	os.MkdirAll(filepath.Join(cfg, "skills"), 0o700)
	if err := os.Symlink(checkout, filepath.Join(cfg, "skills", "linked")); err != nil {
		t.Fatal(err)
	}
	dest := filepath.Join(t.TempDir(), InheritDirName, personalPluginDir)
	os.MkdirAll(filepath.Dir(dest), 0o700)
	dir, counts, err := syncPersonalPlugin(cfg, dest)
	if err != nil || dir != dest || counts["skills"] != 1 {
		t.Fatalf("%q %v %v", dir, counts, err)
	}
	if b, _ := os.ReadFile(filepath.Join(dest, "skills", "linked", "SKILL.md")); string(b) != "linked skill" {
		t.Fatalf("linked skill not copied: %q", b)
	}
}

func TestInstalledPluginsVersion1(t *testing.T) {
	cfg := t.TempDir()
	path := filepath.Join(t.TempDir(), "p")
	os.MkdirAll(path, 0o700)
	writeFile(t, filepath.Join(cfg, "plugins", "installed_plugins.json"),
		mustJSON(t, map[string]any{"version": 1, "plugins": map[string]any{"old@mkt": map[string]string{"installPath": path}}}))
	writeFile(t, filepath.Join(cfg, "settings.json"), `{"enabledPlugins":{"old@mkt":true}}`)
	dirs, names, err := InheritedPlugins(cfg, t.TempDir(), nil)
	if err != nil || !reflect.DeepEqual(dirs, []string{path}) || !reflect.DeepEqual(names, []string{"old@mkt"}) {
		t.Fatalf("%v %v %v", dirs, names, err)
	}
}

func TestPersonalClaudeFrom(t *testing.T) {
	p, err := PersonalClaudeFrom([]string{"PATH=/bin", "CLAUDE_CONFIG_DIR=/cfg/claude"})
	if err != nil || p.ConfigDir != "/cfg/claude" || p.StateFile != filepath.Join("/cfg/claude", ".claude.json") {
		t.Fatalf("%+v %v", p, err)
	}
	home, _ := os.UserHomeDir()
	p, err = PersonalClaudeFrom([]string{"PATH=/bin"})
	if err != nil || p.ConfigDir != filepath.Join(home, ".claude") || p.StateFile != filepath.Join(home, ".claude.json") {
		t.Fatalf("%+v %v", p, err)
	}
}

func TestMCPServersNeedingApproval(t *testing.T) {
	got := MCPServersNeedingApproval([]string{"blender", "exa", "Roblox_Studio"},
		[]string{"Read", "mcp__blender", "mcp__exa__web_search", "mcp__blenderx"})
	if want := []string{"Roblox_Studio"}; !reflect.DeepEqual(got, want) {
		t.Fatalf("%v, want %v", got, want)
	}
}

// Runs of one account in parallel processes must never change or delete a
// file another run passed to Claude Code (audit H21).
func TestPrepareInheritedParallelRunsDoNotClobber(t *testing.T) {
	f := newPersonalFixture(t)
	r := openTemp(t)
	a, _ := r.Add(AddOptions{Provider: ProviderClaude, ID: "claude-max-1"})
	// Run 1 in the project (local-scope server included).
	in1, err := r.PrepareInherited(a, f.personal, []string{f.project}, allInherit())
	if err != nil || in1.MCPConfig == "" {
		t.Fatalf("%v %+v", err, in1)
	}
	before, _ := os.ReadFile(in1.MCPConfig)
	// Run 2 elsewhere (another server set), from a second process's view
	// of the registry.
	r2, _, err := Open(r.Dir())
	if err != nil {
		t.Fatal(err)
	}
	in2, err := r2.PrepareInherited(a, f.personal, []string{t.TempDir()}, allInherit())
	if err != nil || in2.MCPConfig == "" {
		t.Fatalf("%v %+v", err, in2)
	}
	if in2.MCPConfig == in1.MCPConfig {
		t.Fatalf("different server sets share %s", in1.MCPConfig)
	}
	// Run 3 is read-only: no MCP servers.
	in3, err := r2.PrepareInherited(a, f.personal, []string{f.project}, InheritOptions{Plugins: true, Personal: true})
	if err != nil || in3.MCPConfig != "" {
		t.Fatalf("%v %+v", err, in3)
	}
	if after, err := os.ReadFile(in1.MCPConfig); err != nil || string(after) != string(before) {
		t.Fatalf("run 1's MCP config changed or vanished: %v", err)
	}
	// Run 4 has changed personal skills: a new copy, the old one is kept.
	skill := filepath.Join(f.personal.ConfigDir, "skills", "hello", "SKILL.md")
	writeFile(t, skill, "changed")
	later := time.Now().Add(time.Minute)
	os.Chtimes(skill, later, later)
	in4, err := r.PrepareInherited(a, f.personal, []string{f.project}, allInherit())
	if err != nil {
		t.Fatal(err)
	}
	old, cur := in1.PluginDirs[len(in1.PluginDirs)-1], in4.PluginDirs[len(in4.PluginDirs)-1]
	if old == cur {
		t.Fatal("changed personal files reused the old copy")
	}
	if b, _ := os.ReadFile(filepath.Join(old, "skills", "hello", "SKILL.md")); !strings.Contains(string(b), "Say hi.") {
		t.Fatalf("run 1's personal plugin changed: %q", b)
	}
	if b, _ := os.ReadFile(filepath.Join(cur, "skills", "hello", "SKILL.md")); string(b) != "changed" {
		t.Fatalf("new copy not updated: %q", b)
	}
}

func TestPrepareInheritedConcurrent(t *testing.T) {
	f := newPersonalFixture(t)
	r := openTemp(t)
	a, _ := r.Add(AddOptions{Provider: ProviderClaude, ID: "claude-max-1"})
	var wg sync.WaitGroup
	results := make([]Inherited, 8)
	errs := make([]error, len(results))
	for i := range results {
		wg.Add(1)
		go func(i int) {
			defer wg.Done()
			reg, _, err := Open(r.Dir())
			if err != nil {
				errs[i] = err
				return
			}
			results[i], errs[i] = reg.PrepareInherited(a, f.personal, []string{f.project}, allInherit())
		}(i)
	}
	wg.Wait()
	for i, in := range results {
		if errs[i] != nil || len(in.Problems) != 0 {
			t.Fatalf("run %d: %v %v", i, errs[i], in.Problems)
		}
		if in.MCPConfig != results[0].MCPConfig || !reflect.DeepEqual(in.PluginDirs, results[0].PluginDirs) {
			t.Fatalf("run %d got other files: %+v vs %+v", i, in, results[0])
		}
		if _, err := os.Stat(filepath.Join(in.PluginDirs[len(in.PluginDirs)-1], "commands", "ship.md")); err != nil {
			t.Fatal(err)
		}
	}
}

func TestPruneInheritedRemovesOnlyAbandoned(t *testing.T) {
	base := filepath.Join(t.TempDir(), InheritDirName)
	old := time.Now().Add(-inheritedStaleAfter - time.Hour)
	mk := func(name string, dir, stale bool) string {
		p := filepath.Join(base, name)
		if dir {
			writeFile(t, filepath.Join(p, fingerprintFile), "fp")
			if stale {
				os.Chtimes(filepath.Join(p, fingerprintFile), old, old)
			}
		} else {
			writeFile(t, p, "{}")
		}
		if stale {
			os.Chtimes(p, old, old)
		}
		return p
	}
	staleMCP := mk("mcp-0123456789abcdef.json", false, true)
	legacyMCP := mk(legacyMCPFile, false, true)
	legacyPlugin := mk(personalPluginDir, true, true)
	stalePlugin := mk(personalPluginDir+"-0123456789abcdef", true, true)
	keptStale := mk("mcp-fedcba9876543210.json", false, true)
	freshMCP := mk("mcp-1111111111111111.json", false, false)
	freshPlugin := mk(personalPluginDir+"-2222222222222222", true, false)
	foreign := mk("notes.txt", false, true)
	pruneInherited(base, map[string]bool{filepath.Base(keptStale): true}, time.Now().Add(-inheritedStaleAfter))
	for _, p := range []string{staleMCP, legacyMCP, legacyPlugin, stalePlugin} {
		if _, err := os.Lstat(p); !os.IsNotExist(err) {
			t.Errorf("%s not pruned: %v", p, err)
		}
	}
	for _, p := range []string{keptStale, freshMCP, freshPlugin, foreign} {
		if _, err := os.Lstat(p); err != nil {
			t.Errorf("%s pruned: %v", p, err)
		}
	}
}
