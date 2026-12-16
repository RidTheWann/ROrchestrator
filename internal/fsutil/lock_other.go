//go:build !(darwin || dragonfly || freebsd || linux || netbsd || openbsd || solaris || windows)

package fsutil

import (
	"errors"
	"os"
)

// haveOSLock is false here: Lock uses lockExcl.
const haveOSLock = false

func tryLockFile(*os.File) (bool, error) {
	return false, errors.New("no OS file lock on this platform")
}

func unlockFile(*os.File) error { return nil }
