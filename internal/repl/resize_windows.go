//go:build windows

package repl

// resizeWatch tells the editor that the console was resized. Windows has
// no SIGWINCH: the width is compared each time the editor waits for input.
type resizeWatch struct {
	width func() int
	last  int
}

func newResizeWatch(width func() int) *resizeWatch {
	w := &resizeWatch{width: width}
	if width != nil {
		w.last = width()
	}
	return w
}

// resized reports whether the width changed since the last call.
func (w *resizeWatch) resized() bool {
	if w.width == nil {
		return false
	}
	if c := w.width(); c != w.last {
		w.last = c
		return true
	}
	return false
}

func (w *resizeWatch) stop() {}
