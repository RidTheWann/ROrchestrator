package security

import (
	"fmt"
	"os"
	"path/filepath"
	"strings"
)

// shellInterpreters are executables that would re-introduce shell parsing.
var shellInterpreters = map[string]bool{
	"sh": true, "bash": true, "zsh": true, "fish": true, "dash": true, "ksh": true,
	"csh": true, "tcsh": true, "ash": true, "mksh": true, "yash": true, "rbash": true,
	"nu": true, "xonsh": true, "elvish": true, "cmd": true, "powershell": true,
	"pwsh": true, "powershell_ise": true, "wscript": true, "cscript": true, "mshta": true,
}

// shellRunners hand their arguments to a shell or run a program text that
// can start commands (`watch "rm -rf x"`, `awk 'BEGIN{system("x")}'`), so
// they count as shell interpreters.
var shellRunners = map[string]bool{
	"watch": true, "parallel": true, "sg": true, "script": true, "wsl": true,
	"tmux": true, "screen": true, "expect": true, "osascript": true,
	"awk": true, "gawk": true, "mawk": true, "nawk": true, "sed": true, "gsed": true,
}

// destructiveCommands are never run automatically by ROrchestrator.
var destructiveCommands = map[string]bool{
	"rm": true, "rmdir": true, "dd": true, "mkfs": true, "shred": true, "sudo": true,
	"su": true, "doas": true, "run0": true, "pkexec": true, "runuser": true, "runas": true,
	"chmod": true, "chown": true, "curl": true, "wget": true,
	"scp": true, "ssh": true, "rsync": true, "kill": true, "pkill": true, "killall": true,
	"shutdown": true, "reboot": true, "format": true, "del": true, "chroot": true,
}

// destructiveSubcommands are (tool, subcommand) pairs that change shared or
// remote state, or download and run code, and therefore require explicit
// user action.
var destructiveSubcommands = map[string][]string{
	"git": {"push", "reset", "clean", "checkout", "rebase", "filter-branch", "gc", "prune", "restore", "switch",
		"branch", "tag", "commit", "merge", "stash", "config", "submodule", "bisect", "difftool", "mergetool",
		"pull", "apply", "am", "worktree", "hook"},
	"npm":            {"publish", "unpublish", "deprecate", "adduser", "login", "logout", "owner"},
	"yarn":           {"publish", "npm", "dlx"},
	"pnpm":           {"publish", "dlx"},
	"bun":            {"publish", "x"},
	"deno":           {"eval", "install"},
	"cargo":          {"publish", "yank", "login", "owner", "install", "uninstall"},
	"docker":         containerSubcommands,
	"podman":         containerSubcommands,
	"docker-compose": {"up", "run", "exec", "down", "rm", "start", "stop", "kill", "restart", "create", "push"},
	"pip":            {"install", "uninstall", "download"},
	"pipx":           {"install", "uninstall", "run", "inject", "upgrade", "reinstall"},
	"gem":            {"install", "uninstall", "update", "push", "yank", "owner", "signin"},
	"kubectl":        {"delete", "apply", "create", "replace", "patch", "scale", "drain", "exec", "run", "cp"},
}

var containerSubcommands = []string{"push", "rm", "rmi", "system", "volume", "login", "run", "exec", "create",
	"start", "stop", "kill", "restart", "cp", "compose", "container", "image", "network", "plugin", "swarm",
	"service", "stack", "secret", "update", "pause", "unpause"}

// goSubcommands are `go` subcommands that change the environment or run
// code that is not part of the project's tests (`go run pkg@version`).
// Unlike other tools, only go's first argument is its subcommand, so a
// test pattern (`go test -run Install`) is not mistaken for one.
var goSubcommands = map[string]bool{"get": true, "install": true, "clean": true, "run": true, "generate": true}

// goExecFlags make the go command run another program.
var goExecFlags = map[string]bool{"exec": true, "toolexec": true, "vettool": true}

// wrapperCommands run another command given in their arguments, so the
// policy must look through them (`env rm -rf /`, `xargs rm`).
var wrapperCommands = map[string]bool{
	"env": true, "xargs": true, "nohup": true, "nice": true, "timeout": true, "time": true,
	"stdbuf": true, "ionice": true, "command": true, "exec": true, "busybox": true,
	"setsid": true, "chrt": true, "taskset": true, "unbuffer": true, "flock": true,
	"unshare": true, "strace": true, "ltrace": true, "valgrind": true, "prlimit": true,
	"numactl": true, "systemd-run": true, "caffeinate": true, "arch": true, "sandbox-exec": true,
	"firejail": true, "cgexec": true, "cross-env": true, "dotenv": true,
	"npx": true, "pnpx": true, "bunx": true,
}

// wrapperShellFlags are wrapper options that run their value through a shell.
var wrapperShellFlags = map[string][]string{
	"flock": {"-c", "--command"},
	"npx":   {"-c", "--call"},
	"pnpx":  {"-c", "--call"},
}

// wrapperValueOptions are wrapper options whose separate value can never be
// the wrapped command (`timeout -s KILL 60 go test`: KILL is a signal).
var wrapperValueOptions = map[string][]string{
	"timeout": {"-s", "--signal", "-k", "--kill-after"},
	"nice":    {"-n", "--adjustment"},
}

// wrapperFetchFlags are package-runner options that download and run code
// that is not installed in the project.
var wrapperFetchFlags = map[string][]string{
	"npx":  {"-p", "--package", "-y", "--yes"},
	"pnpx": {"-p", "--package", "-y", "--yes"},
	"bunx": {"-p", "--package"},
}

// findActions are find(1) primaries that delete files, run commands or
// write files.
var findActions = map[string]bool{
	"-delete": true, "-exec": true, "-execdir": true, "-ok": true, "-okdir": true,
	"-fprint": true, "-fprint0": true, "-fprintf": true, "-fls": true,
}

// dangerousEnvNames are environment variables that make the commands they
// reach load code, run commands or read another configuration
// (`env GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=core.pager ... git log`).
var dangerousEnvNames = map[string]bool{
	"GIT_CONFIG": true, "GIT_CONFIG_COUNT": true, "GIT_CONFIG_PARAMETERS": true, "GIT_CONFIG_GLOBAL": true,
	"GIT_CONFIG_SYSTEM": true, "GIT_EXTERNAL_DIFF": true, "GIT_SSH": true, "GIT_SSH_COMMAND": true,
	"GIT_PAGER": true, "GIT_EDITOR": true, "GIT_SEQUENCE_EDITOR": true, "GIT_ASKPASS": true,
	"GIT_EXEC_PATH": true, "GIT_PROXY_COMMAND": true, "GIT_DIR": true, "GIT_TEMPLATE_DIR": true,
	"SSH_ASKPASS": true, "PAGER": true, "EDITOR": true, "VISUAL": true,
	"BASH_ENV": true, "ENV": true, "PROMPT_COMMAND": true, "SHELLOPTS": true, "BASHOPTS": true,
	"PS4": true, "IFS": true, "PATH": true, "SHELL": true,
	"NODE_OPTIONS": true, "NODE_PATH": true, "PYTHONSTARTUP": true, "PYTHONPATH": true, "PYTHONHOME": true,
	"PERL5OPT": true, "PERL5LIB": true, "PERLLIB": true, "RUBYOPT": true, "RUBYLIB": true,
	"JAVA_TOOL_OPTIONS": true, "_JAVA_OPTIONS": true, "JDK_JAVA_OPTIONS": true, "MAVEN_OPTS": true,
	"GRADLE_OPTS": true, "GOFLAGS": true, "CC": true, "CXX": true, "RUSTC_WRAPPER": true,
	"RUSTC": true, "CARGO_BUILD_RUSTC_WRAPPER": true, "NPM_CONFIG_SCRIPT_SHELL": true,
}

// dangerousEnvPrefixes are name prefixes of such variables.
var dangerousEnvPrefixes = []string{"GIT_CONFIG_KEY_", "GIT_CONFIG_VALUE_", "LD_", "DYLD_", "BASH_FUNC_"}

func dangerousEnvName(name string) bool {
	n := strings.ToUpper(name) // Windows names are case-insensitive
	if dangerousEnvNames[n] {
		return true
	}
	for _, p := range dangerousEnvPrefixes {
		if strings.HasPrefix(n, p) {
			return true
		}
	}
	return false
}

// inlineCodeSpec describes the options with which an interpreter runs code
// given on its command line (`node -e`, `perl -ne`).
type inlineCodeSpec struct {
	short string // short options that take code
	long  []string
	// value are short options whose value fills the rest of their option
	// cluster; digits are short options followed by an optional number.
	value, digits string
}

var inlineCode = map[string]inlineCodeSpec{
	"node":    {short: "ep", long: []string{"--eval", "--print"}, value: "rC"},
	"nodejs":  {short: "ep", long: []string{"--eval", "--print"}, value: "rC"},
	"bun":     {short: "ep", long: []string{"--eval", "--print"}},
	"perl":    {short: "eE", value: "IMmFDxiC", digits: "l0"},
	"ruby":    {short: "e", value: "rICxEFiWK", digits: "0"},
	"php":     {short: "rRBE", value: "cdfzt"},
	"lua":     {short: "e", value: "l"},
	"luajit":  {short: "e", value: "lbj"},
	"rscript": {short: "e"},
}

// CommandPolicy decides whether an argv may be executed automatically.
type CommandPolicy struct {
	// AllowShell permits shell interpreters as argv[0]. Off by default.
	AllowShell bool
}

// windowsExeExts are the default Windows PATHEXT entries; entries of the
// PATHEXT variable are added to them.
var windowsExeExts = []string{".com", ".exe", ".bat", ".cmd", ".vbs", ".vbe", ".js", ".jse", ".wsf", ".wsh", ".msc", ".ps1"}

func exeExts() []string {
	exts := windowsExeExts
	for _, e := range strings.Split(strings.ToLower(os.Getenv("PATHEXT")), ";") {
		if e = strings.TrimSpace(e); strings.HasPrefix(e, ".") && len(e) > 1 {
			exts = append(exts[:len(exts):len(exts)], e)
		}
	}
	return exts
}

// normalizeExe reduces a command to a comparable name: the last path segment
// (either separator, so Windows paths work everywhere), lower case, without
// a drive prefix, an NTFS data-stream suffix, trailing dots or spaces (which
// Windows ignores) or an executable extension (PATHEXT).
// "C:\Tools\CURL.EXE." becomes "curl".
func normalizeExe(s string) string {
	s = strings.ReplaceAll(s, `\`, "/")
	if i := strings.LastIndex(s, "/"); i >= 0 {
		s = s[i+1:]
	}
	if len(s) >= 2 && s[1] == ':' && (s[0]|0x20) >= 'a' && (s[0]|0x20) <= 'z' {
		s = s[2:] // drive-relative path, "C:curl.exe"
	}
	s = strings.ToLower(s)
	s = strings.TrimSuffix(s, "::$data")
	s = strings.TrimRight(s, ". ")
	for _, ext := range exeExts() {
		if len(s) > len(ext) && strings.HasSuffix(s, ext) {
			s = strings.TrimRight(s[:len(s)-len(ext)], ". ")
			break
		}
	}
	return s
}

// family strips a version suffix: "python3.12" and "pip3" become "python"
// and "pip", "go1.22.0" becomes "go".
func family(exe string) string {
	f := strings.TrimRight(exe, "0123456789.")
	if f == "" {
		return exe
	}
	return f
}

// Check returns an error explaining why argv must not run automatically.
func (p CommandPolicy) Check(argv []string) error {
	if len(argv) == 0 || strings.TrimSpace(argv[0]) == "" {
		return fmt.Errorf("empty command")
	}
	for _, a := range argv {
		if strings.Contains(a, "\x00") {
			return fmt.Errorf("command argument contains NUL byte")
		}
	}
	r := policyRun{p: p, memo: map[int]error{}, seen: map[int]bool{}}
	return r.check(argv)
}

// policyRun checks one argv. Wrapped commands are always suffixes of the
// original argv, so results are memoized by suffix length: nested wrappers
// (`env env env ... rm`) cost quadratic, not exponential, time.
type policyRun struct {
	p    CommandPolicy
	memo map[int]error
	seen map[int]bool
}

func (r *policyRun) check(argv []string) error {
	if len(argv) == 0 {
		return nil
	}
	if r.seen[len(argv)] {
		return r.memo[len(argv)]
	}
	r.seen[len(argv)] = true
	err := r.checkOne(argv)
	r.memo[len(argv)] = err
	return err
}

func (r *policyRun) shellErr(argv0, how string) error {
	if r.p.AllowShell {
		return nil
	}
	return fmt.Errorf("command %q %s; set security.allow_shell_commands=true in your user config to permit it", argv0, how)
}

func (r *policyRun) checkOne(argv []string) error {
	exe := normalizeExe(argv[0])
	fam := family(exe)
	if shellInterpreters[exe] || shellInterpreters[fam] {
		if err := r.shellErr(argv[0], "uses a shell interpreter"); err != nil {
			return err
		}
	}
	if shellRunners[exe] || shellRunners[fam] {
		if err := r.shellErr(argv[0], "runs its arguments through a shell or as a program"); err != nil {
			return err
		}
	}
	if destructiveCommands[exe] || destructiveCommands[fam] || strings.HasPrefix(exe, "mkfs.") {
		return fmt.Errorf("command %q is potentially destructive and is never run automatically", argv[0])
	}
	args := argv[1:]
	switch {
	case wrapperCommands[exe] || wrapperCommands[fam]:
		return r.checkWrapper(argv[0], exe, args)
	case fam == "find":
		for _, a := range args {
			if findActions[a] {
				return fmt.Errorf("command %q with %s can delete files, run commands or write files and is never run automatically", argv[0], a)
			}
		}
	case fam == "git":
		// -c / --config-env can define aliases or settings that run commands.
		for _, a := range args {
			if a == "--" {
				break
			}
			if a == "-c" || strings.HasPrefix(a, "-c=") || strings.HasPrefix(a, "--config-env") || strings.HasPrefix(a, "--exec-path") {
				return fmt.Errorf("command %q with %s can run arbitrary commands and is never run automatically", argv[0], a)
			}
		}
	case fam == "go":
		return checkGo(argv[0], args)
	case fam == "python" || fam == "pypy" || fam == "py":
		return r.checkPython(argv[0], args)
	case fam == "npm" && firstOperand(args) >= 0 && (args[firstOperand(args)] == "exec" || args[firstOperand(args)] == "x"):
		// `npm exec` is npx.
		i := firstOperand(args)
		return r.checkWrapper(argv[0]+" "+args[i], "npx", args[i+1:])
	}
	if spec, ok := inlineCode[fam]; ok {
		if a := spec.find(args); a != "" {
			return fmt.Errorf("command %q with %s runs code from its command line and is never run automatically", argv[0], a)
		}
	}
	subs, ok := destructiveSubcommands[exe]
	if !ok {
		subs, ok = destructiveSubcommands[fam]
	}
	if ok {
		// Look at every non-flag argument before "--", not only the first:
		// an option's value (`npm --tag beta publish`) would otherwise be
		// mistaken for the subcommand.
		for _, a := range args {
			if a == "--" {
				break
			}
			if strings.HasPrefix(a, "-") {
				continue
			}
			for _, sub := range subs {
				if strings.EqualFold(a, sub) {
					return fmt.Errorf("command %q %q changes shared state or runs downloaded code and is never run automatically", argv[0], sub)
				}
			}
		}
	}
	return nil
}

// firstOperand returns the index of the first argument that is not an
// option, or -1.
func firstOperand(args []string) int {
	for i, a := range args {
		if a == "--" {
			if i+1 < len(args) {
				return i + 1
			}
			return -1
		}
		if !strings.HasPrefix(a, "-") {
			return i
		}
	}
	return -1
}

// optionName returns the name of a long or short option without its
// attached value ("--call=x" gives "--call").
func optionName(a string) string {
	name, _, _ := strings.Cut(a, "=")
	return name
}

// checkWrapper checks a command that runs another one. Any non-option
// argument may start the wrapped command (wrapper options take values:
// `timeout 5`, `nice -n 10`, `xargs -I {}`), so every such suffix is checked
// as a command in its own right, including find, interpreters and nested
// wrappers.
func (r *policyRun) checkWrapper(argv0, exe string, args []string) error {
	switch exe {
	case "env":
		if err := checkEnvArgs(argv0, args); err != nil {
			return err
		}
	case "cross-env", "dotenv":
		for _, a := range args {
			if strings.HasPrefix(a, "-") {
				continue
			}
			name, _, isAssign := strings.Cut(a, "=")
			if !isAssign {
				break
			}
			if dangerousEnvName(name) {
				return fmt.Errorf("command %q sets %s, which can make commands run other code, and is never run automatically", argv0, name)
			}
		}
	}
	if !r.p.AllowShell {
		for _, a := range args {
			if a == "--" {
				break
			}
			for _, f := range wrapperShellFlags[exe] {
				if optionName(a) == f {
					return r.shellErr(argv0, "with "+f+" runs a command through a shell")
				}
			}
		}
	}
	for _, a := range args {
		if a == "--" {
			break
		}
		for _, f := range wrapperFetchFlags[exe] {
			if optionName(a) == f {
				return fmt.Errorf("command %q with %s downloads and runs packages and is never run automatically", argv0, f)
			}
		}
	}
	skipValue := false
	for i, a := range args {
		if skipValue {
			skipValue = false
			continue
		}
		if strings.HasPrefix(a, "-") && a != "-" {
			for _, o := range wrapperValueOptions[exe] {
				skipValue = skipValue || a == o
			}
			continue
		}
		if err := r.check(args[i:]); err != nil {
			return fmt.Errorf("command %q runs %q: %w", argv0, a, err)
		}
	}
	return nil
}

// isLongOptionPrefix reports whether name abbreviates the long option full
// (getopt accepts unambiguous prefixes) with at least min characters.
func isLongOptionPrefix(name, full string, min int) bool {
	return len(name) >= min && strings.HasPrefix(full, name)
}

// checkEnvArgs checks env(1)'s own options and VAR=value assignments, up to
// the command it runs.
func checkEnvArgs(argv0 string, args []string) error {
	for i := 0; i < len(args); i++ {
		a := args[i]
		switch {
		case a == "--":
			continue
		case strings.HasPrefix(a, "--"):
			name, _, hasValue := strings.Cut(a, "=")
			if isLongOptionPrefix(name, "--split-string", 3) {
				return fmt.Errorf("command %q with %s splits a string into a command and is never run automatically", argv0, name)
			}
			if !hasValue && (isLongOptionPrefix(name, "--unset", 3) || isLongOptionPrefix(name, "--chdir", 3)) {
				i++ // the option's value
			}
		case strings.HasPrefix(a, "-") && a != "-":
			for j := 1; j < len(a); j++ {
				switch a[j] {
				case 'S':
					return fmt.Errorf("command %q with -S splits a string into a command and is never run automatically", argv0)
				case 'u', 'C', 'P':
					if j == len(a)-1 {
						i++ // the value is the next argument
					}
					j = len(a)
				}
			}
		default:
			name, _, isAssign := strings.Cut(a, "=")
			if !isAssign {
				return nil // the command
			}
			if dangerousEnvName(name) {
				return fmt.Errorf("command %q sets %s, which can make commands run other code, and is never run automatically", argv0, name)
			}
		}
	}
	return nil
}

// checkGo checks the go command: its first argument is the subcommand.
func checkGo(argv0 string, args []string) error {
	sub := ""
	for i := 0; i < len(args); i++ {
		a := args[i]
		if a == "--" {
			break
		}
		if sub == "" && (a == "-C" || a == "--C") {
			i++
			continue
		}
		if strings.HasPrefix(a, "-") {
			if goExecFlags[optionName(strings.TrimLeft(a, "-"))] {
				return fmt.Errorf("command %q with %s runs another program and is never run automatically", argv0, optionName(a))
			}
			if sub == "env" {
				if n := optionName(strings.TrimLeft(a, "-")); n == "w" || n == "u" {
					return fmt.Errorf("command %q env %s changes the Go environment and is never run automatically", argv0, a)
				}
			}
			continue
		}
		if sub == "" {
			sub = strings.ToLower(a)
			if goSubcommands[sub] {
				return fmt.Errorf("command %q %q changes the environment or runs code outside the project and is never run automatically", argv0, sub)
			}
		}
	}
	return nil
}

// checkPython parses the interpreter's options precisely, so `python -m
// pytest -c pytest.ini` is allowed while `python -c code` and `python -m pip
// install` are not.
func (r *policyRun) checkPython(argv0 string, args []string) error {
	for i := 0; i < len(args); i++ {
		a := args[i]
		switch {
		case a == "--" || a == "-" || !strings.HasPrefix(a, "-"):
			return nil // a script: its own arguments follow
		case strings.HasPrefix(a, "--"):
			if a == "--check-hash-based-pycs" {
				i++
			}
			continue
		}
		for j := 1; j < len(a); j++ {
			switch a[j] {
			case 'c':
				return fmt.Errorf("command %q with -c runs code from its command line and is never run automatically", argv0)
			case 'm':
				module := a[j+1:]
				rest := args[i+1:]
				if module == "" && len(rest) > 0 {
					module, rest = rest[0], rest[1:]
				}
				if family(strings.ToLower(module)) == "pip" {
					return checkSubcommands(argv0+" -m "+module, destructiveSubcommands["pip"], rest)
				}
				return nil
			case 'W', 'X':
				if j == len(a)-1 {
					i++
				}
				j = len(a)
			}
		}
	}
	return nil
}

func checkSubcommands(what string, subs, args []string) error {
	for _, a := range args {
		if a == "--" {
			break
		}
		if strings.HasPrefix(a, "-") {
			continue
		}
		for _, sub := range subs {
			if strings.EqualFold(a, sub) {
				return fmt.Errorf("command %q %q changes shared state or runs downloaded code and is never run automatically", what, sub)
			}
		}
	}
	return nil
}

// find returns the first argument that passes code on the command line, or
// "". Every argument before "--" is examined, not only the interpreter's
// own options: a false positive only asks the user to run the command.
func (s inlineCodeSpec) find(args []string) string {
	for _, a := range args {
		if a == "--" {
			break
		}
		if strings.HasPrefix(a, "--") {
			name := strings.ToLower(optionName(a))
			for _, l := range s.long {
				if name == l {
					return a
				}
			}
			continue
		}
		if !strings.HasPrefix(a, "-") || len(a) < 2 {
			continue
		}
		for j := 1; j < len(a); j++ {
			c := a[j]
			if strings.IndexByte(s.short, c) >= 0 {
				return a
			}
			if strings.IndexByte(s.value, c) >= 0 {
				break
			}
			if strings.IndexByte(s.digits, c) >= 0 {
				// An octal number, or -0xHH: "-0777", "-l0", "-0x1F".
				hex := false
				if c == '0' && j+1 < len(a) && a[j+1] == 'x' {
					hex = true
					j++
				}
				for j+1 < len(a) && isDigitOf(a[j+1], hex) {
					j++
				}
			}
		}
	}
	return ""
}

// SensitiveChangePath reports whether a modified path deserves a warning in
// the final report even when the change was intended (CI, hooks, secrets).
func SensitiveChangePath(p string) bool {
	p = strings.ToLower(filepath.ToSlash(p))
	switch {
	case IsSecretPath(p):
		return true
	case strings.HasPrefix(p, ".github/workflows/"), strings.HasPrefix(p, ".gitlab-ci"),
		strings.HasPrefix(p, ".circleci/"), strings.HasPrefix(p, ".git/"),
		strings.HasPrefix(p, ".claude/"), strings.HasPrefix(p, ".gemini/"),
		strings.HasPrefix(p, ".rorch/config"), strings.HasPrefix(p, ".husky/"),
		p == ".gitmodules", p == ".gitattributes":
		return true
	}
	return false
}

func isDigitOf(c byte, hex bool) bool {
	if hex {
		return c >= '0' && c <= '9' || c >= 'a' && c <= 'f' || c >= 'A' && c <= 'F'
	}
	return c >= '0' && c <= '7'
}
