package cli

import (
	"bytes"
	"context"
	"errors"
	"os"
	"syscall"
	"testing"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/ui"
)

func stubForceExit(t *testing.T) <-chan int {
	t.Helper()
	exits := make(chan int, 1)
	forceExit = func(code int) { exits <- code }
	t.Cleanup(func() { forceExit = os.Exit })
	return exits
}

func TestSignalCancelsThenForcesExitAfterGrace(t *testing.T) {
	exits := stubForceExit(t)
	var errb bytes.Buffer
	a := &App{Stderr: &errb}
	ch := make(chan os.Signal, 2)
	restored := make(chan struct{}, 1)
	ctx, stop := a.guardSignals(ch, 50*time.Millisecond, func() { restored <- struct{}{} }, func() {})
	defer stop()

	ch <- syscall.SIGTERM
	select {
	case <-ctx.Done():
	case <-time.After(5 * time.Second):
		t.Fatal("SIGTERM did not cancel the context")
	}
	select {
	case code := <-exits:
		if code != ExitTerminated {
			t.Fatalf("forced exit code = %d, want %d", code, ExitTerminated)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("no forced exit after the grace period")
	}
	select {
	case <-restored:
	default:
		t.Fatal("terminal state was not restored before the forced exit")
	}
}

func TestSecondSignalForcesExit(t *testing.T) {
	exits := stubForceExit(t)
	a := &App{Stderr: &bytes.Buffer{}}
	ch := make(chan os.Signal, 2)
	ctx, stop := a.guardSignals(ch, 0, nil, func() {})
	defer stop()
	ch <- os.Interrupt
	<-ctx.Done()
	select {
	case code := <-exits:
		t.Fatalf("forced exit (%d) after a single signal without grace", code)
	case <-time.After(50 * time.Millisecond):
	}
	ch <- os.Interrupt
	select {
	case code := <-exits:
		if code != ExitInterrupted {
			t.Fatalf("code = %d, want %d", code, ExitInterrupted)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("second signal did not force the exit")
	}
}

func TestStopBeforeGraceDoesNotForceExit(t *testing.T) {
	exits := stubForceExit(t)
	a := &App{Stderr: &bytes.Buffer{}}
	ch := make(chan os.Signal, 2)
	released := false
	ctx, stop := a.guardSignals(ch, 100*time.Millisecond, nil, func() { released = true })
	ch <- syscall.SIGTERM
	<-ctx.Done()
	stop()
	stop() // idempotent
	if !released {
		t.Fatal("stop did not release the signals")
	}
	select {
	case code := <-exits:
		t.Fatalf("forced exit (%d) although the command returned", code)
	case <-time.After(250 * time.Millisecond):
	}
	// The exit code reflects the signal.
	var errb bytes.Buffer
	a.errOut = ui.New(&errb, "never")
	if code := a.exitCode(ctx, errors.New("cancelled")); code != ExitTerminated || !bytes.Contains(errb.Bytes(), []byte("terminated")) {
		t.Fatalf("exitCode = %d (%q), want %d", code, errb.String(), ExitTerminated)
	}
	b := &App{errOut: ui.New(&bytes.Buffer{}, "never")}
	cctx, cancel := context.WithCancel(context.Background())
	cancel()
	if code := b.exitCode(cctx, errors.New("cancelled")); code != ExitInterrupted {
		t.Fatalf("exitCode without a recorded signal = %d, want %d", code, ExitInterrupted)
	}
}

func TestShortIDIsRuneSafe(t *testing.T) {
	cases := map[string]string{
		"short":            "short",
		"0123456789abc":    "0123456789abc",
		"0123456789abcdef": "0123456789abc…",
		"ééééééééééééééé":  "ééééééééééééé…",
		"日本語日本語日本語日本語日本語": "日本語日本語日本語日本語日…",
	}
	for in, want := range cases {
		if got := shortID(in); got != want {
			t.Errorf("shortID(%q) = %q, want %q", in, got, want)
		}
	}
}
