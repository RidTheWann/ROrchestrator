package cli

import (
	"context"
	"fmt"
	"os"
	"os/signal"
	"sync"
	"syscall"
	"time"

	"golang.org/x/term"
)

// interactiveExitGrace is how long interactive mode may take to return after
// a termination signal cancelled it before the process exits anyway (a REPL
// blocked reading the terminal must not keep the process alive until
// SIGKILL).
var interactiveExitGrace = 3 * time.Second

// forceExit ends the process when a command does not return after a
// termination signal (a variable so tests can observe it).
var forceExit = os.Exit

// signalExitCode is the conventional exit code for a termination signal.
func signalExitCode(sig os.Signal) int {
	if sig == syscall.SIGTERM {
		return ExitTerminated
	}
	return ExitInterrupted
}

// notifySignals returns a context cancelled by the first of sigs. After
// that, a second signal, or grace (when > 0) passing without the returned
// stop being called, forces the exit: restore (when set) runs first, then the
// process exits with 130 (interrupt) or 143 (SIGTERM). stop releases the
// signals and must be called when the command returns.
func (a *App) notifySignals(grace time.Duration, restore func(), sigs ...os.Signal) (context.Context, func()) {
	ch := make(chan os.Signal, 2)
	signal.Notify(ch, sigs...)
	return a.guardSignals(ch, grace, restore, func() { signal.Stop(ch) })
}

// guardSignals implements notifySignals for signals delivered on ch;
// release is called once by stop.
func (a *App) guardSignals(ch <-chan os.Signal, grace time.Duration, restore, release func()) (context.Context, func()) {
	ctx, cancel := context.WithCancel(context.Background())
	done := make(chan struct{})
	go func() {
		var sig os.Signal
		select {
		case sig = <-ch:
		case <-done:
			return
		}
		code := signalExitCode(sig)
		a.sigCode.CompareAndSwap(0, int32(code))
		cancel()
		var expired <-chan time.Time
		if grace > 0 {
			t := time.NewTimer(grace)
			defer t.Stop()
			expired = t.C
		}
		select {
		case <-done:
			return
		case <-ch:
		case <-expired:
		}
		if restore != nil {
			restore()
		}
		fmt.Fprintln(a.Stderr, "\nerror: interrupted; exiting without waiting for cleanup")
		forceExit(code)
	}()
	var once sync.Once
	stop := func() {
		once.Do(func() {
			release()
			close(done)
			cancel()
		})
	}
	return ctx, stop
}

// interactiveSignalContext is notifySignals for interactive mode: SIGTERM
// cancels the REPL (os.Interrupt is handled by the REPL per prompt and task),
// and if the REPL has not returned after interactiveExitGrace the terminal
// state saved now is restored before the forced exit, so a REPL stuck in raw
// mode does not leave the terminal without echo.
func (a *App) interactiveSignalContext() (context.Context, func()) {
	return a.notifySignals(interactiveExitGrace, a.terminalRestorer(), syscall.SIGTERM)
}

// terminalRestorer saves the state of the standard input terminal and
// returns a function that restores it, or nil when stdin is not a terminal.
func (a *App) terminalRestorer() func() {
	if a.Stdin == nil || a.StdinReader != nil {
		return nil
	}
	fd := int(a.Stdin.Fd())
	if !term.IsTerminal(fd) {
		return nil
	}
	st, err := term.GetState(fd)
	if err != nil {
		return nil
	}
	return func() { _ = term.Restore(fd, st) }
}
