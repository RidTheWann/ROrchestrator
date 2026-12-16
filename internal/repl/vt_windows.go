//go:build windows

package repl

import (
	"os"
	"time"
	"unsafe"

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

// stdinHasPendingInput reports whether a typed character is waiting within
// timeout, so a standalone Escape keypress does not block indefinitely.
// WaitForSingleObject alone is signalled by key releases (letting go of Esc),
// focus and mouse events too; those are taken out of the queue here (see
// consoleCharReady) so the read that follows never blocks on them.
func stdinHasPendingInput(f *os.File, timeout time.Duration) bool {
	return consoleCharReady(f, timeout, false)
}

// waitForInput waits up to timeout for a typed character. When the console
// cannot be queried it reports true, so the caller falls back to a blocking
// read instead of spinning.
func waitForInput(f *os.File, timeout time.Duration) bool {
	if f == nil {
		return true
	}
	return consoleCharReady(f, timeout, true)
}

// inputRecord is the console INPUT_RECORD with its KEY_EVENT_RECORD.
type inputRecord struct {
	EventType       uint16
	_               uint16
	KeyDown         int32
	RepeatCount     uint16
	VirtualKeyCode  uint16
	VirtualScanCode uint16
	UnicodeChar     uint16
	ControlKeyState uint32
}

const keyEvent = 0x0001

var (
	kernel32              = windows.NewLazySystemDLL("kernel32.dll")
	procPeekConsoleInputW = kernel32.NewProc("PeekConsoleInputW")
	procReadConsoleInputW = kernel32.NewProc("ReadConsoleInputW")
)

// consoleCharReady reports whether a typed character (a key-down event that
// carries one) is waiting, within timeout. Console events that carry no
// character (key releases, focus, mouse and buffer-size events, bare
// modifier keys) are taken out of the queue, so that reading never blocks on
// them. onError is returned when the console cannot be queried.
func consoleCharReady(f *os.File, timeout time.Duration, onError bool) bool {
	if f == nil {
		return false
	}
	h := windows.Handle(f.Fd())
	deadline := time.Now().Add(timeout)
	for {
		var rec inputRecord
		var n uint32
		r, _, _ := procPeekConsoleInputW.Call(uintptr(h), uintptr(unsafe.Pointer(&rec)), 1, uintptr(unsafe.Pointer(&n)))
		if r == 0 {
			return onError
		}
		if n == 0 {
			rem := time.Until(deadline)
			if rem <= 0 {
				return false
			}
			ev, err := windows.WaitForSingleObject(h, uint32(rem.Milliseconds())+1)
			if err != nil {
				return onError
			}
			if ev != windows.WAIT_OBJECT_0 {
				return false
			}
			continue
		}
		if rec.EventType == keyEvent && rec.KeyDown != 0 && rec.UnicodeChar != 0 {
			return true
		}
		r, _, _ = procReadConsoleInputW.Call(uintptr(h), uintptr(unsafe.Pointer(&rec)), 1, uintptr(unsafe.Pointer(&n)))
		if r == 0 {
			return onError
		}
	}
}
