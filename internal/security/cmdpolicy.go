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

// CommandPolicy decides whether an argv may be executed automatically.
type CommandPolicy struct {
	// AllowShell permits shell interpreters as argv[0]. Off by default.
	AllowShell bool
}

// Check returns an error explaining why argv must not run automatically.
func (p CommandPolicy) Check(argv []string) error {
	if len(argv) == 0 || strings.TrimSpace(argv[0]) == "" {
		return fmt.Errorf("empty command")
	}
	exe := strings.ToLower(filepath.Base(argv[0]))
	if shellInterpreters[exe] && !p.AllowShell {
		return fmt.Errorf("command %q uses a shell interpreter; set security.allow_shell_commands=true in your user config to permit it", argv[0])
	}
	if destructiveCommands[exe] {
		return fmt.Errorf("command %q is potentially destructive and is never run automatically", argv[0])
	}
	if subs, ok := destructiveSubcommands[exe]; ok && len(argv) > 1 {
		for _, s := range subs {
			if firstNonFlag(argv[1:]) == s {
				return fmt.Errorf("command %q %q changes shared state and is never run automatically", argv[0], s)
			}
		}
	}
	for _, a := range argv {
		if strings.Contains(a, "\x00") {
			return fmt.Errorf("command argument contains NUL byte")
		}
	}
	return nil
}

// flagsWithValue lists global options that consume the next argument, so the
// subcommand is not mistaken for their value (e.g. `git -C dir reset`).
var flagsWithValue = map[string]bool{"-C": true, "-c": true, "--git-dir": true, "--work-tree": true, "--namespace": true, "--prefix": true, "-H": true}

func firstNonFlag(args []string) string {
	for i := 0; i < len(args); i++ {
		a := args[i]
		if flagsWithValue[a] {
			i++
			continue
		}
		if !strings.HasPrefix(a, "-") {
			return strings.ToLower(a)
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
