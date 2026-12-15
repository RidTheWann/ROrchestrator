package account

import (
	"encoding/json"
	"fmt"
	"path/filepath"
	"sort"
	"strings"
)

// The Antigravity CLI (`agy`) has no per-session flag for extra MCP servers
// or plugins, so the personal Claude Code setup cannot be handed to it for
// one run the way it is for isolated Claude accounts. Instead `RO accounts
// sync-agy` adds what agy lacks, once, with agy's own documented commands:
//
//	agy mcp add [--env K=V]... [--header "K: V"]... [--type http] <name> <commandOrUrl> [args...]
//	agy plugin import claude          (import plugins from Claude Code)
//	agy plugin import <directory>     (the personal skills, commands and agents)
//
// What agy already has (same name) is never changed.

// AgyStep is one change `RO accounts sync-agy` can make to agy.
type AgyStep struct {
	// Kind is "mcp", "plugins" or "skills".
	Kind string `json:"kind"`
	// Name is the MCP server or plugin the step is about.
	Name string `json:"name"`
	// Args are agy's arguments; they can hold secrets (environment values,
	// headers), so they are never printed or serialized: use Display.
	Args []string `json:"-"`
	// Display is the command with environment and header values hidden.
	Display string `json:"command,omitempty"`
	// Skip, when set, is why the step is not run.
	Skip string `json:"skip,omitempty"`
}

// AgyState is what agy reported having before a sync.
type AgyState struct {
	MCPServers []string
	Plugins    []string
}

// ParseAgyMCPList returns the server names in `agy mcp list` output: the
// first column of the rows below the NAME header.
func ParseAgyMCPList(out string) []string {
	var names []string
	header := false
	for _, line := range strings.Split(strings.ReplaceAll(out, "\r\n", "\n"), "\n") {
		fields := strings.Fields(line)
		if len(fields) == 0 {
			continue
		}
		if !header {
			header = strings.EqualFold(fields[0], "NAME")
			continue
		}
		names = append(names, fields[0])
	}
	return names
}

// ParseAgyPluginList returns the plugin names in `agy plugin list --json`
// output (a JSON array of plugins with a "name", or of names).
func ParseAgyPluginList(out []byte) ([]string, error) {
	var raw []json.RawMessage
	if err := json.Unmarshal(out, &raw); err != nil {
		return nil, fmt.Errorf("unexpected `agy plugin list --json` output: %w", err)
	}
	var names []string
	for _, r := range raw {
		var obj struct {
			Name string `json:"name"`
		}
		var s string
		switch {
		case json.Unmarshal(r, &obj) == nil && obj.Name != "":
			names = append(names, obj.Name)
		case json.Unmarshal(r, &s) == nil && s != "":
			names = append(names, s)
		}
	}
	return names, nil
}

// claudeMCPServer is a Claude Code MCP server definition.
type claudeMCPServer struct {
	Type    string            `json:"type"`
	Command string            `json:"command"`
	Args    []string          `json:"args"`
	Env     map[string]string `json:"env"`
	URL     string            `json:"url"`
	Headers map[string]string `json:"headers"`
}

// AgyMCPAddArgs converts a Claude Code MCP server definition into
// `agy mcp add` arguments (flags before the name, as agy requires) and the
// same command with environment and header values hidden. agy supports
// stdio and http servers only.
func AgyMCPAddArgs(name string, def json.RawMessage) (args []string, display string, err error) {
	var s claudeMCPServer
	if err := json.Unmarshal(def, &s); err != nil {
		return nil, "", fmt.Errorf("unreadable definition: %w", err)
	}
	if strings.HasPrefix(name, "-") || strings.ContainsAny(name, " \t") {
		return nil, "", fmt.Errorf("name %q cannot be passed to agy", name)
	}
	typ := strings.ToLower(s.Type)
	if typ == "" {
		if s.URL != "" {
			typ = "http"
		} else {
			typ = "stdio"
		}
	}
	args = []string{"mcp", "add"}
	shown := []string{"agy", "mcp", "add"}
	switch typ {
	case "stdio":
		if s.Command == "" {
			return nil, "", fmt.Errorf("stdio server without a command")
		}
		for _, k := range sortedKeys(s.Env) {
			args = append(args, "--env", k+"="+s.Env[k])
			shown = append(shown, "--env", k+"=***")
		}
		args = append(args, name, "--", s.Command)
		args = append(args, s.Args...)
		shown = append(shown, name, "--", s.Command)
		shown = append(shown, s.Args...)
	case "http":
		if s.URL == "" {
			return nil, "", fmt.Errorf("http server without a url")
		}
		args = append(args, "--type", "http")
		shown = append(shown, "--type", "http")
		for _, k := range sortedKeys(s.Headers) {
			args = append(args, "--header", k+": "+s.Headers[k])
			shown = append(shown, "--header", k+": ***")
		}
		args = append(args, name, s.URL)
		shown = append(shown, name, s.URL)
	default:
		return nil, "", fmt.Errorf("agy supports only stdio and http MCP servers, not %s", typ)
	}
	for i := 3; i < len(shown); i++ {
		shown[i] = quoteArg(shown[i])
	}
	return args, strings.Join(shown, " "), nil
}

func quoteArg(s string) string {
	if s == "" || strings.ContainsAny(s, " \t\"") {
		return fmt.Sprintf("%q", s)
	}
	return s
}

// PlanAgySync returns the steps that give agy the personal Claude Code
// setup it lacks: MCP servers (user scope, and local scope of projectDirs)
// and enabled plugins, plus the personal skills, commands and agents when
// personalPlugin (a directory prepared by PreparePersonalPlugin) is set.
// counts are the personal plugin's entries per folder. Names agy already
// has are skipped, compared without case and, for plugins, without the
// @marketplace suffix.
func PlanAgySync(personal PersonalClaude, projectDirs []string, agy AgyState, personalPlugin string, counts map[string]int) ([]AgyStep, error) {
	var steps []AgyStep
	has := func(list []string, name string) bool {
		base, _, _ := strings.Cut(name, "@")
		for _, n := range list {
			nb, _, _ := strings.Cut(n, "@")
			if strings.EqualFold(nb, base) {
				return true
			}
		}
		return false
	}
	var st claudeState
	if err := readJSONFile(personal.StateFile, &st); err != nil {
		return nil, err
	}
	servers := st.servers(projectDirs)
	for _, name := range sortedKeys(servers) {
		step := AgyStep{Kind: "mcp", Name: name}
		if has(agy.MCPServers, name) {
			step.Skip = "agy already has it"
		} else if args, shown, err := AgyMCPAddArgs(name, servers[name]); err != nil {
			step.Skip = err.Error()
		} else {
			step.Args, step.Display = args, shown
		}
		steps = append(steps, step)
	}
	_, plugins, err := InheritedPlugins(personal.ConfigDir, "", projectDirs)
	if err != nil {
		return nil, err
	}
	var missing []string
	for _, p := range plugins {
		if !has(agy.Plugins, p) {
			missing = append(missing, p)
		}
	}
	switch {
	case len(missing) > 0:
		steps = append(steps, AgyStep{Kind: "plugins", Name: strings.Join(missing, ", "),
			Args: []string{"plugin", "import", "claude"}, Display: "agy plugin import claude"})
	case len(plugins) > 0:
		steps = append(steps, AgyStep{Kind: "plugins", Name: strings.Join(plugins, ", "), Skip: "agy already has them"})
	}
	if personalPlugin != "" {
		var parts []string
		for _, d := range personalDirs {
			if counts[d] > 0 {
				parts = append(parts, fmt.Sprintf("%d %s", counts[d], d))
			}
		}
		step := AgyStep{Kind: "skills", Name: PersonalPluginName + " (" + strings.Join(parts, ", ") + ")"}
		if has(agy.Plugins, PersonalPluginName) {
			step.Skip = "agy already has plugin " + PersonalPluginName
		} else {
			step.Args = []string{"plugin", "import", personalPlugin}
			step.Display = "agy plugin import " + quoteArg(personalPlugin)
		}
		steps = append(steps, step)
	}
	sort.SliceStable(steps, func(i, j int) bool { return kindOrder(steps[i].Kind) < kindOrder(steps[j].Kind) })
	return steps, nil
}

func kindOrder(k string) int {
	switch k {
	case "mcp":
		return 0
	case "plugins":
		return 1
	}
	return 2
}

// PreparePersonalPlugin mirrors the personal skills, commands and agents into
// a plugin directory kept for providerName (outside any profile, because agy
// may keep using it after importing). It returns "" when there is nothing to
// copy.
func (r *Registry) PreparePersonalPlugin(personal PersonalClaude, providerName string) (string, map[string]int, error) {
	if !ValidProvider(providerName) {
		return "", nil, fmt.Errorf("unknown provider %q", providerName)
	}
	base := filepath.Join(r.dir, providerName, InheritDirName)
	for _, d := range []string{r.dir, filepath.Join(r.dir, providerName), base} {
		if err := ensurePrivateDir(d); err != nil {
			return "", nil, err
		}
	}
	return syncPersonalPlugin(personal.ConfigDir, filepath.Join(base, personalPluginDir))
}
