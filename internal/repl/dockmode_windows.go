//go:build windows

package repl

import (
	"os"
	"time"
	"unsafe"

	"golang.org/x/sys/windows"
)

// setDockInputMode makes the console deliver keys one at a time without
// echoing them. Ctrl+C keeps stopping the task (processed input stays on).
func setDockInputMode(f *os.File) (func(), error) {
	h := windows.Handle(f.Fd())
	var old uint32
	if err := windows.GetConsoleMode(h, &old); err != nil {
		return nil, err
	}
	mode := old &^ (windows.ENABLE_LINE_INPUT | windows.ENABLE_ECHO_INPUT)
	if err := windows.SetConsoleMode(h, mode); err != nil {
		return nil, err
	}
	return func() { _ = windows.SetConsoleMode(h, old) }, nil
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

// dockKeyReady reports whether a typed character is waiting, within
// timeout. Console events that carry no character (key releases, arrows,
// focus and mouse events) are taken out of the queue, so that reading never
// blocks on them.
func dockKeyReady(f *os.File, timeout time.Duration) bool {
	h := windows.Handle(f.Fd())
	deadline := time.Now().Add(timeout)
	for {
		var rec inputRecord
		var n uint32
		r, _, _ := procPeekConsoleInputW.Call(uintptr(h), uintptr(unsafe.Pointer(&rec)), 1, uintptr(unsafe.Pointer(&n)))
		if r == 0 {
			return false
		}
		if n == 0 {
			rem := time.Until(deadline)
			if rem <= 0 {
				return false
			}
			ev, err := windows.WaitForSingleObject(h, uint32(rem.Milliseconds())+1)
			if err != nil || ev != windows.WAIT_OBJECT_0 {
				return false
			}
			continue
		}
		if rec.EventType == keyEvent && rec.KeyDown != 0 && rec.UnicodeChar != 0 {
			return true
		}
		r, _, _ = procReadConsoleInputW.Call(uintptr(h), uintptr(unsafe.Pointer(&rec)), 1, uintptr(unsafe.Pointer(&n)))
		if r == 0 {
			return false
		}
	}
}
