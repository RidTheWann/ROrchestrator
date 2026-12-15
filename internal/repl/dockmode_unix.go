//go:build linux || darwin || dragonfly || freebsd || netbsd || openbsd

package repl

import (
	"os"
	"time"

	"golang.org/x/sys/unix"
)

// setDockInputMode makes the terminal deliver keys one at a time without
// echoing them, while it keeps output processing and Ctrl+C (which still
// stops the task through SIGINT). It returns what restores the terminal.
func setDockInputMode(f *os.File) (func(), error) {
	fd := int(f.Fd())
	old, err := unix.IoctlGetTermios(fd, ioctlGetTermios)
	if err != nil {
		return nil, err
	}
	t := *old
	t.Lflag &^= unix.ICANON | unix.ECHO
	t.Cc[unix.VMIN], t.Cc[unix.VTIME] = 1, 0
	if err := unix.IoctlSetTermios(fd, ioctlSetTermios, &t); err != nil {
		return nil, err
	}
	return func() { _ = unix.IoctlSetTermios(fd, ioctlSetTermios, old) }, nil
}

// dockKeyReady reports whether typed input is waiting, within timeout.
func dockKeyReady(f *os.File, timeout time.Duration) bool {
	return stdinHasPendingInput(f, timeout)
}
