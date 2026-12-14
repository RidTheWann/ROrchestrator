//go:build !windows

package repl

import (
	"errors"
	"os"
	"syscall"
	"time"

	"golang.org/x/sys/unix"
)

// enableVTOutput is a no-op on Unix terminals, which natively process ANSI/VT
// escape sequences.
func enableVTOutput(_ *os.File) func() {
	return func() {}
}

// stdinHasPendingInput reports whether f has bytes ready to read within
// timeout, without spawning a goroutine that could race on os.Stdin after
// returning to a child process.
func stdinHasPendingInput(f *os.File, timeout time.Duration) bool {
	if f == nil {
		return false
	}
	deadline := time.Now().Add(timeout)
	for {
		rem := time.Until(deadline)
		if rem <= 0 {
			return false
		}
		ms := int(rem.Milliseconds())
		if ms < 1 {
			ms = 1
		}
		fds := []unix.PollFd{{
			Fd:     int32(f.Fd()),
			Events: unix.POLLIN,
		}}
		n, err := unix.Poll(fds, ms)
		if errors.Is(err, syscall.EINTR) {
			continue
		}
		if err != nil || n <= 0 {
			return false
		}
		return fds[0].Revents&(unix.POLLIN|unix.POLLHUP) != 0
	}
}
