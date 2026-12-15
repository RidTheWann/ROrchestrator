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
	"github.com/RidTheWann/ROrchestrator/internal/security"
)

// modes returns the permission modes Shift+Tab cycles through: the
// configured policy first, then the others it may switch to. "full" is
// offered only when it is already the configured policy (it needs an
// explicit confirmation otherwise).
func (r *REPL) modes() []string {
	policy := r.cfg.Permissions.Policy
	if policy == "" {
		policy = config.PolicyEdit
	}
	out := []string{policy}
	for _, m := range []string{config.PolicyEdit, config.PolicyReadOnly} {
		if m != policy {
			out = append(out, m)
		}
	}
	return out
}

// mode is the permission mode the next task runs with.
func (r *REPL) mode() string {
	if r.permOverride != "" {
		return r.permOverride
	}
	return r.modes()[0]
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
	if next == modes[0] {
		r.permOverride = ""
	} else {
		r.permOverride = next
	}
}

// modeLabel is the footer's mode segment.
func (r *REPL) modeLabel() string {
	pause, play := "⏸ ", "⏵ "
	if r.out.ASCII() {
		pause, play = "|| ", "> "
	}
	switch r.mode() {
	case config.PolicyReadOnly:
		return pause + "read-only (Shift+Tab)"
	case config.PolicyFull:
		return play + "full access (Shift+Tab)"
	}
	return play + "edits on (Shift+Tab)"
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
