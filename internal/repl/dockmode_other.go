//go:build !windows && !linux && !darwin && !dragonfly && !freebsd && !netbsd && !openbsd

package repl

import (
	"errors"
	"os"
	"time"
)

// setDockInputMode is not available here: the box is shown while a task
// runs, but typing waits for the prompt.
func setDockInputMode(*os.File) (func(), error) {
	return nil, errors.New("key-at-a-time input is not supported on this system")
}

func dockKeyReady(*os.File, time.Duration) bool { return false }
