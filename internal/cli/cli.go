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
	"os/signal"
	"path/filepath"
	"sort"
	"strings"
	"syscall"

	"github.com/RidTheWann/ROrchestrator/internal/config"
	"github.com/RidTheWann/ROrchestrator/internal/gitx"
	"github.com/RidTheWann/ROrchestrator/internal/orchestrator"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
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
	out    *ui.Printer
	errOut *ui.Printer
	// global flags
	project string
	jsonOut bool
	color   string
	quiet   bool
	verbose bool
}

type command struct {
	name    string
	summary string
	run     func(a *App, ctx context.Context, args []string) error
}

func commands() []command {
	return []command{
		{"init", "Initialize ROrchestrator in the current project", (*App).cmdInit},
		{"doctor", "Check dependencies, provider CLIs, versions and configuration", (*App).cmdDoctor},
		{"auth", "Show native provider authentication status (auth status)", (*App).cmdAuth},
		{"providers", "List AI providers and detected capabilities", (*App).cmdProviders},
		{"run", "Run a task with automatic routing", (*App).cmdRun},
		{"review", "Review current project changes (read-only)", (*App).cmdReview},
		{"stats", "Show token usage and agent statistics", (*App).cmdStats},
		{"cache", "Inspect, prune or clear the local artifact cache", (*App).cmdCache},
		{"context", "Inspect indexed context or explain file selection", (*App).cmdContext},
		{"config", "Show or change configuration", (*App).cmdConfig},
		{"session", "List, show or resume sessions", (*App).cmdSession},
		{"memory", "Manage project memory (decisions, notes)", (*App).cmdMemory},
		{"version", "Show version information", (*App).cmdVersion},
	}
}

// Main runs the CLI and returns the process exit code.
func Main(args []string) int {
	a := &App{Stdout: os.Stdout, Stderr: os.Stderr, Stdin: os.Stdin}
	return a.Run(args)
}

// Run parses global flags and dispatches.
func (a *App) Run(args []string) int {
	fs := flag.NewFlagSet("rorch", flag.ContinueOnError)
	fs.SetOutput(io.Discard)
	fs.StringVar(&a.project, "C", "", "")
	fs.StringVar(&a.project, "project", "", "")
	fs.BoolVar(&a.jsonOut, "json", false, "")
	fs.StringVar(&a.color, "color", "", "")
	noColor := fs.Bool("no-color", false, "")
	fs.BoolVar(&a.quiet, "quiet", false, "")
	fs.BoolVar(&a.quiet, "q", false, "")
	fs.BoolVar(&a.verbose, "verbose", false, "")
	fs.BoolVar(&a.verbose, "v", false, "")
	help := fs.Bool("help", false, "")
	fs.BoolVar(help, "h", false, "")
	if err := fs.Parse(args); err != nil {
		fmt.Fprintln(a.Stderr, "error:", err)
		a.printUsage(a.Stderr)
		return ExitUsage
	}
	if *noColor {
		a.color = "never"
	}
	rest := fs.Args()
	if *help || len(rest) == 0 || rest[0] == "help" {
		if len(rest) > 1 {
			rest = []string{rest[1], "--help"}
		} else {
			a.printUsage(a.Stdout)
			return ExitOK
		}
	}
	mode := a.color
	if mode == "" {
		mode = "auto"
	}
	a.out = ui.New(a.Stdout, mode)
	a.out.Quiet, a.out.Verbose = a.quiet, a.verbose
	a.errOut = ui.New(a.Stderr, mode)

	var cmd *command
	for _, c := range commands() {
		if c.name == rest[0] {
			c := c
			cmd = &c
		}
	}
	if cmd == nil {
		fmt.Fprintf(a.Stderr, "error: unknown command %q\n\n", rest[0])
		a.printUsage(a.Stderr)
		return ExitUsage
	}
	if h, ok := groupHelp[cmd.name]; ok && len(rest) > 1 && (rest[1] == "--help" || rest[1] == "-h" || rest[1] == "help") {
		fmt.Fprint(a.Stdout, h)
		return ExitOK
	}
	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()
	err := cmd.run(a, ctx, rest[1:])
	a.out.Flush()
	return a.exitCode(ctx, err)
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
	case errors.As(err, &ue):
		code = ExitUsage
	case errors.Is(err, router.ErrNoProvider), errors.Is(err, provider.ErrNotInstalled), errors.Is(err, provider.ErrAuth):
		code = ExitProviderUnavailable
	case errors.Is(err, orchestrator.ErrVerificationFailed):
		code = ExitVerificationFailed
	case errors.Is(err, orchestrator.ErrNeedsConfirmation):
		code = ExitNeedsConfirmation
	case errors.Is(err, provider.ErrExecution), errors.Is(err, provider.ErrUnavailable), errors.Is(err, provider.ErrUnsupported):
		code = ExitProviderFailed
	}
	if code == ExitInterrupted {
		a.errOut.Error("interrupted")
	} else if !errors.Is(err, errReported) {
		a.errOut.Error(err.Error())
		if errors.Is(err, provider.ErrAuth) {
			fmt.Fprintln(a.Stderr, "hint: sign in with the provider's own CLI (`claude` / `agy login`), then run `rorch auth status`.")
		}
		if code == ExitUsage {
			fmt.Fprintln(a.Stderr, "run `rorch help` for usage")
		}
	}
	return code
}

// errReported marks errors whose details were already printed.
var errReported = errors.New("reported")

func (a *App) printUsage(w io.Writer) {
	fmt.Fprintf(w, "%s — local-first orchestrator for Claude Code and Antigravity\n\n", version.Name)
	fmt.Fprintf(w, "Usage:\n  rorch [global flags] <command> [arguments]\n\nCommands:\n")
	for _, c := range commands() {
		fmt.Fprintf(w, "  %-10s %s\n", c.name, c.summary)
	}
	fmt.Fprint(w, `
Global flags:
  -C, --project DIR   Project directory (default: git root of the current directory)
  --json              Machine-readable JSON output where supported
  --no-color          Disable colours (also honours NO_COLOR)
  -q, --quiet         Only print results and warnings
  -v, --verbose       Print more detail

Examples:
  rorch init
  rorch doctor
  rorch run "fix the failing login test"
  rorch run "add pagination to the users endpoint" --agent claude
  rorch run "explain the retry logic" --dry-run
  rorch review --mode cross-agent
  rorch stats --savings

Run 'rorch <command> --help' for command options.
`)
}

// newFlags creates a command flag set with consistent help output.
func (a *App) newFlags(name, usage string) *flag.FlagSet {
	fs := flag.NewFlagSet(name, flag.ContinueOnError)
	fs.SetOutput(a.Stdout)
	fs.Usage = func() {
		fmt.Fprintf(a.Stdout, "Usage: rorch %s\n", usage)
		printFlags(a.Stdout, fs)
	}
	return fs
}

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
  rorch session list                     List sessions (newest first)
  rorch session show <id>                Show a session's turns and metadata
  rorch session resume <id> "<task>"     Continue a session with a new task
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
	return orchestrator.New(ctx, root, cfg.Config, rep)
}

func (a *App) printJSON(v any) error {
	enc := json.NewEncoder(a.Stdout)
	enc.SetIndent("", "  ")
	return enc.Encode(v)
}

func sortedProviderNames(m map[string]*config.Provider) []string {
	out := make([]string, 0, len(m))
	for k := range m {
		out = append(out, k)
	}
	sort.Strings(out)
	return out
}

func yesNo(b bool) string {
	if b {
		return "yes"
	}
	return "no"
}

func shortID(s string) string {
	if len(s) > 13 {
		return s[:13] + "…"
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
