package procexec

import (
	"context"
	"errors"
	"fmt"
	"io"
	"os/exec"
	"time"
)

// InteractiveSpec describes a program that talks to the user directly, such
// as a provider's native sign-in flow. Its output is never captured, so an
// authorization code or URL it prints cannot end up in ROrchestrator's logs.
type InteractiveSpec struct {
	Path    string
	Args    []string
	Dir     string
	Env     []string // nil inherits; otherwise replaces the environment
	Stdin   io.Reader
	Stdout  io.Writer
	Stderr  io.Writer
	Timeout time.Duration
}

// RunInteractive runs spec attached to the given terminal streams and
// returns its exit code. The process is not put in its own process group so
// that terminal signals (Ctrl+C) reach it the way they reach any foreground
// program; ctx cancellation still stops it.
func RunInteractive(ctx context.Context, spec InteractiveSpec) (int, error) {
	if spec.Path == "" {
		return -1, errors.New("procexec: empty executable path")
	}
	if spec.Timeout > 0 {
		var cancel context.CancelFunc
		ctx, cancel = context.WithTimeout(ctx, spec.Timeout)
		defer cancel()
	}
	cmd := exec.CommandContext(ctx, spec.Path, spec.Args...)
	cmd.Dir = spec.Dir
	if spec.Env != nil {
		cmd.Env = spec.Env
	}
	cmd.Stdin, cmd.Stdout, cmd.Stderr = spec.Stdin, spec.Stdout, spec.Stderr
	cmd.WaitDelay = 5 * time.Second
	err := cmd.Run()
	code := -1
	if cmd.ProcessState != nil {
		code = cmd.ProcessState.ExitCode()
	}
	if ctx.Err() != nil {
		return code, ctx.Err()
	}
	var exitErr *exec.ExitError
	if err != nil && !errors.As(err, &exitErr) {
		return code, fmt.Errorf("run %s: %w", spec.Path, err)
	}
	return code, nil
}
