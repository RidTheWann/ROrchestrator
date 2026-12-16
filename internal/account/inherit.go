package account

import (
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"runtime"
	"sort"
	"strings"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/fsutil"
)

// An isolated Claude Code account has its own CLAUDE_CONFIG_DIR, so the MCP
// servers, plugins, skills, commands and agents of the personal Claude Code
// configuration (the one `claude` uses outside ROrchestrator) are invisible
// to it. This file hands them to the account for one run, read-only, with
// the documented per-session flags --mcp-config and --plugin-dir. Nothing is
// ever written to the personal configuration, and the account's own
// configuration always wins on a name clash.

// InheritDirName is the directory, inside an isolated profile directory, that
// holds what the account inherits. It is rebuilt before runs as needed.
//
// Several ROrchestrator processes can run the same account at once, so the
// files a run hands to Claude Code are content-addressed and never
// rewritten in place or deleted while they may be in use: the MCP config is
// mcp-<hash>.json and the personal plugin personal-plugin-<hash>, where the
// hash covers their content. Each run marks the files it uses as fresh;
// only files no run has used for inheritedStaleAfter are removed.
const InheritDirName = "ro-inherited"

// PersonalPluginName is the name of the plugin that carries the personal
// skills, commands and agents (they are namespaced as personal:<name>).
const PersonalPluginName = "personal"

const (
	// legacyMCPFile and personalPluginDir are the fixed names older
	// versions used in a profile (personalPluginDir is still the stable
	// directory prepared for agy, which imports it once).
	legacyMCPFile         = "mcp.json"
	inheritedMCPPrefix    = "mcp-"
	personalPluginDir     = "personal-plugin"
	inheritedHashLen      = 16
	inheritedStaleAfter   = 48 * time.Hour
	fingerprintFile       = ".ro-fingerprint"
	maxClaudeStateBytes   = 64 << 20
	maxPersonalCopyBytes  = 256 << 20
	maxPersonalCopyFiles  = 20000
	maxPersonalCopyDepth  = 16
	personalPluginVersion = "1.0.0"
)

// personalDirs are the personal configuration folders copied into the
// personal plugin; each is a standard plugin component folder.
var personalDirs = []string{"skills", "commands", "agents"}

// PersonalClaude locates the personal Claude Code configuration.
type PersonalClaude struct {
	// ConfigDir holds settings.json, plugins/, skills/, commands/, agents/.
	ConfigDir string
	// StateFile is .claude.json, which holds user- and local-scope MCP servers.
	StateFile string
}

// PersonalClaudeFrom returns the configuration Claude Code uses when started
// outside ROrchestrator with the environment environ (normally os.Environ()):
// CLAUDE_CONFIG_DIR and the .claude.json inside it when set, otherwise
// ~/.claude and ~/.claude.json.
func PersonalClaudeFrom(environ []string) (PersonalClaude, error) {
	dir := ""
	for _, kv := range environ {
		name, val, ok := strings.Cut(kv, "=")
		if ok && strings.EqualFold(name, "CLAUDE_CONFIG_DIR") {
			dir = val
		}
	}
	if dir != "" {
		return PersonalClaude{ConfigDir: dir, StateFile: filepath.Join(dir, ".claude.json")}, nil
	}
	home, err := os.UserHomeDir()
	if err != nil {
		return PersonalClaude{}, err
	}
	return PersonalClaude{ConfigDir: filepath.Join(home, ".claude"), StateFile: filepath.Join(home, ".claude.json")}, nil
}

// InheritOptions selects what an account inherits.
type InheritOptions struct {
	MCPServers bool
	Plugins    bool
	// Personal covers skills, commands and agents.
	Personal bool
}

// Inherited is what an account inherits for one run.
type Inherited struct {
	// MCPConfig is the --mcp-config file ("" when there are no servers).
	MCPConfig  string
	MCPServers []string
	// PluginDirs are the --plugin-dir directories: installed plugins and,
	// last, the personal plugin.
	PluginDirs []string
	// Plugins are the inherited installed plugins (name@marketplace).
	Plugins []string
	// Personal counts the inherited skills, commands and agents by folder.
	Personal map[string]int
	// Problems are non-fatal: whatever could be prepared is still returned.
	Problems []string
}

// Empty reports whether nothing is inherited.
func (in Inherited) Empty() bool { return in.MCPConfig == "" && len(in.PluginDirs) == 0 }

// PrepareInherited prepares what an isolated Claude account inherits from
// personal for a run in projectDirs (the project root and the working
// directory, used for local-scope MCP servers and project-scoped plugins).
// Accounts that are not isolated Claude profiles inherit nothing: they
// already run with the personal configuration.
func (r *Registry) PrepareInherited(a *Account, personal PersonalClaude, projectDirs []string, opts InheritOptions) (Inherited, error) {
	var in Inherited
	if a == nil || a.Isolation != IsolationConfigDir || a.Provider != ProviderClaude {
		return in, nil
	}
	profile, err := r.ProfileDir(a)
	if err != nil {
		return in, err
	}
	if samePath(personal.ConfigDir, profile) {
		return in, nil
	}
	base := filepath.Join(profile, InheritDirName)
	if err := ensurePrivateDir(base); err != nil {
		return in, err
	}
	problem := func(what string, err error) {
		in.Problems = append(in.Problems, fmt.Sprintf("%s: %v", what, err))
	}
	// What other runs of this account use is never removed here: a run that
	// inherits less (a read-only run has no MCP servers) simply does not
	// pass it on.
	if opts.MCPServers {
		path, names, err := writeInheritedMCP(base, personal.StateFile, filepath.Join(profile, ".claude.json"), projectDirs)
		if err != nil {
			problem("MCP servers", err)
		}
		in.MCPConfig, in.MCPServers = path, names
	}
	if opts.Plugins {
		dirs, names, err := InheritedPlugins(personal.ConfigDir, profile, projectDirs)
		if err != nil {
			problem("plugins", err)
		}
		in.PluginDirs, in.Plugins = dirs, names
	}
	keep := map[string]bool{}
	if in.MCPConfig != "" {
		keep[filepath.Base(in.MCPConfig)] = true
	}
	if opts.Personal {
		dir, counts, err := syncPersonalPluginShared(personal.ConfigDir, base)
		if err != nil {
			problem("skills, commands and agents", err)
		}
		if dir != "" {
			in.PluginDirs = append(in.PluginDirs, dir)
			in.Personal = counts
			keep[filepath.Base(dir)] = true
		}
	}
	pruneInherited(base, keep, time.Now().Add(-inheritedStaleAfter))
	return in, nil
}

// pruneInherited removes what earlier runs generated in base (an
// ro-inherited folder of a profile) and no run has used since cutoff,
// except the entries named in keep. Files in use are refreshed by every run
// that uses them, so only abandoned ones are old enough to go.
func pruneInherited(base string, keep map[string]bool, cutoff time.Time) {
	entries, err := os.ReadDir(base)
	if err != nil {
		return
	}
	for _, e := range entries {
		name := e.Name()
		if keep[name] || !generatedInherited(name) {
			continue
		}
		p := filepath.Join(base, name)
		fi, err := os.Lstat(p)
		if err != nil || !lastUsed(p, fi).Before(cutoff) {
			continue
		}
		if fi.IsDir() && fi.Mode()&os.ModeSymlink == 0 {
			_ = removeInherited(p)
		} else {
			_ = os.Remove(p) // a file, or a link itself (never its target)
		}
	}
}

// generatedInherited reports whether name is something PrepareInherited (or
// an older version of it) generates: MCP configs, personal plugin copies
// and their temporary files.
func generatedInherited(name string) bool {
	switch {
	case name == legacyMCPFile, name == personalPluginDir:
		return true
	case strings.HasPrefix(name, inheritedMCPPrefix) && strings.HasSuffix(name, ".json"):
		return true
	case strings.HasPrefix(name, personalPluginDir+"-"):
		return true
	case strings.HasPrefix(name, ".personal-"), strings.HasPrefix(name, "."+inheritedMCPPrefix), strings.HasPrefix(name, "."+legacyMCPFile):
		return true
	}
	return false
}

// lastUsed is when a run last used an inherited entry: its modification
// time, or for a plugin copy the later of the directory's and its
// fingerprint file's (which every run that reuses the copy refreshes).
func lastUsed(p string, fi os.FileInfo) time.Time {
	t := fi.ModTime()
	if fi.IsDir() {
		if f, err := os.Stat(filepath.Join(p, fingerprintFile)); err == nil && f.ModTime().After(t) {
			t = f.ModTime()
		}
	}
	return t
}

// touch marks path as used now.
func touch(path string) {
	now := time.Now()
	_ = os.Chtimes(path, now, now)
}

// ---- MCP servers ------------------------------------------------------------

// claudeState is the part of a Claude Code state file that holds MCP
// servers: user scope at the top level, local scope per project directory.
type claudeState struct {
	MCPServers map[string]json.RawMessage `json:"mcpServers"`
	Projects   map[string]struct {
		MCPServers map[string]json.RawMessage `json:"mcpServers"`
	} `json:"projects"`
}

// readJSONFile decodes a JSON file into v; a missing or empty file leaves v
// unchanged.
func readJSONFile(path string, v any) error {
	f, err := os.Open(path)
	if errors.Is(err, os.ErrNotExist) {
		return nil
	}
	if err != nil {
		return err
	}
	defer f.Close()
	b, err := io.ReadAll(io.LimitReader(f, maxClaudeStateBytes+1))
	if err != nil {
		return err
	}
	if len(b) > maxClaudeStateBytes {
		return fmt.Errorf("%s is larger than %d MiB", path, maxClaudeStateBytes>>20)
	}
	if len(bytes.TrimSpace(b)) == 0 {
		return nil
	}
	if err := json.Unmarshal(b, v); err != nil {
		return fmt.Errorf("%s: %w", path, err)
	}
	return nil
}

// servers returns the user-scope servers plus the local-scope servers of
// the project directories in dirs (local scope wins, as in Claude Code).
func (st *claudeState) servers(dirs []string) map[string]json.RawMessage {
	out := map[string]json.RawMessage{}
	for name, v := range st.MCPServers {
		out[name] = v
	}
	for key, p := range st.Projects {
		if !matchesAny(key, dirs) {
			continue
		}
		for name, v := range p.MCPServers {
			out[name] = v
		}
	}
	return out
}

// InheritedMCPServers returns the MCP servers of the personal state file
// (user scope, and local scope of projectDirs) that the profile's own state
// file does not define.
func InheritedMCPServers(personalState, profileState string, projectDirs []string) (map[string]json.RawMessage, error) {
	if samePath(personalState, profileState) {
		return nil, nil
	}
	var personal claudeState
	if err := readJSONFile(personalState, &personal); err != nil {
		return nil, err
	}
	inherited := personal.servers(projectDirs)
	if len(inherited) == 0 {
		return nil, nil
	}
	var own claudeState
	if err := readJSONFile(profileState, &own); err != nil {
		return nil, err
	}
	for name := range own.servers(projectDirs) {
		delete(inherited, name)
	}
	return inherited, nil
}

// writeInheritedMCP writes the inherited servers to a content-addressed
// file in dir (owner-only: server definitions can hold API keys) and returns
// its path with the sorted names. The file is written atomically and never
// changed afterwards, so runs that use other servers at the same time never
// see it change. With nothing to inherit it returns "" and writes nothing.
func writeInheritedMCP(dir, personalState, profileState string, projectDirs []string) (string, []string, error) {
	servers, err := InheritedMCPServers(personalState, profileState, projectDirs)
	if err != nil || len(servers) == 0 {
		return "", nil, err
	}
	names := sortedKeys(servers)
	b, err := json.MarshalIndent(map[string]any{"mcpServers": servers}, "", "  ")
	if err != nil {
		return "", nil, err
	}
	b = append(b, '\n')
	sum := sha256.Sum256(b)
	path := filepath.Join(dir, inheritedMCPPrefix+hex.EncodeToString(sum[:])[:inheritedHashLen]+".json")
	if err := checkNoSymlink(path); err != nil {
		return "", nil, err
	}
	if old, err := os.ReadFile(path); err == nil && bytes.Equal(old, b) {
		touch(path)
		return path, names, nil
	}
	if err := fsutil.AtomicWrite(path, b, 0o600); err != nil {
		// Another run may have written the same file meanwhile; on Windows
		// replacing a file another process has open fails with "Access is
		// denied", but its content is identical by construction.
		if waitForContent(path, b, 2*time.Second) {
			touch(path)
			return path, names, nil
		}
		return "", nil, err
	}
	return path, names, nil
}

// MCPServersNeedingApproval returns the names in servers that no rule in
// allowed pre-approves (`mcp__<server>`, `mcp__<server>__*` or one of its
// tools). In a headless run nobody can approve their tools, so Claude Code
// denies them.
func MCPServersNeedingApproval(servers, allowed []string) []string {
	var out []string
	for _, s := range servers {
		prefix := "mcp__" + s
		ok := false
		for _, rule := range allowed {
			rule = strings.TrimSpace(rule)
			if rule == prefix || strings.HasPrefix(rule, prefix+"__") {
				ok = true
				break
			}
		}
		if !ok {
			out = append(out, s)
		}
	}
	return out
}

// ---- Installed plugins ------------------------------------------------------

// installedPlugins is plugins/installed_plugins.json (version 2: a list of
// installations per plugin; version 1: one installation per plugin).
type installedPlugins struct {
	Version int                        `json:"version"`
	Plugins map[string]json.RawMessage `json:"plugins"`
}

type pluginInstall struct {
	Scope       string `json:"scope"`
	InstallPath string `json:"installPath"`
	ProjectPath string `json:"projectPath"`
}

func readInstalledPlugins(configDir string) (map[string][]pluginInstall, error) {
	var f installedPlugins
	if err := readJSONFile(filepath.Join(configDir, "plugins", "installed_plugins.json"), &f); err != nil {
		return nil, err
	}
	out := map[string][]pluginInstall{}
	for name, raw := range f.Plugins {
		var list []pluginInstall
		if err := json.Unmarshal(raw, &list); err != nil {
			var one pluginInstall
			if err := json.Unmarshal(raw, &one); err != nil {
				continue
			}
			if one.Scope == "" {
				one.Scope = "user"
			}
			list = []pluginInstall{one}
		}
		out[name] = list
	}
	return out, nil
}

type settingsFile struct {
	EnabledPlugins map[string]bool `json:"enabledPlugins"`
}

// enabledIn returns the enabledPlugins entry of a settings file (ok=false
// when the file or the entry is absent).
func enabledIn(path, plugin string) (enabled, ok bool) {
	var s settingsFile
	if err := readJSONFile(path, &s); err != nil {
		return false, false
	}
	v, ok := s.EnabledPlugins[plugin]
	return v, ok
}

// InheritedPlugins returns the install directories of the plugins installed
// in the personal configuration that are enabled for this run and not
// installed in the profile itself (profile "" means none), with their names
// (sorted by name). A plugin counts as enabled as Claude Code decides it:
// the most specific of the project's .claude/settings.local.json,
// .claude/settings.json and the personal settings.json that names it. Project- and local-scope
// installations count only in their own project.
func InheritedPlugins(personalConfig, profile string, projectDirs []string) ([]string, []string, error) {
	if samePath(personalConfig, profile) {
		return nil, nil, nil
	}
	personal, err := readInstalledPlugins(personalConfig)
	if err != nil || len(personal) == 0 {
		return nil, nil, err
	}
	own := map[string][]pluginInstall{}
	if profile != "" {
		if own, err = readInstalledPlugins(profile); err != nil {
			return nil, nil, err
		}
	}
	var dirs, names []string
	for _, name := range sortedKeys(personal) {
		if _, mine := own[name]; mine {
			continue
		}
		path := pickInstall(personal[name], projectDirs)
		if path == "" || !pluginEnabled(name, personalConfig, projectDirs) {
			continue
		}
		if fi, err := os.Stat(path); err != nil || !fi.IsDir() {
			continue
		}
		dirs = append(dirs, path)
		names = append(names, name)
	}
	return dirs, names, nil
}

// pickInstall returns the install path that applies here: a local- or
// project-scope installation for one of dirs first, then a user one.
func pickInstall(list []pluginInstall, dirs []string) string {
	rank := func(p pluginInstall) int {
		switch p.Scope {
		case "local":
			if matchesAny(p.ProjectPath, dirs) {
				return 3
			}
		case "project":
			if matchesAny(p.ProjectPath, dirs) {
				return 2
			}
		case "user", "":
			return 1
		}
		return 0
	}
	best, bestRank := "", 0
	for _, p := range list {
		if r := rank(p); r > bestRank && p.InstallPath != "" {
			best, bestRank = p.InstallPath, r
		}
	}
	return best
}

func pluginEnabled(name, personalConfig string, projectDirs []string) bool {
	var files []string
	for _, d := range projectDirs {
		if d != "" {
			files = append(files, filepath.Join(d, ".claude", "settings.local.json"), filepath.Join(d, ".claude", "settings.json"))
		}
	}
	files = append(files, filepath.Join(personalConfig, "settings.json"))
	for _, f := range files {
		if v, ok := enabledIn(f, name); ok {
			return v
		}
	}
	return false
}

// ---- Personal skills, commands and agents ------------------------------------

// syncPersonalPlugin mirrors the personal skills/, commands/ and agents/
// folders into dest as a plugin named PersonalPluginName and returns dest
// with the number of entries per folder. The copy is rebuilt only when the
// source files changed. With nothing to copy it removes dest and returns "".
// dest keeps its name, so it suits a copy that is imported once (agy); runs
// use syncPersonalPluginShared.
func syncPersonalPlugin(personalConfig, dest string) (string, map[string]int, error) {
	files, counts, err := scanPersonal(personalConfig)
	if err != nil {
		return "", nil, err
	}
	if len(files) == 0 {
		return "", nil, removeInherited(dest)
	}
	fp := fingerprint(files)
	if b, err := os.ReadFile(filepath.Join(dest, fingerprintFile)); err == nil && string(b) == fp {
		return dest, counts, nil
	}
	tmp, err := buildPersonalPlugin(filepath.Dir(dest), files, fp)
	if err != nil {
		return "", nil, err
	}
	defer os.RemoveAll(tmp)
	if err := removeInherited(dest); err != nil {
		return "", nil, err
	}
	if err := os.Rename(tmp, dest); err != nil {
		// Another run may have rebuilt the same copy meanwhile.
		if b, rerr := os.ReadFile(filepath.Join(dest, fingerprintFile)); rerr == nil && string(b) == fp {
			return dest, counts, nil
		}
		return "", nil, err
	}
	return dest, counts, nil
}

// syncPersonalPluginShared is syncPersonalPlugin for runs: the copy is
// base/personal-plugin-<fingerprint>, built once under a temporary name and
// renamed into place, never changed or removed while runs may use it. A
// run whose personal files changed gets a new copy; the old one stays for
// the runs still using it until pruneInherited finds it abandoned. With
// nothing to copy it returns "".
func syncPersonalPluginShared(personalConfig, base string) (string, map[string]int, error) {
	files, counts, err := scanPersonal(personalConfig)
	if err != nil || len(files) == 0 {
		return "", nil, err
	}
	fp := fingerprint(files)
	dest := filepath.Join(base, personalPluginDir+"-"+fp[:inheritedHashLen])
	if err := checkNoSymlink(dest); err != nil {
		return "", nil, err
	}
	fpFile := filepath.Join(dest, fingerprintFile)
	if b, err := os.ReadFile(fpFile); err == nil && string(b) == fp {
		touch(fpFile)
		return dest, counts, nil
	}
	tmp, err := buildPersonalPlugin(base, files, fp)
	if err != nil {
		return "", nil, err
	}
	defer os.RemoveAll(tmp)
	if err := os.Rename(tmp, dest); err != nil {
		// Another run built the same copy meanwhile. On Windows its rename
		// may still be in progress ("used by another process"), so give
		// it a moment to land before giving up.
		if waitForFingerprint(fpFile, fp, 2*time.Second) {
			touch(fpFile)
			return dest, counts, nil
		}
		return "", nil, err
	}
	return dest, counts, nil
}

// buildPersonalPlugin writes the plugin for files into a new temporary
// directory in parent and returns it.
func buildPersonalPlugin(parent string, files []personalFile, fp string) (string, error) {
	tmp, err := os.MkdirTemp(parent, ".personal-*")
	if err != nil {
		return "", err
	}
	fail := func(err error) (string, error) {
		_ = os.RemoveAll(tmp)
		return "", err
	}
	manifest, _ := json.MarshalIndent(map[string]string{
		"name":        PersonalPluginName,
		"version":     personalPluginVersion,
		"description": "Your personal Claude Code skills, commands and agents, passed on by ROrchestrator.",
	}, "", "  ")
	if err := writeFileIn(tmp, filepath.Join(".claude-plugin", "plugin.json"), append(manifest, '\n')); err != nil {
		return fail(err)
	}
	for _, f := range files {
		b, err := os.ReadFile(f.src)
		if err != nil {
			return fail(err)
		}
		if err := writeFileIn(tmp, f.rel, b); err != nil {
			return fail(err)
		}
	}
	if err := os.WriteFile(filepath.Join(tmp, fingerprintFile), []byte(fp), 0o600); err != nil {
		return fail(err)
	}
	return tmp, nil
}

type personalFile struct {
	src, rel string
	size     int64
	mod      int64
}

// scanPersonal lists the regular files below the personal folders,
// following symbolic links (personal skills are often links to a checkout)
// within depth, count and size limits. Hidden entries are skipped.
func scanPersonal(configDir string) ([]personalFile, map[string]int, error) {
	var files []personalFile
	counts := map[string]int{}
	var total int64
	var walk func(src, rel string, depth int) error
	walk = func(src, rel string, depth int) error {
		if depth > maxPersonalCopyDepth {
			return nil
		}
		entries, err := os.ReadDir(src)
		if err != nil {
			return err
		}
		for _, e := range entries {
			if strings.HasPrefix(e.Name(), ".") {
				continue
			}
			p := filepath.Join(src, e.Name())
			fi, err := os.Stat(p)
			if err != nil {
				continue // broken link
			}
			r := filepath.Join(rel, e.Name())
			switch {
			case fi.IsDir():
				if err := walk(p, r, depth+1); err != nil {
					return err
				}
			case fi.Mode().IsRegular():
				total += fi.Size()
				if len(files) >= maxPersonalCopyFiles || total > maxPersonalCopyBytes {
					return fmt.Errorf("more than %d files or %d MiB below %s", maxPersonalCopyFiles, maxPersonalCopyBytes>>20, configDir)
				}
				files = append(files, personalFile{src: p, rel: r, size: fi.Size(), mod: fi.ModTime().UnixNano()})
			}
		}
		return nil
	}
	for _, d := range personalDirs {
		src := filepath.Join(configDir, d)
		fi, err := os.Stat(src)
		if err != nil || !fi.IsDir() {
			continue
		}
		before := len(files)
		if err := walk(src, d, 0); err != nil {
			return nil, nil, err
		}
		if len(files) > before {
			entries, _ := os.ReadDir(src)
			for _, e := range entries {
				if !strings.HasPrefix(e.Name(), ".") {
					counts[d]++
				}
			}
		}
	}
	return files, counts, nil
}

func fingerprint(files []personalFile) string {
	var b strings.Builder
	for _, f := range files {
		fmt.Fprintf(&b, "%s\x00%s\x00%d\x00%d\n", filepath.ToSlash(f.rel), f.src, f.size, f.mod)
	}
	sum := sha256.Sum256([]byte(b.String()))
	return hex.EncodeToString(sum[:])
}

func writeFileIn(root, rel string, data []byte) error {
	p := filepath.Join(root, rel)
	if err := os.MkdirAll(filepath.Dir(p), 0o700); err != nil {
		return err
	}
	return os.WriteFile(p, data, 0o600)
}

// removeInherited deletes a directory ROrchestrator generated inside an
// ro-inherited folder (never a symbolic link's target).
func removeInherited(dir string) error {
	if filepath.Base(filepath.Dir(dir)) != InheritDirName {
		return fmt.Errorf("refusing to delete %s: not an inherited folder", dir)
	}
	if err := checkNoSymlink(dir); err != nil {
		return err
	}
	return os.RemoveAll(dir)
}

// ---- Helpers ------------------------------------------------------------------

func sortedKeys[V any](m map[string]V) []string {
	out := make([]string, 0, len(m))
	for k := range m {
		out = append(out, k)
	}
	sort.Strings(out)
	return out
}

func matchesAny(key string, dirs []string) bool {
	if key == "" {
		return false
	}
	k := normProjectPath(key)
	for _, d := range dirs {
		if d != "" && normProjectPath(d) == k {
			return true
		}
	}
	return false
}

// normProjectPath makes paths comparable: Claude Code may store Windows
// paths with either separator, and Windows paths ignore case.
func normProjectPath(p string) string {
	p = strings.ReplaceAll(filepath.Clean(p), `\`, "/")
	if len(p) > 1 {
		p = strings.TrimRight(p, "/")
	}
	if runtime.GOOS == "windows" {
		p = strings.ToLower(p)
	}
	return p
}

func samePath(a, b string) bool {
	if a == "" || b == "" {
		return false
	}
	aa, err1 := filepath.Abs(a)
	bb, err2 := filepath.Abs(b)
	return err1 == nil && err2 == nil && normProjectPath(aa) == normProjectPath(bb)
}

// waitForFingerprint reports whether fpFile holds fp, polling for up to
// wait while a concurrent run finishes moving the same copy into place.
func waitForFingerprint(fpFile, fp string, wait time.Duration) bool {
	return waitForContent(fpFile, []byte(fp), wait)
}

// waitForContent reports whether path holds want, polling for up to wait
// while a concurrent run finishes writing the same content-addressed file.
func waitForContent(path string, want []byte, wait time.Duration) bool {
	deadline := time.Now().Add(wait)
	for {
		if b, err := os.ReadFile(path); err == nil && bytes.Equal(b, want) {
			return true
		}
		if time.Now().After(deadline) {
			return false
		}
		time.Sleep(25 * time.Millisecond)
	}
}
