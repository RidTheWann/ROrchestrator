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
	"os/exec"
	"sync"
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
	res.Stdout = out.Bytes()
	res.StdoutTruncated = out.truncated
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
	setProcessGroup(cmd)
	cmd.Cancel = func() error { return terminateGroup(cmd, spec.KillGrace) }
	cmd.WaitDelay = spec.KillGrace + 2*time.Second

	stderr := &tailBuffer{max: spec.MaxStderr}
	cmd.Stderr = stderr
	stdout, err := cmd.StdoutPipe()
	if err != nil {
		return Result{ExitCode: -1}, err
	}
	start := time.Now()
	if err := cmd.Start(); err != nil {
		return Result{ExitCode: -1}, fmt.Errorf("start %s: %w", spec.Path, err)
	}
	consumeErr := consume(stdout)
	if consumeErr != nil {
		// Drain so the child never blocks on a full pipe.
		_, _ = io.Copy(io.Discard, stdout)
	}
	waitErr := cmd.Wait()
	res := Result{
		Duration:        time.Since(start),
		Stderr:          stderr.Bytes(),
		StderrTruncated: stderr.truncated,
		ExitCode:        exitCode(cmd, waitErr),
	}
	switch {
	case errors.Is(runCtx.Err(), context.DeadlineExceeded) && ctx.Err() == nil:
		res.TimedOut = true
		return res, fmt.Errorf("%w after %s", ErrTimeout, spec.Timeout)
	case ctx.Err() != nil:
		res.Canceled = true
		return res, ctx.Err()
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
// final error is what matters).
type tailBuffer struct {
	mu        sync.Mutex
	buf       []byte
	max       int
	keepHead  bool
	truncated bool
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
	t.buf = append(t.buf, p...)
	if len(t.buf) > t.max {
		t.buf = append([]byte(nil), t.buf[len(t.buf)-t.max:]...)
		t.truncated = true
	}
	return n, nil
}

func (t *tailBuffer) Bytes() []byte {
	t.mu.Lock()
	defer t.mu.Unlock()
	return append([]byte(nil), t.buf...)
}
