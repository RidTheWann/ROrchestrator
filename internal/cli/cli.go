// Package cli implements the `rorch` command-line interface.
package cli

import (
	"context"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strings"
	"sync/atomic"
	"syscall"

	"github.com/RidTheWann/ROrchestrator/internal/config"
	"github.com/RidTheWann/ROrchestrator/internal/gitx"
	"github.com/RidTheWann/ROrchestrator/internal/orchestrator"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/repl"
	"github.com/RidTheWann/ROrchestrator/internal/router"
	"github.com/RidTheWann/ROrchestrator/internal/ui"
	"github.com/RidTheWann/ROrchestrator/internal/version"
)

// Exit codes.
const (
	ExitOK                  = 0
	ExitError               = 1
	ExitUsage               = 2
	ExitProviderUnavailable = 3
	ExitVerificationFailed  = 4
	ExitProviderFailed      = 5
	ExitNeedsConfirmation   = 6
	ExitInterrupted         = 130
	// ExitTerminated is the exit code after SIGTERM (128+15).
	ExitTerminated = 143
)

// usageError marks invalid command-line usage.
type usageError struct{ msg string }

func (u usageError) Error() string { return u.msg }

func usagef(format string, a ...any) error { return usageError{fmt.Sprintf(format, a...)} }

// App holds per-invocation state.
type App struct {
	Stdout io.Writer
	Stderr io.Writer
	Stdin  *os.File
	// StdinReader, when non-nil, overrides Stdin for non-TTY interactive tests.
	StdinReader io.Reader
	// ROMode enables primary `RO` invocation semantics: no args launches
	// interactive mode, and unrecognized leading positional arguments are
	// treated as one-shot natural-language tasks.
	ROMode bool
	out    *ui.Printer
	errOut *ui.Printer
	// global flags
	project string
	jsonOut bool
	color   string
	quiet   bool
	verbose bool
	// account is the global --account selection (RO --account ID "task").
	account string
	// engines created by this invocation; their adapters are shut down
	// when Run returns.
	engines []*orchestrator.Engine
	// agent is the global --agent selection (RO --agent claude|antigravity "task").
	agent string
	// sigCode is the exit code of the first termination signal received
	// (ExitInterrupted or ExitTerminated), 0 when none.
	sigCode atomic.Int32
}

type command struct {
	name    string
	summary string
	run     func(a *App, ctx context.Context, args []string) error
}

func commands() []command {
	return []command{
		{"interactive", "Launch interactive terminal mode (default when running `RO`)", (*App).cmdInteractive},
		{"init", "Initialize ROrchestrator in the current project", (*App).cmdInit},
		{"doctor", "Check dependencies, provider CLIs, versions and configuration", (*App).cmdDoctor},
		{"auth", "Show native provider authentication status (auth status)", (*App).cmdAuth},
		{"providers", "List AI providers and detected capabilities", (*App).cmdProviders},
		{"accounts", "Manage provider accounts (add, login, status, use, remove, doctor, sync-agy)", (*App).cmdAccounts},
		{"quota", "Show plan quota and usage bars reported by the native CLIs", (*App).cmdQuota},
		{"models", "Show models, thinking-effort support and the model router mode", (*App).cmdModels},
		{"run", "Run a task with automatic routing", (*App).cmdRun},
		{"compete", "Run Claude Code vs Antigravity in parallel isolated worktrees or folder copies and score both", (*App).cmdCompete},
		{"plan", "Draft a read-only implementation plan (with optional --critique)", (*App).cmdPlan},
		{"review", "Review current project changes (read-only)", (*App).cmdReview},
		{"checkpoint", "Create, list, or restore named workspace checkpoints", (*App).cmdCheckpoint},
		{"rules", "Show unified project instruction files (RO.md/AGENTS.md/CLAUDE.md)", (*App).cmdRules},
		{"stats", "Show token usage and agent statistics", (*App).cmdStats},
		{"cache", "Inspect, verify, prune or clear the local artifact cache", (*App).cmdCache},
		{"context", "Inspect indexed context or explain file selection", (*App).cmdContext},
		{"config", "Show or change configuration", (*App).cmdConfig},
		{"session", "List, show, resume, transfer and manage sessions", (*App).cmdSession},
		{"sessions", "Alias for session", (*App).cmdSession},
		{"memory", "Manage project memory (decisions, notes)", (*App).cmdMemory},
		{"update", "Check for or install ROrchestrator updates", (*App).cmdUpdate},
		{"completion", "Generate shell completion script (bash|zsh|fish|powershell)", (*App).cmdCompletion},
		{"version", "Show version information", (*App).cmdVersion},
	}
}

// Main runs the legacy `rorch` CLI and returns the process exit code.
func Main(args []string) int {
	a := &App{Stdout: os.Stdout, Stderr: os.Stderr, Stdin: os.Stdin}
	return a.Run(args)
}

// MainRO runs the primary `RO` executable and returns the process exit code.
// With no arguments it starts interactive mode; with a natural-language task
// it runs a one-shot task; with any known subcommand it dispatches directly.
func MainRO(args []string) int {
	a := &App{Stdout: os.Stdout, Stderr: os.Stderr, Stdin: os.Stdin, ROMode: true}
	return a.Run(args)
}

// Run parses global flags and dispatches.
func (a *App) Run(args []string) int {
	defer a.closeEngines()
	cleanupStaleUpdateFiles()
	// Allow unambiguous global boolean flags (--json, --no-color, -q/--quiet)
	// anywhere before "--" so commands like `RO doctor --json` work naturally.
	args = a.hoistGlobalFlags(args)

	fs, noColor, showVersion, help := a.globalFlagSet()
	if err := fs.Parse(args); err != nil {
		fmt.Fprintln(a.Stderr, "error:", err)
		a.printUsage(a.Stderr)
		return ExitUsage
	}
	if *noColor {
		a.color = "never"
	}
	rest := fs.Args()

	// Initialize printers early so interactive mode and errors share styling.
	mode := a.color
	if mode == "" {
		mode = "auto"
	}
	a.out = ui.New(a.Stdout, mode)
	a.out.Quiet, a.out.Verbose = a.quiet, a.verbose
	a.errOut = ui.New(a.Stderr, mode)

	if *showVersion {
		err := a.cmdVersion(context.Background(), nil)
		a.out.Flush()
		return a.exitCode(context.Background(), err)
	}

	if *help || (len(rest) > 0 && rest[0] == "help") {
		if len(rest) > 1 {
			rest = []string{rest[1], "--help"}
		} else {
			a.printUsage(a.Stdout)
			return ExitOK
		}
	}

	if len(rest) == 0 {
		if a.ROMode {
			// Primary `RO` with no arguments launches interactive mode.
			ctx, stop := a.interactiveSignalContext()
			defer stop()
			err := a.cmdInteractive(ctx, nil)
			a.out.Flush()
			return a.exitCode(ctx, err)
		}
		a.printUsage(a.Stdout)
		return ExitOK
	}

	// Alias `repl` to `interactive`.
	if rest[0] == "repl" {
		rest[0] = "interactive"
	}

	var cmd *command
	for _, c := range commands() {
		if c.name == rest[0] {
			c := c
			cmd = &c
		}
	}
	if cmd == nil {
		if a.ROMode && !strings.HasPrefix(rest[0], "-") {
			// A lone word that is a command in other letter case (`RO Doctor`)
			// is a mistyped command, not a coding task: running it as a task
			// would spend the provider's quota on one word.
			if name := commandFold(rest); name != "" {
				_, _ = fmt.Fprintf(a.Stderr, "error: commands are lower case: did you mean `%s %s`?\n", a.binaryName(), name)
				_, _ = fmt.Fprintf(a.Stderr, "(to run %q as a coding task, add more words or use `%s run %q`)\n", rest[0], a.binaryName(), rest[0])
				return ExitUsage
			}
			// In `RO` mode, a non-subcommand positional argument is executed as
			// a one-shot natural-language coding task.
			ctx, stop := a.notifySignals(0, nil, os.Interrupt, syscall.SIGTERM)
			defer stop()
			err := a.cmdRun(ctx, rest)
			a.out.Flush()
			return a.exitCode(ctx, err)
		}
		fmt.Fprintf(a.Stderr, "error: unknown command %q\n", rest[0])
		if hint := suggestCommand(rest[0]); hint != "" {
			fmt.Fprintf(a.Stderr, "Did you mean %q?\n", hint)
		}
		fmt.Fprintln(a.Stderr)
		a.printUsage(a.Stderr)
		return ExitUsage
	}
	if h, ok := groupHelp[cmd.name]; ok && len(rest) > 1 && (rest[1] == "--help" || rest[1] == "-h" || rest[1] == "help") {
		fmt.Fprint(a.Stdout, h)
		return ExitOK
	}
	if cmd.name == "interactive" {
		// Interactive mode handles os.Interrupt internally per prompt/task.
		ctx, stop := a.interactiveSignalContext()
		defer stop()
		err := cmd.run(a, ctx, rest[1:])
		a.out.Flush()
		return a.exitCode(ctx, err)
	}
	// A second signal forces the exit if cancellation does not end the command.
	ctx, stop := a.notifySignals(0, nil, os.Interrupt, syscall.SIGTERM)
	defer stop()
	err := cmd.run(a, ctx, rest[1:])
	a.out.Flush()
	return a.exitCode(ctx, err)
}

// globalFlagSet returns the flag set of the global flags (before the
// command), bound to a's fields.
func (a *App) globalFlagSet() (fs *flag.FlagSet, noColor, showVersion, help *bool) {
	fs = flag.NewFlagSet(a.binaryName(), flag.ContinueOnError)
	fs.SetOutput(io.Discard)
	fs.StringVar(&a.project, "C", "", "")
	fs.StringVar(&a.project, "project", "", "")
	fs.BoolVar(&a.jsonOut, "json", a.jsonOut, "")
	fs.StringVar(&a.color, "color", a.color, "")
	noColor = fs.Bool("no-color", a.color == "never", "")
	fs.BoolVar(&a.quiet, "quiet", a.quiet, "")
	fs.BoolVar(&a.quiet, "q", a.quiet, "")
	fs.StringVar(&a.account, "account", "", "")
	fs.StringVar(&a.agent, "agent", "", "")
	fs.BoolVar(&a.verbose, "verbose", false, "")
	fs.BoolVar(&a.verbose, "v", false, "")
	showVersion = fs.Bool("version", false, "")
	fs.BoolVar(showVersion, "V", false, "")
	help = fs.Bool("help", false, "")
	fs.BoolVar(help, "h", false, "")
	return fs, noColor, showVersion, help
}

func (a *App) binaryName() string {
	if a.ROMode {
		return version.PrimaryBinary
	}
	return version.Binary
}

func (a *App) cmdInteractive(ctx context.Context, args []string) error {
	fs := a.newFlags("interactive", "interactive")
	if _, err := parse(fs, args); err != nil {
		return err
	}
	root, cfg, err := a.load(ctx)
	if err != nil {
		return err
	}
	var in io.Reader = a.Stdin
	if a.StdinReader != nil {
		in = a.StdinReader
	}
	if a.agent != "" && a.agent != "claude" && a.agent != "antigravity" {
		return usagef("--agent must be claude or antigravity")
	}
	r := repl.New(ctx, repl.Options{
		Root:            root,
		Cfg:             cfg.Config,
		Stdin:           in,
		Stdout:          a.Stdout,
		Stderr:          a.Stderr,
		ColorMode:       a.color,
		Quiet:           a.quiet,
		Verbose:         a.verbose,
		InitialProvider: a.agent,
		DoctorFunc: func(dctx context.Context) error {
			// Close the engine doctor creates now: a REPL session can run
			// /doctor many times and must not keep one engine per run.
			n := len(a.engines)
			defer a.closeEnginesFrom(n)
			return a.cmdDoctor(dctx, nil)
		},
		UpdateCheckFunc: func(uctx context.Context) error {
			return a.cmdUpdate(uctx, []string{"--check"})
		},
	})
	return r.Run(ctx)
}

func (a *App) exitCode(ctx context.Context, err error) int {
	if err == nil {
		return ExitOK
	}
	if errors.Is(err, flag.ErrHelp) {
		return ExitOK
	}
	var ue usageError
	code := ExitError
	switch {
	case ctx.Err() != nil:
		code = ExitInterrupted
		if c := int(a.sigCode.Load()); c != 0 {
			code = c
		}
	case errors.As(err, &ue):
		code = ExitUsage
	case errors.Is(err, router.ErrNoProvider), errors.Is(err, provider.ErrNotInstalled), errors.Is(err, provider.ErrAuth):
		code = ExitProviderUnavailable
	case errors.Is(err, orchestrator.ErrVerificationFailed):
		code = ExitVerificationFailed
	case errors.Is(err, orchestrator.ErrNeedsConfirmation):
		code = ExitNeedsConfirmation
	case errors.Is(err, provider.ErrExecution), errors.Is(err, provider.ErrCrashed), errors.Is(err, provider.ErrUnavailable), errors.Is(err, provider.ErrUnsupported):
		code = ExitProviderFailed
	}
	if code == ExitTerminated {
		a.errOut.Error("terminated")
	} else if code == ExitInterrupted {
		a.errOut.Error("interrupted")
	} else if !errors.Is(err, errReported) {
		a.errOut.Error(err.Error())
		if errors.Is(err, provider.ErrAuth) {
			fmt.Fprintln(a.Stderr, "hint: sign in with the provider's own CLI (`claude` / `agy login`), then run `RO auth status`.")
		}
		if code == ExitUsage {
			fmt.Fprintf(a.Stderr, "run `%s help` for usage\n", a.binaryName())
		}
	}
	return code
}

// errReported marks errors whose details were already printed.
var errReported = errors.New("reported")

func (a *App) printUsage(w io.Writer) {
	bin := a.binaryName()
	fmt.Fprintf(w, "%s — local-first AI coding assistant for Claude Code and Antigravity\n\n", version.Name)
	if a.ROMode {
		fmt.Fprintf(w, "Usage:\n  RO                                   Launch interactive terminal mode\n  RO \"<task>\" [options]                Run a one-shot natural-language task\n  RO [global flags] <command> [args]   Run a subcommand\n\nCommands:\n")
	} else {
		fmt.Fprintf(w, "Usage:\n  %s [global flags] <command> [arguments]\n\nCommands:\n", bin)
	}
	for _, c := range commands() {
		fmt.Fprintf(w, "  %-12s %s\n", c.name, c.summary)
	}
	fmt.Fprintf(w, `
Global flags:
  -C, --project DIR   Project directory (default: git root of the current directory)
  --agent NAME        Force provider: claude | antigravity (overrides automatic routing)
  --account ID        Run with a specific registered account (see '%[1]s accounts')
  --json              Machine-readable JSON output where supported
  --no-color          Disable colours (also honours NO_COLOR)
  -q, --quiet         Only print results and warnings
  -v, --verbose       Print more detail
  -V, --version       Print version information and exit

Examples:
  RO
  RO "fix the failing login test"
  RO --agent claude "add pagination to the users endpoint"
  RO --agent antigravity "explain how the cache works"
  RO doctor --json
  RO --account claude-max-2 "refactor the auth module"
  RO accounts add claude
  RO quota --all
  RO models --provider antigravity
  RO run --effort high "investigate the flaky upload test"
  RO stats --cache
  RO update --check
  RO completion bash
  rorch run "add pagination to the users endpoint" --agent claude
  rorch review --mode cross-agent

Run '%[1]s <command> --help' for command options.
`, bin)
}

// hoistGlobalFlags extracts unambiguous global boolean flags (--json, --no-color,
// -q, --quiet) wherever they appear before "--" so standard patterns like
// `RO doctor --json` work uniformly across every subcommand.
//
// Only tokens in flag positions are hoisted (commandSpecs says which flags
// take a value and which positional arguments are free-form values):
//   - the value of a flag that takes one is never hoisted
//     (`RO memory add --source --json "text"`);
//   - a required free-form value that looks like a global flag stays the
//     value (`RO config set key --json` sets key to "--json"; it is passed
//     after "--" so the subcommand does not parse it as a flag).
func (a *App) hoistGlobalFlags(args []string) []string {
	hoist := func(tok string) bool {
		switch tok {
		case "--json":
			a.jsonOut = true
		case "--no-color":
			a.color = "never"
		case "-q", "--quiet":
			a.quiet = true
		default:
			return false
		}
		return true
	}
	hoistable := func(tok string) bool {
		switch tok {
		case "--json", "--no-color", "-q", "--quiet":
			return true
		}
		return false
	}

	out := make([]string, 0, len(args)+1)
	i := 0
	// Global flags before the command.
	for ; i < len(args); i++ {
		tok := args[i]
		if tok == "--" {
			return append(out, args[i:]...)
		}
		name, inline, isFlag := flagName(tok)
		if !isFlag {
			break
		}
		if hoist(tok) {
			continue
		}
		out = append(out, tok)
		if f, ok := lookupFlag(globalFlagSpecs, name); ok && f.value && !inline && i+1 < len(args) {
			i++
			out = append(out, args[i])
		}
	}
	if i >= len(args) {
		return out
	}

	// The command (in RO mode an unknown first word starts a task: `run`).
	cmdName := args[i]
	if cmdName == "repl" {
		cmdName = "interactive"
	}
	spec, known := commandSpecs[cmdName]
	if !known && a.ROMode {
		spec = commandSpecs["run"]
	}
	out = append(out, args[i])
	i++

	flags := spec.flags
	if d, ok := spec.sub(spec.defaultSub); ok && spec.defaultSub != "" {
		flags = append(append([]flagSpec{}, flags...), d.flags...)
	}
	subPending := len(spec.subs) > 0
	valueArg, raw := 0, false
	pos := 0
	forced := false // a free-form value was moved after "--"
	var tail []string
	for ; i < len(args); i++ {
		tok := args[i]
		if tok == "--" {
			if forced {
				tail = append(tail, args[i+1:]...)
			} else {
				out = append(out, args[i:]...)
			}
			break
		}
		name, inline, isFlag := flagName(tok)
		if isFlag && raw {
			// Verbatim arguments: only the required value slot is protected.
			if pos == valueArg && hoistable(tok) {
				out = append(out, tok)
				pos++
				continue
			}
			if !hoist(tok) {
				out = append(out, tok)
				pos++
			}
			continue
		}
		if isFlag {
			if valueArg > 0 && pos == valueArg && !forced && hoistable(tok) {
				forced = true
				tail = append(tail, tok)
				pos++
				continue
			}
			if hoist(tok) {
				continue
			}
			out = append(out, tok)
			if f, ok := lookupFlag(flags, name); ok && f.value && !inline && i+1 < len(args) {
				i++
				out = append(out, args[i])
			}
			continue
		}
		if subPending {
			subPending = false
			if s, ok := spec.sub(tok); ok {
				flags, valueArg, raw = s.flags, s.valueArg, s.raw
				out = append(out, tok)
				continue
			}
		}
		if forced {
			tail = append(tail, tok)
		} else {
			out = append(out, tok)
		}
		pos++
	}
	if forced {
		out = append(out, "--")
		out = append(out, tail...)
	}
	return out
}

// suggestCommand returns the closest known command name within edit distance 2,
// or "" if none is close.
func suggestCommand(unknown string) string {
	u := strings.ToLower(strings.TrimSpace(unknown))
	if len(u) < 2 {
		return ""
	}
	best, bestDist := "", 3
	for _, c := range commands() {
		d := levenshtein(u, c.name)
		if d < bestDist {
			best, bestDist = c.name, d
		}
	}
	if bestDist <= 2 {
		return best
	}
	return ""
}

func levenshtein(a, b string) int {
	ra, rb := []rune(a), []rune(b)
	if len(ra) == 0 {
		return len(rb)
	}
	if len(rb) == 0 {
		return len(ra)
	}
	prev := make([]int, len(rb)+1)
	curr := make([]int, len(rb)+1)
	for j := range prev {
		prev[j] = j
	}
	for i := 1; i <= len(ra); i++ {
		curr[0] = i
		for j := 1; j <= len(rb); j++ {
			cost := 1
			if ra[i-1] == rb[j-1] {
				cost = 0
			}
			del := prev[j] + 1
			ins := curr[j-1] + 1
			sub := prev[j-1] + cost
			m := del
			if ins < m {
				m = ins
			}
			if sub < m {
				m = sub
			}
			curr[j] = m
		}
		prev, curr = curr, prev
	}
	return prev[len(rb)]
}

// newFlags creates a command flag set with consistent help output.
func (a *App) newFlags(name, usage string) *flag.FlagSet {
	fs := flag.NewFlagSet(name, flag.ContinueOnError)
	if onNewFlags != nil {
		onNewFlags(fs)
	}
	fs.SetOutput(a.Stdout)
	fs.Usage = func() {
		fmt.Fprintf(a.Stdout, "Usage: %s %s\n", a.binaryName(), usage)
		printFlags(a.Stdout, fs)
	}
	return fs
}

// onNewFlags, when set (tests only), sees every command flag set created.
var onNewFlags func(*flag.FlagSet)

// printFlags lists a flag set GNU-style (--name), which is how the CLI
// documents flags; Go's flag package accepts both -name and --name.
func printFlags(w io.Writer, fs *flag.FlagSet) {
	first := true
	fs.VisitAll(func(f *flag.Flag) {
		if first {
			fmt.Fprint(w, "\nOptions:\n")
			first = false
		}
		name, help := flag.UnquoteUsage(f)
		left := "--" + f.Name
		if name != "" {
			left += " " + name
		}
		fmt.Fprintf(w, "  %-22s %s\n", left, help)
	})
}

// groupHelp documents commands that take a subcommand.
var groupHelp = map[string]string{
	"accounts": `Usage:
  RO accounts [list] [--json]                 Registered accounts, defaults and last known auth state
  RO accounts add claude [<id>] [options]     Register a Claude account with its own profile and sign in
        --plan LABEL --name NAME --model M      (plan labels are informational, never verified)
        --native                                Register Claude Code's existing global login instead
        --no-login                              Register only; sign in later
  RO accounts add antigravity [<id>]          Register the Antigravity CLI's own login
  RO accounts login <id>                      Launch the provider's official sign-in for an account
  RO accounts status [<id>] [--json]          Verify authentication now with the native CLIs
  RO accounts use <id>                        Use this account for new conversations of its provider
  RO accounts default <id>                    Make it the provider's default account
  RO accounts enable|disable <id>
  RO accounts rename <id> <name> | plan <id> <label> | model <id> <model|->
  RO accounts remove <id> [--delete-profile] [--yes]
                                              Unregister; --delete-profile also deletes the profile
                                              directory and the sign-in stored in it
  RO accounts doctor [--json]                 Diagnose profiles, permissions and CLI support
  RO accounts sync-agy [--dry-run] [--yes]    Add your personal Claude Code MCP servers, plugins and
                                              skills that agy lacks to agy's own configuration

Accounts are stored in the user configuration directory, never in a project.
ROrchestrator stores no credentials: each Claude account signs in with Claude
Code's own login inside a private CLAUDE_CONFIG_DIR. Antigravity supports a
single native account: its one profile is named "default", you sign in and
out yourself with ` + "`agy login` / `agy logout`" + `, and ROrchestrator never switches it.
Conversations always continue on the account that started them.
`,
	"quota": `Usage: RO quota [--all] [--provider claude|antigravity] [--refresh|--cached] [--json]

Shows plan quota as reported by the native CLIs:
  Antigravity  ` + "`agy usage --json`" + ` (agy 1.5.22+, not with Gemini API key sign-in), per quota group
  Claude Code  rate-limit events Claude Code emits during runs (five-hour and weekly
               windows, when reported); otherwise N/A with a link to
               https://claude.ai/settings/usage
Values that were not reported are shown as N/A, never as zero.
`,
	"models": `Usage: RO models [--provider ID] [--refresh|--cached] [--capabilities] [--details MODEL] [--json]

Shows what each provider CLI supports for model and thinking-effort selection:
  Antigravity  models listed by ` + "`agy models`" + ` for the signed-in account (cached,
               with the time of the last check; models that disappear are flagged)
  Claude Code  no model list command: --model takes an alias or full name and
               Claude Code validates it; models named in its help (unverified)
               and models that completed local runs are shown
Effort levels come from each CLI's documented --effort flag. ROrchestrator never
invents models; an unrecognized model list output is reported, not guessed.

  --capabilities   capability columns: reasoning, coding, tool calling, streaming,
                   vision (+ supported, - unsupported, ? unknown)
  --details MODEL  everything known about one model, and what is unknown
Capabilities are only what the CLIs report; unknown stays unknown.

Routing: RO run --model ID --effort LEVEL --routing manual|auto|model-auto|effort-auto
`,
	"auth": `Usage: rorch auth status

Shows whether each provider CLI reports itself as signed in, using the CLI's
own status command. ROrchestrator never reads or stores credentials; sign in
with "claude" (Claude Code) or "agy login" (Antigravity).
Exit code 3 when no enabled provider is signed in.
`,
	"context": `Usage:
  rorch context inspect            Index statistics, languages and project map
  rorch context explain "<task>"   Which files would be sent for a task, and why
`,
	"session": `Usage:
  RO sessions [list] [--all] [--provider ID]  List sessions (newest first; --all includes archived)
  RO sessions current                         Show the latest session of this project
  RO sessions show <id>                       Show a session's metadata, decisions and turns
  RO sessions resume <id> ["task"]            Continue a session with a new task
  RO sessions rename <id> <title>             Give a session a title
  RO sessions note <id> "<decision>"          Record a decision or constraint on the session
  RO sessions archive [--undo] <id>           Hide a session (kept; never resumed automatically)
  RO sessions export <id> [--output FILE]     Write the session record as JSON (local only)
  RO sessions delete <id> --yes               Delete a session record (explicit; irreversible)
  RO sessions transfer <id> --to <provider> [--account ID] ["task"]
                                              Continue the work on another provider (or account)
                                              with a context package; native sessions never move
  RO sessions recover                         Mark executions that never finished as interrupted
"session" and "sessions" are the same command.
`,
	"config": `Usage:
  rorch config show                      Effective merged configuration
  rorch config path                      User and project config file paths
  rorch config get <section.key>         Print one value
  rorch config set [--project] <section.key> <value>
                                         Validate and write a value (user config by default)
  rorch config trust                     Trust this project's .rorch/config.toml
                                         (needed for permissions, quality commands,
                                         security and provider path/args keys)
`,
	"memory": `Usage:
  rorch memory list
  rorch memory add [--decision] [--source <ref>] "<text>"
  rorch memory remove <id>
`,
	"cache": `Usage:
  rorch cache stats [--json]                                  Local cache storage and hit/miss statistics
  rorch cache inspect [--artifact TYPE] [--limit N] [--json]  Inspect entry metadata (no payload contents)
  rorch cache prune [--expired-only] [--max-size-mb N]        Prune expired, corrupt, or LRU entries
  rorch cache verify [--json]                                 Check every entry's structure and SHA-256; remove corrupt ones
  rorch cache clear [--include-index] [--yes] [--json]        Clear local cache (preserves index by default)
`,
}

// parse parses flags allowing them before or after positional arguments.
func parse(fs *flag.FlagSet, args []string) ([]string, error) {
	var pos []string
	for {
		if err := fs.Parse(args); err != nil {
			if errors.Is(err, flag.ErrHelp) {
				return nil, err
			}
			return nil, usageError{err.Error()}
		}
		args = fs.Args()
		if len(args) == 0 {
			return pos, nil
		}
		if args[0] == "--" {
			return append(pos, args[1:]...), nil
		}
		pos = append(pos, args[0])
		args = args[1:]
	}
}

// projectRoot resolves the project: --project, else the git root of the
// working directory, else the working directory.
func (a *App) projectRoot(ctx context.Context) (string, error) {
	dir := a.project
	if dir == "" {
		wd, err := os.Getwd()
		if err != nil {
			return "", err
		}
		dir = wd
	}
	abs, err := filepath.Abs(dir)
	if err != nil {
		return "", err
	}
	if st, err := os.Stat(abs); err != nil || !st.IsDir() {
		return "", fmt.Errorf("project directory %s does not exist", abs)
	}
	if g, err := gitx.Open(ctx, abs); err == nil {
		return g.Root, nil
	}
	return abs, nil
}

// load resolves the project and configuration.
func (a *App) load(ctx context.Context) (string, *config.Loaded, error) {
	root, err := a.projectRoot(ctx)
	if err != nil {
		return "", nil, err
	}
	cfg, err := config.Load(root)
	if err != nil {
		return root, nil, err
	}
	if a.color == "" && cfg.General.Color != "auto" {
		a.out = ui.New(a.Stdout, cfg.General.Color)
		a.out.Quiet, a.out.Verbose = a.quiet, a.verbose
	}
	if cfg.General.LogLevel == "debug" {
		a.out.Verbose = true
	}
	if !a.jsonOut {
		for _, w := range cfg.Warnings {
			a.out.Warn(w)
		}
	}
	if d, err := config.UserStateDir(); err == nil {
		provider.CacheDir = filepath.Join(d, "cache")
	}
	return root, cfg, nil
}

func (a *App) engine(ctx context.Context, root string, cfg *config.Loaded) *orchestrator.Engine {
	var rep orchestrator.Reporter = a.out
	if a.jsonOut {
		rep = orchestrator.NopReporter{}
	}
	return a.newEngine(ctx, root, cfg.Config, rep)
}

// newEngine creates an engine whose adapters are shut down when Run
// returns.
func (a *App) newEngine(ctx context.Context, root string, cfg *config.Config, rep orchestrator.Reporter) *orchestrator.Engine {
	e := orchestrator.New(ctx, root, cfg, rep)
	a.engines = append(a.engines, e)
	return e
}

func (a *App) closeEngines() { a.closeEnginesFrom(0) }

// closeEnginesFrom shuts down the engines created since len(a.engines) was n.
func (a *App) closeEnginesFrom(n int) {
	if n < 0 || n > len(a.engines) {
		n = len(a.engines)
	}
	for _, e := range a.engines[n:] {
		if err := e.Close(); err != nil && a.errOut != nil {
			a.errOut.Warn("adapter shutdown: " + err.Error())
		}
	}
	for i := n; i < len(a.engines); i++ {
		a.engines[i] = nil
	}
	a.engines = a.engines[:n]
	if n == 0 {
		a.engines = nil
	}
}

func (a *App) printJSON(v any) error {
	enc := json.NewEncoder(a.Stdout)
	enc.SetIndent("", "  ")
	return enc.Encode(v)
}

func yesNo(b bool) string {
	if b {
		return "yes"
	}
	return "no"
}

// shortID abbreviates s to 13 characters (runes, so a multi-byte character
// is never cut in half).
func shortID(s string) string {
	if r := []rune(s); len(r) > 13 {
		return string(r[:13]) + "…"
	}
	return s
}

func confirmInteractive(a *App, prompt string) bool {
	if !ui.IsTerminal(a.Stdin) || !ui.IsTerminal(a.Stdout) {
		return false
	}
	fmt.Fprintf(a.Stdout, "%s Type 'yes' to continue: ", prompt)
	var resp string
	_, _ = fmt.Fscanln(a.Stdin, &resp)
	return strings.TrimSpace(strings.ToLower(resp)) == "yes"
}

// commandFold returns the command that args[0] names in another letter case,
// when it is a single word followed by nothing but flags; otherwise "".
func commandFold(args []string) string {
	if len(args) == 0 || strings.ContainsAny(args[0], " \t\r\n") {
		return ""
	}
	for _, a := range args[1:] {
		if !strings.HasPrefix(a, "-") {
			return ""
		}
	}
	name := strings.ToLower(args[0])
	if name == args[0] {
		return ""
	}
	if name == "repl" || name == "help" {
		return name
	}
	for _, c := range commands() {
		if c.name == name {
			return c.name
		}
	}
	return ""
}
