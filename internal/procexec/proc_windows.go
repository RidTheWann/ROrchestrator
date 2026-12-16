//go:build windows

package procexec

import (
	"errors"
	"fmt"
	"os"
	"os/exec"
	"sync"
	"syscall"
	"time"
	"unsafe"

	"golang.org/x/sys/windows"
)

// termSignal is always "" on Windows, which has no POSIX signals.
func termSignal(cmd *exec.Cmd) string { return "" }

// procGroup is the Windows Job Object a command runs in. Windows has no
// POSIX process groups; a job is its counterpart: every process the command
// starts is in the job too (unless it explicitly breaks away, which the job
// does not allow), terminating the job stops the whole tree, and
// JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE makes closing the job's last handle
// kill whatever is left, even if ROrchestrator itself dies.
//
// The process is created suspended and only resumed once it is in the job,
// so it cannot start a child that escapes it. If the job cannot be created
// or the process cannot be assigned (for example inside a job that forbids
// nesting on old Windows versions), the command still runs, without the
// job: only the process itself can then be killed.
type procGroup struct {
	mu  sync.Mutex
	job windows.Handle
}

func newProcGroup() *procGroup {
	job, err := windows.CreateJobObject(nil, nil)
	if err != nil {
		return &procGroup{}
	}
	var info windows.JOBOBJECT_EXTENDED_LIMIT_INFORMATION
	info.BasicLimitInformation.LimitFlags = windows.JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
	if _, err := windows.SetInformationJobObject(job, windows.JobObjectExtendedLimitInformation,
		uintptr(unsafe.Pointer(&info)), uint32(unsafe.Sizeof(info))); err != nil {
		_ = windows.CloseHandle(job)
		return &procGroup{}
	}
	return &procGroup{job: job}
}

// prepare creates the process suspended when a job is available, so that
// started can put it in the job before it runs any code.
func (g *procGroup) prepare(cmd *exec.Cmd) {
	if g.job == 0 {
		return
	}
	if cmd.SysProcAttr == nil {
		cmd.SysProcAttr = &syscall.SysProcAttr{}
	}
	cmd.SysProcAttr.CreationFlags |= windows.CREATE_SUSPENDED
}

// started assigns the (suspended) process to the job and resumes it. An
// error means the process could not be resumed: the caller must kill it.
func (g *procGroup) started(cmd *exec.Cmd) error {
	g.mu.Lock()
	defer g.mu.Unlock()
	if g.job == 0 {
		return nil
	}
	pid := uint32(cmd.Process.Pid)
	if err := assignToJob(g.job, pid); err != nil {
		// Run without the job rather than not at all.
		_ = windows.CloseHandle(g.job)
		g.job = 0
	}
	if err := resumeProcess(pid); err != nil {
		return fmt.Errorf("resume process %d: %w", pid, err)
	}
	return nil
}

func assignToJob(job windows.Handle, pid uint32) error {
	h, err := windows.OpenProcess(windows.PROCESS_SET_QUOTA|windows.PROCESS_TERMINATE, false, pid)
	if err != nil {
		return err
	}
	defer windows.CloseHandle(h)
	return windows.AssignProcessToJobObject(job, h)
}

// resumeProcess resumes the threads of a process created with
// CREATE_SUSPENDED (a new process has exactly one, its main thread).
func resumeProcess(pid uint32) error {
	snap, err := windows.CreateToolhelp32Snapshot(windows.TH32CS_SNAPTHREAD, 0)
	if err != nil {
		return err
	}
	defer windows.CloseHandle(snap)
	var te windows.ThreadEntry32
	te.Size = uint32(unsafe.Sizeof(te))
	resumed := 0
	for err = windows.Thread32First(snap, &te); err == nil; err = windows.Thread32Next(snap, &te) {
		if te.OwnerProcessID != pid {
			continue
		}
		th, err := windows.OpenThread(windows.THREAD_SUSPEND_RESUME, false, te.ThreadID)
		if err != nil {
			return err
		}
		_, rerr := windows.ResumeThread(th)
		_ = windows.CloseHandle(th)
		if rerr != nil {
			return rerr
		}
		resumed++
	}
	if resumed == 0 {
		return errors.New("no thread found")
	}
	return nil
}

// terminate stops the whole process tree. Windows has no SIGTERM to send
// first, so grace is not used here (exec's WaitDelay still bounds Wait).
func (g *procGroup) terminate(cmd *exec.Cmd, grace time.Duration) error {
	g.mu.Lock()
	defer g.mu.Unlock()
	if g.job != 0 {
		if err := windows.TerminateJobObject(g.job, 1); err == nil {
			return nil
		}
	}
	if cmd.Process == nil {
		return nil
	}
	return cmd.Process.Kill()
}

// stopLeftovers stops whatever the command left running in its job once
// the command itself has exited, so background children (and the output
// pipes they hold) do not outlive it. Windows has no polite stop signal, so
// kill is not distinguished.
func (g *procGroup) stopLeftovers(cmd *exec.Cmd, kill bool) {
	g.mu.Lock()
	defer g.mu.Unlock()
	if g.job != 0 {
		_ = windows.TerminateJobObject(g.job, 1)
	}
}

// release closes the job; KILL_ON_JOB_CLOSE stops anything still in it.
func (g *procGroup) release(cmd *exec.Cmd) {
	g.mu.Lock()
	defer g.mu.Unlock()
	if g.job != 0 {
		_ = windows.CloseHandle(g.job)
		g.job = 0
	}
}

// abortPipeRead cancels a read blocked on a synchronous pipe handle, which
// closing the file alone does not interrupt on Windows (the handle stays
// open until the pending read returns). It only matters when a process
// outside the job still holds the write end.
func abortPipeRead(f *os.File) {
	_ = windows.CancelIoEx(windows.Handle(f.Fd()), nil)
}
