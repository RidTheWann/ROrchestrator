//go:build darwin || dragonfly || freebsd || linux || netbsd || openbsd || solaris

package fsutil

import (
	"errors"
	"os"

	"golang.org/x/sys/unix"
)

const haveOSLock = true

// tryLockFile takes a non-blocking exclusive flock on f. It reports false
// when another open file description holds the lock.
func tryLockFile(f *os.File) (bool, error) {
	for {
		err := unix.Flock(int(f.Fd()), unix.LOCK_EX|unix.LOCK_NB)
		switch {
		case err == nil:
			return true, nil
		case errors.Is(err, unix.EINTR):
			continue
		case errors.Is(err, unix.EWOULDBLOCK), errors.Is(err, unix.EAGAIN):
			return false, nil
		default:
			return false, err
		}
	}
}

func unlockFile(f *os.File) error {
	return unix.Flock(int(f.Fd()), unix.LOCK_UN)
}
