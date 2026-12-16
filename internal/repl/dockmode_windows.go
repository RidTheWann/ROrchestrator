//go:build windows

package repl

import (
	"os"
	"time"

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

// dockKeyReady reports whether a typed character is waiting, within
// timeout (see consoleCharReady).
func dockKeyReady(f *os.File, timeout time.Duration) bool {
	return consoleCharReady(f, timeout, false)
}
