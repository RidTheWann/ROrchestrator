package security

import (
	"fmt"
	"path/filepath"
	"strings"
)

// shellInterpreters are executables that would re-introduce shell parsing.
var shellInterpreters = map[string]bool{
	"sh": true, "bash": true, "zsh": true, "fish": true, "dash": true, "ksh": true,
	"csh": true, "tcsh": true, "cmd": true, "cmd.exe": true, "powershell": true,
	"powershell.exe": true, "pwsh": true, "pwsh.exe": true,
}

// destructiveCommands are never run automatically by ROrchestrator.
var destructiveCommands = map[string]bool{
	"rm": true, "rmdir": true, "dd": true, "mkfs": true, "shred": true, "sudo": true,
	"su": true, "doas": true, "chmod": true, "chown": true, "curl": true, "wget": true,
	"scp": true, "ssh": true, "rsync": true, "kill": true, "pkill": true, "killall": true,
	"shutdown": true, "reboot": true, "format": true, "del": true,
}

// destructiveSubcommands are (tool, subcommand) pairs that change shared or
// remote state and therefore require explicit user action.
var destructiveSubcommands = map[string][]string{
	"git":     {"push", "reset", "clean", "checkout", "rebase", "filter-branch", "gc", "prune", "restore", "switch", "branch", "tag", "commit", "merge", "stash"},
	"npm":     {"publish", "unpublish", "deprecate", "adduser", "login", "logout", "owner"},
	"yarn":    {"publish", "npm"},
	"pnpm":    {"publish"},
	"cargo":   {"publish", "yank", "login", "owner"},
	"docker":  {"push", "rm", "rmi", "system", "volume", "login"},
	"go":      {"get", "install", "clean"},
	"pip":     {"install", "uninstall"},
	"kubectl": {"delete", "apply", "create", "replace", "patch", "scale", "drain"},
}

// wrapperCommands run another command given in their arguments, so the
// policy must look through them (`env rm -rf /`, `xargs rm`).
var wrapperCommands = map[string]bool{
	"env": true, "xargs": true, "nohup": true, "nice": true, "timeout": true, "time": true,
	"stdbuf": true, "ionice": true, "command": true, "exec": true, "busybox": true,
	"setsid": true, "chrt": true, "taskset": true, "unbuffer": true, "watch": true,
}

// findActions are find(1) primaries that delete files or run commands.
var findActions = map[string]bool{
	"-delete": true, "-exec": true, "-execdir": true, "-ok": true, "-okdir": true,
}

// CommandPolicy decides whether an argv may be executed automatically.
type CommandPolicy struct {
	// AllowShell permits shell interpreters as argv[0]. Off by default.
	AllowShell bool
}

// normalizeExe reduces a command to a comparable name: the last path segment
// (either separator, so Windows paths work everywhere), lower case, without
// a Windows executable suffix. "C:\Tools\CURL.EXE" becomes "curl".
func normalizeExe(s string) string {
	s = strings.ReplaceAll(s, `\`, "/")
	if i := strings.LastIndex(s, "/"); i >= 0 {
		s = s[i+1:]
	}
	s = strings.ToLower(s)
	for _, ext := range []string{".exe", ".cmd", ".bat", ".com"} {
		s = strings.TrimSuffix(s, ext)
	}
	return s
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
	return p.check(argv)
}

func (p CommandPolicy) check(argv []string) error {
	exe := normalizeExe(argv[0])
	if shellInterpreters[exe] && !p.AllowShell {
		return fmt.Errorf("command %q uses a shell interpreter; set security.allow_shell_commands=true in your user config to permit it", argv[0])
	}
	if destructiveCommands[exe] {
		return fmt.Errorf("command %q is potentially destructive and is never run automatically", argv[0])
	}
	args := argv[1:]
	switch {
	case wrapperCommands[exe]:
		// Conservatively check every argument that could be the wrapped
		// command, rather than parsing each wrapper's own options.
		for i, a := range args {
			n := normalizeExe(a)
			if (shellInterpreters[n] && !p.AllowShell) || destructiveCommands[n] {
				return fmt.Errorf("command %q runs %q, which is never run automatically", argv[0], a)
			}
			if _, ok := destructiveSubcommands[n]; ok {
				if err := p.check(args[i:]); err != nil {
					return err
				}
			}
		}
	case exe == "find":
		for _, a := range args {
			if findActions[a] {
				return fmt.Errorf("command %q with %s can delete files or run commands and is never run automatically", argv[0], a)
			}
		}
	case exe == "git":
		// -c / --config-env can define aliases or settings that run commands.
		for _, a := range args {
			if a == "--" {
				break
			}
			if a == "-c" || strings.HasPrefix(a, "--config-env") || strings.HasPrefix(a, "--exec-path") {
				return fmt.Errorf("command %q with %s can run arbitrary commands and is never run automatically", argv[0], a)
			}
		}
	}
	if subs, ok := destructiveSubcommands[exe]; ok {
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
					return fmt.Errorf("command %q %q changes shared state and is never run automatically", argv[0], sub)
				}
			}
		}
	}
	return nil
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
