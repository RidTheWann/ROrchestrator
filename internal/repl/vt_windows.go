//go:build windows

package repl

import (
	"os"
	"time"

	"golang.org/x/sys/windows"
)

// enableVTOutput enables ENABLE_VIRTUAL_TERMINAL_PROCESSING on Windows console
// stdout so ANSI/VT cursor and color sequences render cleanly in PowerShell 5.1,
// legacy ConHost, and Windows Terminal. Returns a restore callback.
func enableVTOutput(f *os.File) func() {
	if f == nil {
		return func() {}
	}
	h := windows.Handle(f.Fd())
	var orig uint32
	if err := windows.GetConsoleMode(h, &orig); err != nil {
		return func() {}
	}
	if orig&windows.ENABLE_VIRTUAL_TERMINAL_PROCESSING != 0 {
		return func() {}
	}
	if err := windows.SetConsoleMode(h, orig|windows.ENABLE_VIRTUAL_TERMINAL_PROCESSING); err != nil {
		return func() {}
	}
	return func() {
		_ = windows.SetConsoleMode(h, orig)
	}
}

// stdinHasPendingInput reports whether console input has pending events within
// timeout so a standalone Escape keypress does not block indefinitely.
func stdinHasPendingInput(f *os.File, timeout time.Duration) bool {
	if f == nil {
		return false
	}
	ms := uint32(timeout.Milliseconds())
	if ms == 0 {
		ms = 1
	}
	ev, err := windows.WaitForSingleObject(windows.Handle(f.Fd()), ms)
	return err == nil && ev == windows.WAIT_OBJECT_0
}
