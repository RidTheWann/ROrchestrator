//go:build !windows

package repl

import (
	"os"
	"os/signal"

	"golang.org/x/sys/unix"
)

// resizeWatch tells the editor that the terminal was resized (SIGWINCH), so
// it can redraw the input box at the new width instead of leaving the old
// drawing behind.
type resizeWatch struct {
	c chan os.Signal
}

func newResizeWatch(func() int) *resizeWatch {
	w := &resizeWatch{c: make(chan os.Signal, 1)}
	signal.Notify(w.c, unix.SIGWINCH)
	return w
}

// resized reports whether a resize happened since the last call.
func (w *resizeWatch) resized() bool {
	select {
	case <-w.c:
		return true
	default:
		return false
	}
}

func (w *resizeWatch) stop() { signal.Stop(w.c) }
