package repl

import (
	"context"
	"os"
	"os/exec"
	"os/signal"
	"runtime"
	"strconv"
	"strings"
	"syscall"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/config"
	"github.com/RidTheWann/ROrchestrator/internal/procexec"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/security"
)

// cycleOrder is the order Shift+Tab goes through the permission modes.
var cycleOrder = []string{config.PolicyEdit, config.PolicyAuto, config.PolicyReadOnly, config.PolicyFull, config.PolicyUltra}

// policy is the configured permission policy.
func (r *REPL) policy() string {
	if p := r.cfg.Permissions.Policy; p != "" {
		return p
	}
	return config.PolicyEdit
}

// bypassOn reports whether a bypass mode (bypass or ultra) may be chosen
// with Shift+Tab: it is the configured policy, or was turned on with /mode
// in this session.
func (r *REPL) bypassOn(m string) bool {
	return m == r.policy() || r.bypassModes[m]
}

// modes returns the permission modes Shift+Tab cycles through: manual,
// auto and read-only, then bypass and ultra bypass once they are the
// configured policy or were chosen with /mode (they need that explicit
// choice).
func (r *REPL) modes() []string {
	var out []string
	for _, m := range cycleOrder {
		if provider.IsBypass(m) && !r.bypassOn(m) {
			continue
		}
		out = append(out, m)
	}
	return out
}

// mode is the permission mode the next task runs with.
func (r *REPL) mode() string {
	if r.permOverride != "" {
		return r.permOverride
	}
	return r.policy()
}

// setMode makes m the permission mode of the next tasks.
func (r *REPL) setMode(m string) {
	if provider.IsBypass(m) {
		if r.bypassModes == nil {
			r.bypassModes = map[string]bool{}
		}
		r.bypassModes[m] = true
	}
	if m == r.policy() {
		r.permOverride = ""
	} else {
		r.permOverride = m
	}
}

// cycleMode moves to the next permission mode (Shift+Tab).
func (r *REPL) cycleMode() {
	modes := r.modes()
	cur := r.mode()
	next := modes[0]
	for i, m := range modes {
		if m == cur {
			next = modes[(i+1)%len(modes)]
		}
	}
	r.setMode(next)
}

// modeLabel is the footer's mode segment.
func (r *REPL) modeLabel() string {
	pause, play, fast := "⏸ ", "⏵ ", "⏵⏵ "
	if r.out.ASCII() {
		pause, play, fast = "|| ", "> ", ">> "
	}
	switch r.mode() {
	case config.PolicyReadOnly:
		return pause + "read-only (Shift+Tab)"
	case config.PolicyAuto:
		return fast + "auto mode (Shift+Tab)"
	case config.PolicyFull:
		return r.out.Yellow(fast+"bypass permissions") + " (Shift+Tab)"
	case config.PolicyUltra:
		return r.out.Red(fast+"ultra bypass") + " (Shift+Tab)"
	}
	return play + "manual: edits on (Shift+Tab)"
}

// modeHelp describes each permission mode for /mode.
var modeHelp = []struct{ name, policy, desc string }{
	{"manual", config.PolicyEdit, "file edits are approved; other tools only when pre-approved (permissions.claude_allowed_tools)"},
	{"auto", config.PolicyAuto, "the agent's own auto mode approves safe actions and blocks risky ones (Claude Code --permission-mode auto, agy --mode auto)"},
	{"read-only", config.PolicyReadOnly, "read and search only, no changes"},
	{"bypass", config.PolicyFull, "no permission checks; RO's deny list still blocks rm -rf, sudo, git push, curl, wget, git reset --hard"},
	{"ultra", config.PolicyUltra, "no permission checks and no deny list: the agent may run anything"},
}

// cmdMode implements /mode [manual|auto|read-only|bypass|ultra].
func (r *REPL) cmdMode(args []string) {
	if len(args) > 0 {
		m := config.NormalizePolicy(strings.Join(args, "-"))
		if m == "" {
			r.out.Error("usage: /mode manual | auto | read-only | bypass | ultra")
			return
		}
		r.setMode(m)
		switch m {
		case config.PolicyFull:
			r.out.Warn("bypass permissions: the agent runs commands without asking (RO's deny list still applies). Use it in a project you can restore (git), and /undo if needed.")
		case config.PolicyUltra:
			r.out.Warn("ultra bypass: the agent runs ANY command without asking, including rm -rf, sudo, git push and network downloads. Use it only in a project you can restore.")
		}
	}
	r.out.Section("Permission mode")
	cur := r.mode()
	rows := make([][]string, 0, len(modeHelp))
	for _, h := range modeHelp {
		name := h.name
		if h.policy == cur {
			name = r.out.Cyan("● " + name)
		} else {
			name = "  " + name
		}
		rows = append(rows, []string{name, h.desc})
	}
	r.out.Rows(rows)
	r.out.Println(r.out.Dim("  Switch with /mode <name> or Shift+Tab. Questions and reviews always run read-only."))
	r.out.Println(r.out.Dim("  Default for every session: [permissions] policy = \"edit\" | \"auto\" | \"full\" | \"ultra\" in your user config."))
	r.out.Println()
}

// shellTimeout bounds a "!command".
const shellTimeout = 10 * time.Minute

// runShell runs a "!command" in the project directory with the user's
// shell and prints its output. Ctrl+C stops it.
func (r *REPL) runShell(parent context.Context, command string) {
	if command == "" {
		r.out.Println(r.out.Dim("  Type a command after !, for example: !git status"))
		return
	}
	ctx, cancel := context.WithCancel(parent)
	defer cancel()
	sigCh := make(chan os.Signal, 1)
	signal.Notify(sigCh, os.Interrupt, syscall.SIGTERM)
	defer signal.Stop(sigCh)
	go func() {
		select {
		case <-sigCh:
			cancel()
		case <-ctx.Done():
		}
	}()

	path, args := "sh", []string{"-c", command}
	if runtime.GOOS == "windows" {
		path, args = "cmd", []string{"/C", command}
	}
	if p, err := exec.LookPath(path); err == nil {
		path = p
	}
	res, err := procexec.Run(ctx, procexec.Spec{Path: path, Args: args, Dir: r.root, Timeout: shellTimeout,
		KillGrace: 2 * time.Second, MaxStdout: 1 << 20, MaxStderr: 256 << 10})
	g := r.out.G()
	out := strings.TrimRight(string(res.Stdout)+string(res.Stderr), "\r\n\t ")
	if out != "" {
		lines := strings.Split(strings.ReplaceAll(out, "\r\n", "\n"), "\n")
		const maxLines = 200
		if len(lines) > maxLines {
			lines = append(lines[:maxLines], r.out.Dim("… output cut after 200 lines"))
		}
		for i, l := range lines {
			lead := "    "
			if i == 0 {
				lead = "  " + r.out.Dim(g.ToolResult) + " "
			}
			r.out.Println(lead + security.Redact(l))
		}
	}
	switch {
	case ctx.Err() != nil && parent.Err() == nil:
		r.out.Warn("command stopped")
	case err != nil:
		r.out.Error(err.Error())
	case res.ExitCode != 0:
		r.out.Println("  " + r.out.Red(g.Fail) + r.out.Dim(" exit code ") + r.out.Dim(strconv.Itoa(res.ExitCode)))
	case out == "":
		r.out.Println("  " + r.out.Dim(g.ToolResult+" (no output)"))
	}
	r.out.Println()
}
