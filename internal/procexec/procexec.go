// Package procexec runs external programs safely: arguments are passed as an
// argv slice (never through a shell), stdout and stderr are captured
// separately with size bounds, and processes are terminated as a group on
// timeout or cancellation.
package procexec

import (
	"bufio"
	"bytes"
	"context"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"sync"
	"sync/atomic"
	"time"
)

// Spec describes a process to run.
type Spec struct {
	// Path is the executable path (resolved with exec.LookPath by callers).
	Path string
	// Args are the arguments, excluding argv[0].
	Args []string
	// Dir is the working directory.
	Dir string
	// Env, when non-nil, replaces the inherited environment.
	Env []string
	// Stdin is connected to the process; nil means an empty stdin.
	Stdin io.Reader
	// Timeout bounds the total run time; zero means no timeout.
	Timeout time.Duration
	// KillGrace is the time between SIGTERM and SIGKILL. Default 5s.
	KillGrace time.Duration
	// MaxStdout bounds captured stdout for Run (default 8 MiB). Stream does
	// not capture stdout.
	MaxStdout int
	// MaxStderr bounds captured stderr; the tail is kept (default 256 KiB).
	MaxStderr int
	// MaxLine bounds a single streamed stdout line (default 64 MiB). Longer
	// lines are truncated and flagged.
	MaxLine int
}

// Result describes a finished process.
type Result struct {
	ExitCode        int
	Stdout          []byte
	Stderr          []byte
	StdoutTruncated bool
	StderrTruncated bool
	Duration        time.Duration
	TimedOut        bool
	Canceled        bool
	// Signal names the signal that terminated the process (for example
	// "SIGABRT"), or "" when it exited normally. Always "" on Windows.
	Signal string
}

// ErrTimeout is returned when the process exceeded Spec.Timeout.
var ErrTimeout = errors.New("process timed out")

func (s *Spec) defaults() {
	if s.KillGrace <= 0 {
		s.KillGrace = 5 * time.Second
	}
	if s.MaxStdout <= 0 {
		s.MaxStdout = 8 << 20
	}
	if s.MaxStderr <= 0 {
		s.MaxStderr = 256 << 10
	}
	if s.MaxLine <= 0 {
		s.MaxLine = 64 << 20
	}
}

// Run executes the process to completion and captures its output.
func Run(ctx context.Context, spec Spec) (Result, error) {
	spec.defaults()
	out := &tailBuffer{max: spec.MaxStdout, keepHead: true}
	res, err := run(ctx, spec, func(stdout io.Reader) error {
		_, err := io.Copy(out, stdout)
		return err
	})
	res.Stdout, res.StdoutTruncated = out.snapshot()
	return res, err
}

// Stream executes the process and invokes onLine for every stdout line
// (without the trailing newline). onLine is called from a single goroutine.
// If a line exceeds MaxLine it is truncated and truncated=true is passed.
func Stream(ctx context.Context, spec Spec, onLine func(line []byte, truncated bool)) (Result, error) {
	spec.defaults()
	return run(ctx, spec, func(stdout io.Reader) error {
		return readLines(stdout, spec.MaxLine, onLine)
	})
}

func run(ctx context.Context, spec Spec, consume func(io.Reader) error) (Result, error) {
	if spec.Path == "" {
		return Result{ExitCode: -1}, fmt.Errorf("procexec: empty executable path")
	}
	runCtx := ctx
	var cancel context.CancelFunc
	if spec.Timeout > 0 {
		runCtx, cancel = context.WithTimeout(ctx, spec.Timeout)
	} else {
		runCtx, cancel = context.WithCancel(ctx)
	}
	defer cancel()

	cmd := exec.CommandContext(runCtx, spec.Path, spec.Args...)
	cmd.Dir = spec.Dir
	if spec.Env != nil {
		cmd.Env = spec.Env
	}
	if spec.Stdin != nil {
		cmd.Stdin = spec.Stdin
	}
	grp := newProcGroup()
	grp.prepare(cmd)
	// interrupted records that the run was stopped because ctx ended while
	// the process was still running (os/exec calls Cancel only then). A
	// deadline that passes after the process exited on its own is not a
	// timeout.
	var interrupted atomic.Bool
	cmd.Cancel = func() error {
		interrupted.Store(true)
		return grp.terminate(cmd, spec.KillGrace)
	}
	cmd.WaitDelay = spec.KillGrace + 2*time.Second

	// Pipes are created here rather than with StdoutPipe so that Wait returns
	// as soon as the process itself exits. A background child that inherited
	// stdout/stderr must not keep Run waiting until the timeout.
	outR, outW, err := os.Pipe()
	if err != nil {
		return Result{ExitCode: -1}, err
	}
	errR, errW, err := os.Pipe()
	if err != nil {
		outR.Close()
		outW.Close()
		return Result{ExitCode: -1}, err
	}
	cmd.Stdout, cmd.Stderr = outW, errW
	start := time.Now()
	startErr := cmd.Start()
	// The child holds its own copies of the write ends.
	outW.Close()
	errW.Close()
	if startErr != nil {
		outR.Close()
		errR.Close()
		grp.release(cmd)
		return Result{ExitCode: -1}, fmt.Errorf("start %s: %w", spec.Path, startErr)
	}
	defer grp.release(cmd)
	if err := grp.started(cmd); err != nil {
		_ = cmd.Process.Kill()
		_ = cmd.Wait()
		outR.Close()
		errR.Close()
		return Result{ExitCode: -1}, fmt.Errorf("start %s: %w", spec.Path, err)
	}

	stderr := &tailBuffer{max: spec.MaxStderr}
	var consumeErr error
	outDone, errDone := make(chan struct{}), make(chan struct{})
	go func() {
		defer close(outDone)
		consumeErr = consume(outR)
		if consumeErr != nil {
			// Drain so the child never blocks on a full pipe.
			_, _ = io.Copy(io.Discard, outR)
		}
	}()
	go func() {
		defer close(errDone)
		_, _ = io.Copy(stderr, errR)
	}()

	waitErr := cmd.Wait()
	// Stop whatever the process left running in its group (background
	// children), then collect the rest of the output. A child that ignores
	// SIGTERM is killed; if the output still does not end, stop reading.
	grp.stopLeftovers(cmd, false)
	readersDone := waitDone(spec.KillGrace, outDone, errDone)
	if !readersDone {
		grp.stopLeftovers(cmd, true)
		readersDone = waitDone(2*time.Second, outDone, errDone)
	}
	if !readersDone {
		// Something outside the process tree still holds the output open.
		// Closing unblocks the readers on Unix; a synchronous pipe read on
		// Windows needs its pending I/O cancelled first.
		abortPipeRead(outR)
		abortPipeRead(errR)
	}
	outR.Close()
	errR.Close()
	if !readersDone {
		readersDone = waitDone(2*time.Second, outDone, errDone)
	}
	stderrBytes, stderrTruncated := stderr.snapshot()
	res := Result{
		Duration:        time.Since(start),
		Stderr:          stderrBytes,
		StderrTruncated: stderrTruncated,
		ExitCode:        exitCode(cmd, waitErr),
		Signal:          termSignal(cmd),
	}
	switch {
	case !interrupted.Load():
		// The process finished on its own, even if a context ended while
		// the remaining output was being collected.
	case errors.Is(runCtx.Err(), context.DeadlineExceeded) && ctx.Err() == nil:
		res.TimedOut = true
		return res, fmt.Errorf("%w after %s", ErrTimeout, spec.Timeout)
	case ctx.Err() != nil:
		res.Canceled = true
		return res, ctx.Err()
	}
	if !readersDone {
		return res, fmt.Errorf("read stdout: output still open after the process exited")
	}
	if consumeErr != nil && !errors.Is(consumeErr, io.EOF) {
		return res, fmt.Errorf("read stdout: %w", consumeErr)
	}
	var exitErr *exec.ExitError
	if waitErr != nil && !errors.As(waitErr, &exitErr) && !errors.Is(waitErr, exec.ErrWaitDelay) {
		return res, waitErr
	}
	return res, nil
}

// waitDone reports whether all channels closed within d.
func waitDone(d time.Duration, chans ...chan struct{}) bool {
	timer := time.NewTimer(d)
	defer timer.Stop()
	for _, c := range chans {
		select {
		case <-c:
		case <-timer.C:
			return false
		}
	}
	return true
}

func exitCode(cmd *exec.Cmd, err error) int {
	if cmd.ProcessState != nil {
		return cmd.ProcessState.ExitCode()
	}
	if err != nil {
		return -1
	}
	return 0
}

// readLines reads newline-delimited records without an upper bound on memory
// beyond max per line.
func readLines(r io.Reader, max int, fn func([]byte, bool)) error {
	br := bufio.NewReaderSize(r, 64<<10)
	var buf []byte
	truncated := false
	for {
		chunk, err := br.ReadSlice('\n')
		if len(chunk) > 0 {
			if len(buf)+len(chunk) > max {
				room := max - len(buf)
				if room > 0 {
					buf = append(buf, chunk[:room]...)
				}
				truncated = true
			} else {
				buf = append(buf, chunk...)
			}
		}
		switch {
		case err == nil:
			fn(bytes.TrimRight(buf, "\r\n"), truncated)
			buf, truncated = buf[:0], false
		case errors.Is(err, bufio.ErrBufferFull):
			continue
		case errors.Is(err, io.EOF):
			if len(buf) > 0 {
				fn(bytes.TrimRight(buf, "\r\n"), truncated)
			}
			return nil
		default:
			return err
		}
	}
}

// tailBuffer is a size-bounded writer. With keepHead it keeps the first max
// bytes; otherwise it keeps the last max bytes (useful for stderr where the
// final error is what matters) in a fixed-size ring, so a process that
// writes far more than max costs no more than max bytes of memory and no
// reallocation per write.
type tailBuffer struct {
	mu        sync.Mutex
	buf       []byte // keepHead: the head; otherwise the ring (len <= max)
	start     int    // ring only: index of the oldest byte once len(buf) == max
	max       int
	keepHead  bool
	truncated bool
}

// snapshot returns a copy of the buffer and whether it was truncated.
func (t *tailBuffer) snapshot() ([]byte, bool) {
	t.mu.Lock()
	defer t.mu.Unlock()
	return t.ordered(), t.truncated
}

// ordered returns a copy of the kept bytes, oldest first. t.mu must be held.
func (t *tailBuffer) ordered() []byte {
	if t.keepHead || len(t.buf) < t.max || t.start == 0 {
		return append([]byte(nil), t.buf...)
	}
	out := make([]byte, 0, len(t.buf))
	out = append(out, t.buf[t.start:]...)
	return append(out, t.buf[:t.start]...)
}

func (t *tailBuffer) Write(p []byte) (int, error) {
	t.mu.Lock()
	defer t.mu.Unlock()
	n := len(p)
	if t.keepHead {
		room := t.max - len(t.buf)
		if room <= 0 {
			t.truncated = t.truncated || n > 0
			return n, nil
		}
		if len(p) > room {
			p = p[:room]
			t.truncated = true
		}
		t.buf = append(t.buf, p...)
		return n, nil
	}
	if n == 0 {
		return 0, nil
	}
	if t.max <= 0 {
		t.truncated = true
		return n, nil
	}
	if len(p) >= t.max {
		// Only the end of p survives.
		t.truncated = t.truncated || len(t.buf) > 0 || len(p) > t.max
		if cap(t.buf) < t.max {
			t.buf = make([]byte, t.max)
		}
		t.buf = t.buf[:t.max]
		copy(t.buf, p[len(p)-t.max:])
		t.start = 0
		return n, nil
	}
	if room := t.max - len(t.buf); room > 0 {
		// Still filling up.
		if len(p) <= room {
			t.buf = append(t.buf, p...)
			return n, nil
		}
		t.buf = append(t.buf, p[:room]...)
		p = p[room:]
		t.start = 0
	}
	// Full: overwrite the oldest bytes.
	t.truncated = true
	c := copy(t.buf[t.start:], p)
	copy(t.buf, p[c:])
	t.start = (t.start + len(p)) % t.max
	return n, nil
}

func (t *tailBuffer) Bytes() []byte {
	t.mu.Lock()
	defer t.mu.Unlock()
	return t.ordered()
}
