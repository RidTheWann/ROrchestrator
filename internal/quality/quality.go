// Package quality verifies agent work: it detects the project's build, test
// and lint commands (or uses configured ones), runs them safely, filters
// their output, and extracts focused failure context for targeted recovery.
//
// Verification never reports success for checks that did not run: skipped
// checks are reported as skipped, with the reason.
package quality

import (
	"context"
	"encoding/json"
	"fmt"
	"os"
	"os/exec"
	"path"
	"path/filepath"
	"regexp"
	"sort"
	"strings"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/cache"
	"github.com/RidTheWann/ROrchestrator/internal/config"
	"github.com/RidTheWann/ROrchestrator/internal/fsutil"
	"github.com/RidTheWann/ROrchestrator/internal/outfilter"
	"github.com/RidTheWann/ROrchestrator/internal/procexec"
	"github.com/RidTheWann/ROrchestrator/internal/security"
)

// Check kinds.
const (
	KindBuild = "build"
	KindTest  = "test"
	KindLint  = "lint"
)

// Check is one verification command.
type Check struct {
	Kind     string   `json:"kind"`
	Name     string   `json:"name"`
	Argv     []string `json:"argv"`
	Targeted bool     `json:"targeted,omitempty"`
	// FailOnOutput treats any stdout as failure (e.g. `gofmt -l`).
	FailOnOutput bool `json:"fail_on_output,omitempty"`
	// SkipReason, when set, means the check cannot run.
	SkipReason string `json:"skip_reason,omitempty"`
}

// String renders the command line for display.
func (c Check) String() string { return strings.Join(c.Argv, " ") }

// Result of one check.
type Result struct {
	Check    Check            `json:"check"`
	Status   string           `json:"status"` // passed | failed | skipped | error
	ExitCode int              `json:"exit_code"`
	Duration time.Duration    `json:"duration"`
	Output   outfilter.Result `json:"output"`
	Filtered string           `json:"-"`
	LogPath  string           `json:"log_path,omitempty"`
	Detail   string           `json:"detail,omitempty"`
}

// Report summarises a verification pass.
type Report struct {
	Results      []Result `json:"results"`
	Ran          int      `json:"ran"`
	Failed       int      `json:"failed"`
	Skipped      int      `json:"skipped"`
	FailingPaths []string `json:"failing_paths,omitempty"`
}

// Passed is true when at least one check ran and none failed.
func (r Report) Passed() bool { return r.Ran > 0 && r.Failed == 0 }

// FailedChecks returns the checks that failed or errored.
func (r Report) FailedChecks() []Check {
	var out []Check
	for _, res := range r.Results {
		if res.Status == "failed" || res.Status == "error" {
			out = append(out, res.Check)
		}
	}
	return out
}

// FailureContext renders focused failure output for an agent.
func (r Report) FailureContext() string {
	var b strings.Builder
	for _, res := range r.Results {
		if res.Status != "failed" && res.Status != "error" {
			continue
		}
		fmt.Fprintf(&b, "### %s: `%s` (exit %d)\n%s\n\n", res.Check.Kind, res.Check.String(), res.ExitCode, strings.TrimSpace(res.Filtered))
	}
	return strings.TrimSpace(b.String())
}

// FilteredTokensSaved is the estimated number of output tokens withheld by
// filtering across failed checks (the ones sent to agents).
func (r Report) FilteredTokensSaved() int {
	n := 0
	for _, res := range r.Results {
		if res.Status == "failed" || res.Status == "error" {
			n += res.Output.OriginalTokens - res.Output.KeptTokens
		}
	}
	return n
}

// Detect returns checks for the project. changed restricts tests to affected
// packages where the ecosystem supports it; nil means "everything".
func Detect(root string, q config.Quality, changed []string) []Check {
	var checks []Check
	override := map[string][][]string{KindBuild: q.Commands.Build, KindTest: q.Commands.Test, KindLint: q.Commands.Lint}
	detected := detectEcosystems(root, changed)
	for _, kind := range []string{KindBuild, KindLint, KindTest} {
		enabled := map[string]bool{KindBuild: q.RunBuild, KindTest: q.RunTests, KindLint: q.RunLint}[kind]
		if !enabled {
			continue
		}
		if len(override[kind]) > 0 {
			for _, argv := range override[kind] {
				checks = append(checks, Check{Kind: kind, Name: "configured", Argv: argv})
			}
			continue
		}
		for _, c := range detected {
			if c.Kind == kind {
				checks = append(checks, c)
			}
		}
	}
	return checks
}

func exists(root, rel string) bool {
	_, err := os.Stat(filepath.Join(root, rel))
	return err == nil
}

func onPath(name string) bool {
	_, err := exec.LookPath(name)
	return err == nil
}

func detectEcosystems(root string, changed []string) []Check {
	var out []Check
	if exists(root, "go.mod") {
		out = append(out, goChecks(root, changed)...)
	}
	if exists(root, "package.json") && touches(changed, nodeExts, nodeFiles) {
		out = append(out, nodeChecks(root)...)
	}
	if exists(root, "Cargo.toml") && touches(changed, []string{".rs"},
		[]string{"Cargo.toml", "Cargo.lock", "rust-toolchain", "rust-toolchain.toml"}) {
		skip := ""
		if !onPath("cargo") {
			skip = "cargo not found on PATH"
		}
		out = append(out,
			Check{Kind: KindBuild, Name: "cargo build", Argv: []string{"cargo", "build", "--quiet"}, SkipReason: skip},
			Check{Kind: KindTest, Name: "cargo test", Argv: []string{"cargo", "test", "--quiet"}, SkipReason: skip})
	}
	out = append(out, jvmChecks(root, changed)...)
	out = append(out, dotnetChecks(root, changed)...)
	out = append(out, rubyChecks(root, changed)...)
	out = append(out, luauChecks(root, changed)...)
	out = append(out, pythonChecks(root, changed)...)
	if len(out) == 0 && exists(root, "Makefile") {
		if b, err := os.ReadFile(filepath.Join(root, "Makefile")); err == nil && regexp.MustCompile(`(?m)^test:`).Match(b) {
			skip := ""
			if !onPath("make") {
				skip = "make not found on PATH"
			}
			out = append(out, Check{Kind: KindTest, Name: "make test", Argv: []string{"make", "test"}, SkipReason: skip})
		}
	}
	return out
}

// nodeExts and nodeFiles are the changes that can affect a Node.js project's
// build, lint or tests (sources, styles and templates a bundler processes,
// JSON configs, package manager files).
var (
	nodeExts = []string{".js", ".jsx", ".ts", ".tsx", ".mjs", ".cjs", ".mts", ".cts", ".vue", ".svelte", ".astro",
		".css", ".scss", ".sass", ".less", ".html", ".json", ".graphql", ".gql"}
	nodeFiles = []string{"package.json", "package-lock.json", "npm-shrinkwrap.json", "pnpm-lock.yaml", "pnpm-workspace.yaml",
		"yarn.lock", ".yarnrc.yml", "bun.lock", "bun.lockb", ".npmrc", ".nvmrc", ".node-version", ".babelrc",
		".eslintrc", ".eslintrc.yml", ".eslintrc.yaml", ".prettierrc", ".prettierrc.yml", ".prettierrc.yaml", ".browserslistrc"}
)

// fileArg makes a project-relative file name safe to pass as a command
// argument: a name that starts with "-" would be parsed as an option.
func fileArg(p string) string {
	if strings.HasPrefix(p, "-") {
		return "./" + p
	}
	return p
}

func goChecks(root string, changed []string) []Check {
	skip := ""
	if !onPath("go") {
		skip = "go not found on PATH"
	}
	pkgs := map[string]bool{}
	var goFiles []string
	whole := changed == nil
	for _, c := range changed {
		switch {
		case c == "go.mod" || c == "go.sum":
			whole = true
		case strings.HasSuffix(c, ".go"):
			if _, err := os.Stat(filepath.Join(root, c)); err == nil {
				goFiles = append(goFiles, fileArg(c))
				pkgs["./"+path.Dir(c)] = true
			} else if fi, err := os.Stat(filepath.Join(root, path.Dir(c))); err == nil && fi.IsDir() {
				// Deleted file: its package must still compile.
				pkgs["./"+path.Dir(c)] = true
			} else {
				// The whole package directory is gone: `go vet ./dir`
				// would fail on the missing directory, and the packages
				// that imported it may now be broken, so check everything.
				whole = true
			}
		}
	}
	if !whole && len(pkgs) == 0 {
		return nil // no Go changes: nothing Go-specific to verify
	}
	targets := []string{"./..."}
	if !whole {
		targets = sortedKeys(pkgs)
		for i, t := range targets {
			if t == "./." {
				targets[i] = "."
			}
		}
	}
	checks := []Check{
		{Kind: KindBuild, Name: "go build", Argv: []string{"go", "build", "./..."}, SkipReason: skip},
		{Kind: KindLint, Name: "go vet", Argv: append([]string{"go", "vet"}, targets...), Targeted: !whole, SkipReason: skip},
		{Kind: KindTest, Name: "go test", Argv: append([]string{"go", "test"}, targets...), Targeted: !whole, SkipReason: skip},
	}
	if len(goFiles) > 0 {
		checks = append(checks, Check{Kind: KindLint, Name: "gofmt", Argv: append([]string{"gofmt", "-l"}, goFiles...), FailOnOutput: true, Targeted: true, SkipReason: skipIf(!onPath("gofmt"), "gofmt not found on PATH")})
	}
	return checks
}

func nodeChecks(root string) []Check {
	b, err := os.ReadFile(filepath.Join(root, "package.json"))
	if err != nil {
		return nil
	}
	var pj struct {
		Scripts map[string]string `json:"scripts"`
	}
	if json.Unmarshal(b, &pj) != nil {
		return nil
	}
	pm := "npm"
	switch {
	case exists(root, "pnpm-lock.yaml"):
		pm = "pnpm"
	case exists(root, "yarn.lock"):
		pm = "yarn"
	case exists(root, "bun.lock") || exists(root, "bun.lockb"):
		pm = "bun"
	}
	skip := ""
	if !onPath(pm) {
		skip = pm + " not found on PATH"
	} else if !exists(root, "node_modules") {
		skip = "dependencies not installed (node_modules missing); run your package manager's install first"
	}
	var out []Check
	add := func(kind, script string) {
		if s, ok := pj.Scripts[script]; ok && !strings.Contains(s, "no test specified") {
			out = append(out, Check{Kind: kind, Name: pm + " run " + script, Argv: []string{pm, "run", script}, SkipReason: skip})
		}
	}
	add(KindBuild, "build")
	add(KindLint, "typecheck")
	add(KindLint, "lint")
	add(KindTest, "test")
	return out
}

func skipIf(cond bool, reason string) string {
	if cond {
		return reason
	}
	return ""
}

func sortedKeys(m map[string]bool) []string {
	out := make([]string, 0, len(m))
	for k := range m {
		out = append(out, k)
	}
	sort.Strings(out)
	return out
}

// RunOptions configure Run.
type RunOptions struct {
	Dir        string
	Timeout    time.Duration
	LogDir     string // when set, full redacted logs are saved here
	Policy     security.CommandPolicy
	KnownFiles map[string]bool // indexed paths, used to extract failing paths
	NoFilter   bool            // keep full command output (optimization.output_filtering = false)
	Cache      *cache.Cache    // optional cache for deterministic output filtering (never caches command execution)
}

var fileRefRe = regexp.MustCompile(`([A-Za-z0-9_\-./]+\.[A-Za-z0-9]{1,5}):(\d+)`)

// Run executes checks sequentially (build failures make later test output
// noisy, so order matters) and reports results.
func Run(ctx context.Context, checks []Check, opts RunOptions) Report {
	var rep Report
	failing := map[string]bool{}
	for i, c := range checks {
		res := Result{Check: c}
		if c.SkipReason != "" {
			res.Status, res.Detail = "skipped", c.SkipReason
			rep.Skipped++
			rep.Results = append(rep.Results, res)
			continue
		}
		if err := opts.Policy.Check(c.Argv); err != nil {
			res.Status, res.Detail = "skipped", "blocked by command policy: "+err.Error()
			rep.Skipped++
			rep.Results = append(rep.Results, res)
			continue
		}
		exe, err := exec.LookPath(c.Argv[0])
		if err != nil {
			res.Status, res.Detail = "skipped", c.Argv[0]+" not found on PATH"
			rep.Skipped++
			rep.Results = append(rep.Results, res)
			continue
		}
		env := append(os.Environ(), "CI=1", "NO_COLOR=1", "FORCE_COLOR=0")
		pr, runErr := procexec.Run(ctx, procexec.Spec{Path: exe, Args: c.Argv[1:], Dir: opts.Dir, Env: env,
			Timeout: opts.Timeout, KillGrace: 5 * time.Second, MaxStdout: 16 << 20, MaxStderr: 4 << 20})
		res.ExitCode, res.Duration = pr.ExitCode, pr.Duration
		combined := security.Redact(strings.TrimRight(string(pr.Stdout), "\n") + "\n" + string(pr.Stderr))
		res.Output, _ = outfilter.FilterCached(combined, outfilter.Options{Disabled: opts.NoFilter}, opts.Cache)
		res.Filtered = res.Output.Text
		rep.Ran++
		switch {
		case runErr != nil:
			res.Status, res.Detail = "error", runErr.Error()
			rep.Failed++
		case pr.ExitCode != 0:
			res.Status = "failed"
			rep.Failed++
		case c.FailOnOutput && strings.TrimSpace(string(pr.Stdout)) != "":
			res.Status, res.Detail = "failed", "command reported files needing changes"
			res.Filtered = "Files needing formatting:\n" + strings.TrimSpace(string(pr.Stdout))
			rep.Failed++
		default:
			res.Status = "passed"
		}
		if res.Status != "passed" {
			for _, m := range fileRefRe.FindAllStringSubmatch(combined, -1) {
				p := strings.TrimPrefix(filepath.ToSlash(m[1]), "./")
				if opts.KnownFiles == nil || opts.KnownFiles[p] {
					failing[p] = true
				} else {
					// Go prints paths relative to the package directory.
					for _, known := range suffixMatches(opts.KnownFiles, p, c) {
						failing[known] = true
					}
				}
			}
			if c.FailOnOutput {
				for _, l := range strings.Split(strings.TrimSpace(string(pr.Stdout)), "\n") {
					failing[strings.TrimSpace(l)] = true
				}
			}
		}
		if opts.LogDir != "" {
			name := fmt.Sprintf("check-%02d-%s.log", i+1, safeName(c.Name))
			lp := filepath.Join(opts.LogDir, name)
			header := fmt.Sprintf("$ %s\nexit: %d\nduration: %s\n\n", c.String(), pr.ExitCode, pr.Duration.Round(time.Millisecond))
			if fsutil.AtomicWrite(lp, []byte(header+combined), 0o600) == nil {
				res.LogPath = lp
			}
		}
		rep.Results = append(rep.Results, res)
		if ctx.Err() != nil {
			break
		}
	}
	rep.FailingPaths = sortedKeys(failing)
	return rep
}

// suffixMatches resolves a path printed relative to a package directory
// ("main.go", "store/db.go") to the known project files it can stand for.
// A unique match is taken; when several files share the suffix (every
// "cmd/*/main.go"), only those inside a directory the check ran on are,
// and nothing when that does not settle it: marking every main.go as
// failing would send the agent after the wrong files.
func suffixMatches(known map[string]bool, p string, c Check) []string {
	var cands []string
	for k := range known {
		if strings.HasSuffix(k, "/"+p) {
			cands = append(cands, k)
		}
	}
	if len(cands) <= 1 {
		return cands
	}
	dirs := map[string]bool{}
	for _, a := range c.Argv[1:] {
		if strings.HasPrefix(a, "./") && !strings.HasSuffix(a, "...") {
			dirs[strings.TrimPrefix(a, "./")] = true
		}
	}
	var out []string
	for _, k := range cands {
		if dirs[path.Dir(k)] {
			out = append(out, k)
		}
	}
	if len(out) == 1 {
		return out
	}
	return nil
}

func safeName(s string) string {
	return strings.Map(func(r rune) rune {
		if r >= 'a' && r <= 'z' || r >= 'A' && r <= 'Z' || r >= '0' && r <= '9' || r == '-' {
			return r
		}
		return '-'
	}, s)
}
