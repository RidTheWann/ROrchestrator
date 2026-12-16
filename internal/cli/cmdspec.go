package cli

import "strings"

// This file is the single description of the command-line grammar beyond
// the command names in commands(): subcommands, flags, which flags take a
// value, and known values. Shell completion scripts are generated from it
// (cmd_completion.go) and hoistGlobalFlags uses it to tell a flag from a
// value. TestCommandSpecMatchesFlagSets keeps it in step with the flag sets
// the commands actually define.

// flagSpec describes one flag (name without dashes).
type flagSpec struct {
	name   string
	value  bool     // takes a value (--name VALUE)
	values []string // known values, for completion
	help   string
}

// subSpec describes one subcommand.
type subSpec struct {
	name    string
	aliases []string
	flags   []flagSpec
	// args are known values of the first positional argument (completion).
	args []string
	// valueArg, when > 0, is the index of a required free-form positional
	// value (e.g. 1 for `config set <key> <value>`): a token that looks like a
	// global flag in that position is the value, not a flag.
	valueArg int
	// raw marks subcommands that take their arguments verbatim, without
	// parsing flags.
	raw bool
	// noFlagParse marks subcommands that do not parse a flag set; the spec
	// test cannot ask them for --help.
	noFlagParse bool
}

// cmdSpec describes the grammar of one command from commands().
type cmdSpec struct {
	flags []flagSpec
	subs  []subSpec
	// defaultSub is the subcommand run when the first argument is not one
	// (its flags apply).
	defaultSub string
	// args are known values of the first positional argument (completion).
	args []string
	// noFlagParse: see subSpec.
	noFlagParse bool
}

var (
	providerValues   = []string{"claude", "antigravity"}
	effortValues     = []string{"low", "medium", "high", "xhigh", "max"}
	routingValues    = []string{"manual", "auto", "model-auto", "effort-auto"}
	modeValues       = []string{"auto", "claude", "antigravity", "manual", "cross-review"}
	permissionValues = []string{"read-only", "manual", "auto", "bypass", "ultra"}
	colorValues      = []string{"auto", "always", "never"}
	shellValues      = []string{"bash", "zsh", "fish", "powershell"}
)

func boolFlag(name, help string) flagSpec { return flagSpec{name: name, help: help} }
func valueFlag(name, help string, values ...string) flagSpec {
	return flagSpec{name: name, value: true, values: values, help: help}
}

// globalFlagSpecs are the flags accepted before the command.
var globalFlagSpecs = []flagSpec{
	valueFlag("C", "Project directory"),
	valueFlag("project", "Project directory"),
	valueFlag("agent", "Force provider", providerValues...),
	valueFlag("account", "Registered account"),
	valueFlag("color", "Colour mode", colorValues...),
	boolFlag("json", "Machine-readable JSON output"),
	boolFlag("no-color", "Disable colours"),
	boolFlag("quiet", "Only print results and warnings"),
	boolFlag("q", "Only print results and warnings"),
	boolFlag("verbose", "Print more detail"),
	boolFlag("v", "Print more detail"),
	boolFlag("version", "Print version information"),
	boolFlag("V", "Print version information"),
	boolFlag("help", "Show help"),
	boolFlag("h", "Show help"),
}

var runFlagSpecs = []flagSpec{
	valueFlag("agent", "Provider", providerValues...),
	valueFlag("account", "Registered account"),
	valueFlag("model", "Model ID"),
	valueFlag("effort", "Thinking effort", effortValues...),
	valueFlag("routing", "Model routing", routingValues...),
	valueFlag("mode", "Routing mode", modeValues...),
	valueFlag("permission", "Permission mode", permissionValues...),
	valueFlag("session", "Resume session ID"),
	boolFlag("dry-run", "Show plan only"),
	boolFlag("show-prompt", "Print prompt"),
	boolFlag("no-verify", "Skip verification"),
	boolFlag("no-review", "Skip review"),
	boolFlag("continue", "Resume latest session"),
	boolFlag("new-session", "Force fresh session"),
	boolFlag("isolate", "Run in git worktree"),
	boolFlag("yes", "Confirm prompts"),
	boolFlag("browser", "Let Claude Code use Chrome"),
}

var jsonFlagSpec = boolFlag("json", "JSON output")

// commandSpecs maps every command name in commands() to its grammar.
var commandSpecs = map[string]cmdSpec{
	"interactive": {},
	"init":        {},
	"doctor":      {},
	"auth":        {subs: []subSpec{{name: "status", noFlagParse: true}}, defaultSub: "status"},
	"providers":   {flags: []flagSpec{boolFlag("adapters", "Show registered adapters")}},
	"accounts": {defaultSub: "list", subs: []subSpec{
		{name: "list", aliases: []string{"ls"}, flags: []flagSpec{jsonFlagSpec}},
		{name: "add", args: providerValues, flags: []flagSpec{
			valueFlag("id", "Account ID"), valueFlag("name", "Display name"),
			valueFlag("plan", "Plan label"), valueFlag("model", "Preferred model"),
			boolFlag("native", "Register the existing global login"),
			boolFlag("no-login", "Register only"), boolFlag("yes", "Accept defaults"),
		}},
		{name: "login", flags: []flagSpec{boolFlag("yes", "Do not ask")}},
		{name: "status", flags: []flagSpec{jsonFlagSpec}},
		{name: "use"},
		{name: "default"},
		{name: "enable"},
		{name: "disable"},
		{name: "rename", valueArg: 1},
		{name: "plan", valueArg: 1},
		{name: "model", valueArg: 1},
		{name: "remove", aliases: []string{"rm"}, flags: []flagSpec{
			boolFlag("delete-profile", "Also delete the profile directory"), boolFlag("yes", "Confirm"),
		}},
		{name: "doctor", flags: []flagSpec{jsonFlagSpec}},
		{name: "sync-agy", flags: []flagSpec{boolFlag("dry-run", "Change nothing"), boolFlag("yes", "Confirm")}},
	}},
	"quota": {flags: []flagSpec{
		boolFlag("all", "Include disabled accounts"), valueFlag("provider", "Provider", providerValues...),
		boolFlag("refresh", "Query CLIs now"), boolFlag("cached", "Cached values only"), jsonFlagSpec,
	}},
	"models": {flags: []flagSpec{
		valueFlag("provider", "Provider", providerValues...), boolFlag("refresh", "Discover now"),
		boolFlag("cached", "Cached list only"), boolFlag("capabilities", "Capability states"),
		valueFlag("details", "One model"), jsonFlagSpec,
	}},
	"run": {flags: runFlagSpecs},
	"compete": {flags: []flagSpec{
		valueFlag("apply", "Apply the winner", "best", "claude", "antigravity"),
		boolFlag("no-verify", "Skip verification"),
		valueFlag("isolation", "Isolation", "auto", "worktree", "copy"),
		boolFlag("copy", "Use folder copies"),
		boolFlag("yes", "Confirm a bypass permission policy"),
	}},
	"plan": {flags: []flagSpec{valueFlag("agent", "Provider", providerValues...), boolFlag("critique", "Critique with the other provider")}},
	"review": {flags: []flagSpec{
		valueFlag("mode", "Review mode", "cross-agent", "single"),
		valueFlag("agent", "Provider", providerValues...), valueFlag("base", "Git diff base"),
	}},
	"checkpoint": {defaultSub: "list", noFlagParse: true, subs: []subSpec{
		{name: "create", aliases: []string{"save"}, raw: true, noFlagParse: true},
		{name: "list", aliases: []string{"ls"}, noFlagParse: true},
		{name: "restore", noFlagParse: true},
	}},
	"rules": {},
	"stats": {flags: []flagSpec{
		boolFlag("savings", "Usage breakdown"), boolFlag("cache", "Cache intelligence"),
		boolFlag("accounts", "Per-account usage"), valueFlag("account", "One account"),
		valueFlag("provider", "One provider", providerValues...), boolFlag("quota", "Cached quota"),
		valueFlag("since", "Time window"), jsonFlagSpec,
	}},
	"cache": {noFlagParse: true, subs: []subSpec{
		{name: "stats", flags: []flagSpec{jsonFlagSpec}},
		{name: "inspect", flags: []flagSpec{
			valueFlag("artifact", "Artifact type", "file_analysis", "project_map", "retrieval", "output_filter", "config_meta"),
			valueFlag("limit", "Maximum entries"), jsonFlagSpec,
		}},
		{name: "prune", flags: []flagSpec{boolFlag("expired-only", "Expired entries only"), valueFlag("max-size-mb", "Size cap"), jsonFlagSpec}},
		{name: "verify", flags: []flagSpec{jsonFlagSpec}},
		{name: "clear", flags: []flagSpec{
			boolFlag("include-index", "Also remove the index"), boolFlag("yes", "Confirm"),
			boolFlag("reset-stats", "Reset statistics"), jsonFlagSpec,
		}},
	}},
	"context": {noFlagParse: true, subs: []subSpec{
		{name: "inspect", flags: []flagSpec{boolFlag("files", "List every indexed file")}},
		{name: "explain"},
	}},
	"config": {defaultSub: "show", noFlagParse: true, subs: []subSpec{
		{name: "show", noFlagParse: true},
		{name: "path", noFlagParse: true},
		{name: "get", noFlagParse: true},
		{name: "set", valueArg: 1, flags: []flagSpec{boolFlag("project", "Write the project config")}},
		{name: "trust", noFlagParse: true},
	}},
	"session":  sessionSpec,
	"sessions": sessionSpec,
	"memory": {defaultSub: "list", noFlagParse: true, subs: []subSpec{
		{name: "list", noFlagParse: true},
		{name: "add", flags: []flagSpec{boolFlag("decision", "Architecture decision"), valueFlag("source", "Source reference")}},
		{name: "remove", aliases: []string{"rm"}, noFlagParse: true},
	}},
	"update": {flags: []flagSpec{
		boolFlag("check", "Check without installing"), valueFlag("version", "Release tag"), jsonFlagSpec,
	}},
	"completion": {args: shellValues},
	"version":    {},
}

var sessionSpec = cmdSpec{defaultSub: "list", noFlagParse: true, subs: []subSpec{
	{name: "list", aliases: []string{"ls"}, flags: []flagSpec{
		boolFlag("all", "Include archived"), valueFlag("provider", "Provider", providerValues...), valueFlag("limit", "Maximum sessions"),
	}},
	{name: "current", noFlagParse: true},
	{name: "show", aliases: []string{"info"}, noFlagParse: true},
	{name: "resume", flags: []flagSpec{boolFlag("no-verify", "Skip verification"), boolFlag("yes", "Confirm")}},
	{name: "rename", raw: true, valueArg: 1, noFlagParse: true},
	{name: "note", aliases: []string{"decision"}, raw: true, valueArg: 1, noFlagParse: true},
	{name: "archive", flags: []flagSpec{boolFlag("undo", "Restore an archived session")}},
	{name: "export", flags: []flagSpec{valueFlag("output", "Output file"), boolFlag("force", "Overwrite")}},
	{name: "delete", aliases: []string{"rm"}, flags: []flagSpec{boolFlag("yes", "Delete without asking")}},
	{name: "transfer", flags: []flagSpec{
		valueFlag("to", "Target provider", providerValues...), valueFlag("account", "Target account"),
		valueFlag("reason", "Why the work moves"), boolFlag("no-verify", "Skip verification"), boolFlag("yes", "Confirm"),
	}},
	{name: "recover", noFlagParse: true},
}}

// sub returns the subcommand named name (or one of its aliases).
func (c cmdSpec) sub(name string) (subSpec, bool) {
	for _, s := range c.subs {
		if s.name == name {
			return s, true
		}
		for _, al := range s.aliases {
			if al == name {
				return s, true
			}
		}
	}
	return subSpec{}, false
}

// lookupFlag finds name in flags.
func lookupFlag(flags []flagSpec, name string) (flagSpec, bool) {
	for _, f := range flags {
		if f.name == name {
			return f, true
		}
	}
	return flagSpec{}, false
}

// flagName returns the flag name of a token like "-x", "--name" or
// "--name=value", and whether the token carries its value inline. ok is false
// for tokens that are not flags ("-", "--", positionals).
func flagName(tok string) (name string, inline bool, ok bool) {
	if len(tok) < 2 || tok[0] != '-' || tok == "--" {
		return "", false, false
	}
	name = strings.TrimPrefix(strings.TrimPrefix(tok, "-"), "-")
	if name == "" || name[0] == '-' || name[0] == '=' {
		return "", false, false
	}
	if i := strings.IndexByte(name, '='); i >= 0 {
		return name[:i], true, true
	}
	return name, false, true
}
