//go:build !windows

package procexec

import (
	"fmt"
	"os"
	"os/exec"
	"sync"
	"syscall"
	"time"
)

var signalNames = map[syscall.Signal]string{
	syscall.SIGABRT: "SIGABRT", syscall.SIGSEGV: "SIGSEGV", syscall.SIGILL: "SIGILL",
	syscall.SIGBUS: "SIGBUS", syscall.SIGFPE: "SIGFPE", syscall.SIGTRAP: "SIGTRAP",
	syscall.SIGKILL: "SIGKILL", syscall.SIGTERM: "SIGTERM", syscall.SIGINT: "SIGINT",
	syscall.SIGHUP: "SIGHUP", syscall.SIGPIPE: "SIGPIPE", syscall.SIGQUIT: "SIGQUIT",
}

// termSignal names the signal that terminated cmd's process, or "".
func termSignal(cmd *exec.Cmd) string {
	if cmd.ProcessState == nil {
		return ""
	}
	ws, ok := cmd.ProcessState.Sys().(syscall.WaitStatus)
	if !ok || !ws.Signaled() {
		return ""
	}
	if n, ok := signalNames[ws.Signal()]; ok {
		return n
	}
	return fmt.Sprintf("signal %d", int(ws.Signal()))
}

// procGroup is the POSIX process group a command runs in. The command is
// started as the leader of a new group so that terminating it also stops
// the children it spawned (shells, tool processes).
type procGroup struct {
	mu        sync.Mutex
	pgid      int
	killTimer *time.Timer // pending SIGKILL escalation, if any
	released  bool
}

func newProcGroup() *procGroup { return &procGroup{} }

// prepare makes cmd the leader of a new process group.
func (g *procGroup) prepare(cmd *exec.Cmd) {
	cmd.SysProcAttr = &syscall.SysProcAttr{Setpgid: true}
}

// started records the group of the started process.
func (g *procGroup) started(cmd *exec.Cmd) error {
	g.mu.Lock()
	g.pgid = cmd.Process.Pid
	g.mu.Unlock()
	return nil
}

// terminate sends SIGTERM to the whole process group, then escalates to
// SIGKILL after grace unless the run has finished by then (see release).
func (g *procGroup) terminate(cmd *exec.Cmd, grace time.Duration) error {
	g.mu.Lock()
	defer g.mu.Unlock()
	if g.pgid <= 0 || g.released {
		return nil
	}
	pgid := g.pgid
	_ = syscall.Kill(-pgid, syscall.SIGTERM)
	if g.killTimer == nil {
		g.killTimer = time.AfterFunc(grace, func() {
			g.mu.Lock()
			defer g.mu.Unlock()
			if !g.released {
				_ = syscall.Kill(-pgid, syscall.SIGKILL)
			}
		})
	}
	return nil
}

// stopLeftovers signals the process group after its leader has exited, so
// background children do not outlive the command: SIGTERM, or SIGKILL when
// kill is set. It is a no-op when the group is already empty.
func (g *procGroup) stopLeftovers(cmd *exec.Cmd, kill bool) {
	g.mu.Lock()
	defer g.mu.Unlock()
	if g.pgid <= 0 || g.released {
		return
	}
	sig := syscall.SIGTERM
	if kill {
		sig = syscall.SIGKILL
	}
	_ = syscall.Kill(-g.pgid, sig)
}

// release ends the run's use of the group. A SIGKILL escalation that is
// still pending is never left to fire later, when the group ID may already
// belong to an unrelated process group: it is cancelled, and whatever is
// still left of the terminated group is killed now instead.
func (g *procGroup) release(cmd *exec.Cmd) {
	g.mu.Lock()
	defer g.mu.Unlock()
	if g.released {
		return
	}
	g.released = true
	if g.killTimer != nil && g.killTimer.Stop() && g.pgid > 0 {
		if syscall.Kill(-g.pgid, 0) == nil {
			_ = syscall.Kill(-g.pgid, syscall.SIGKILL)
		}
	}
}

// pendingKill reports whether a SIGKILL escalation is still scheduled
// (used by tests).
func (g *procGroup) pendingKill() bool {
	g.mu.Lock()
	defer g.mu.Unlock()
	return g.killTimer != nil && !g.released
}

// abortPipeRead is a no-op on Unix: closing the read end of a pipe already
// unblocks a pending read.
func abortPipeRead(f *os.File) {}
