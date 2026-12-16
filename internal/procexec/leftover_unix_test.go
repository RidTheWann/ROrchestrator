//go:build !windows

package procexec

import (
	"context"
	"os/exec"
	"strconv"
	"strings"
	"syscall"
	"testing"
	"time"
)

func shSpec(t *testing.T, script string) Spec {
	t.Helper()
	sh, err := exec.LookPath("sh")
	if err != nil {
		t.Skip("sh not installed")
	}
	return Spec{Path: sh, Args: []string{"-c", script}, Timeout: 20 * time.Second, KillGrace: 300 * time.Millisecond}
}

// A process that exits successfully while a background child still holds
// its stdout must be reported as finished, not as a timeout.
func TestRunReturnsWhenMainProcessExits(t *testing.T) {
	start := time.Now()
	res, err := Run(context.Background(), shSpec(t, "sleep 30 & echo done; exit 0"))
	if err != nil || res.TimedOut || res.ExitCode != 0 {
		t.Fatalf("err=%v res=%+v", err, res)
	}
	if got := strings.TrimSpace(string(res.Stdout)); got != "done" {
		t.Errorf("stdout = %q", got)
	}
	if d := time.Since(start); d > 5*time.Second {
		t.Errorf("Run took %s; it waited for the background child", d)
	}
}

// Background processes started by a command must not outlive it.
func TestRunStopsLeftoverBackgroundProcesses(t *testing.T) {
	res, err := Run(context.Background(), shSpec(t, "sleep 300 >/dev/null 2>&1 & echo $!"))
	if err != nil {
		t.Fatalf("err=%v res=%+v", err, res)
	}
	pid, err := strconv.Atoi(strings.TrimSpace(string(res.Stdout)))
	if err != nil {
		t.Fatalf("pid: %v (%q)", err, res.Stdout)
	}
	deadline := time.Now().Add(3 * time.Second)
	for time.Now().Before(deadline) {
		if syscall.Kill(pid, 0) != nil {
			return // gone
		}
		time.Sleep(50 * time.Millisecond)
	}
	_ = syscall.Kill(pid, syscall.SIGKILL)
	t.Fatalf("background process %d survived Run", pid)
}

func TestStreamReturnsWhenMainProcessExits(t *testing.T) {
	var lines []string
	start := time.Now()
	_, err := Stream(context.Background(), shSpec(t, "sleep 30 & echo a; echo b"), func(l []byte, _ bool) {
		lines = append(lines, string(l))
	})
	if err != nil || strings.Join(lines, ",") != "a,b" {
		t.Fatalf("err=%v lines=%v", err, lines)
	}
	if d := time.Since(start); d > 5*time.Second {
		t.Errorf("Stream took %s", d)
	}
}

// A deadline that passes while the output of a process that already exited
// successfully is still being collected is not a timeout.
func TestRunDeadlineAfterCleanExitIsNotTimeout(t *testing.T) {
	s := shSpec(t, "(trap '' TERM; sleep 30) & echo done; exit 0")
	s.Timeout = 200 * time.Millisecond
	s.KillGrace = 800 * time.Millisecond
	res, err := Run(context.Background(), s)
	if err != nil || res.TimedOut || res.ExitCode != 0 {
		t.Fatalf("err=%v res=%+v", err, res)
	}
	if got := strings.TrimSpace(string(res.Stdout)); got != "done" {
		t.Errorf("stdout = %q", got)
	}
}

// The SIGKILL escalation scheduled by a timeout must not outlive the run:
// by then the group ID may belong to an unrelated process group.
func TestTerminateEscalationStoppedOnRelease(t *testing.T) {
	sh, err := exec.LookPath("sh")
	if err != nil {
		t.Skip("sh not installed")
	}
	cmd := exec.Command(sh, "-c", "sleep 30")
	g := newProcGroup()
	g.prepare(cmd)
	if err := cmd.Start(); err != nil {
		t.Fatal(err)
	}
	if err := g.started(cmd); err != nil {
		t.Fatal(err)
	}
	_ = g.terminate(cmd, time.Hour)
	_ = cmd.Wait()
	if !g.pendingKill() {
		t.Fatal("expected a pending SIGKILL escalation")
	}
	g.release(cmd)
	if g.pendingKill() {
		t.Fatal("SIGKILL escalation still pending after release")
	}
	if g.killTimer.Stop() {
		t.Fatal("kill timer was not stopped")
	}
	// Signalling after release is a no-op.
	g.stopLeftovers(cmd, true)
	_ = g.terminate(cmd, time.Millisecond)
	if g.killTimer.Stop() {
		t.Fatal("terminate after release scheduled a kill")
	}
}
