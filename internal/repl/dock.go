package repl

import (
	"bufio"
	"fmt"
	"os"
	"strings"
	"sync"
	"sync/atomic"
	"time"
	"unicode/utf8"

	"github.com/RidTheWann/ROrchestrator/internal/ui"
)

// dock is what stays at the bottom of the terminal while a task runs: the
// activity line, the input box and a hint. Output is printed above it (see
// screen). What is typed meanwhile is kept: Enter queues it as the next
// message, which is sent once the task ends.
type dock struct {
	out    *ui.Printer
	label  atomic.Value // string: the current activity
	start  time.Time
	height func() int
	// footer, when set, is shown under the hint (the token-savings bar).
	footer func() string

	mu    sync.Mutex
	buf   []rune
	queue []string
	// shown and cursorRow describe the last drawing: rows between its first
	// row and the cursor.
	shown     bool
	cursorRow int
	// drawn describes the rows above the cursor (see drawing), so erase
	// finds the first row after a resize.
	drawn drawing

	stop    chan struct{}
	done    sync.WaitGroup
	restore func()
	// partial holds the bytes of a character split across reads.
	partial []byte
}

func newDock(out *ui.Printer, height func() int) *dock {
	d := &dock{out: out, start: time.Now(), height: height, stop: make(chan struct{})}
	d.label.Store("Working")
	return d
}

// setLabel sets the activity shown ("Gathering context").
func (d *dock) setLabel(s string) {
	if s != "" {
		d.label.Store(s)
	}
}

// maxBoxRows is how many rows of typed text the box shows (the last ones).
const maxBoxRows = 3

// draw returns the drawing of the dock for a terminal width cols, starting
// at the beginning of the current row, and leaves the cursor in the box.
// gap puts a blank line above it.
func (d *dock) draw(cols int, gap bool) string {
	d.mu.Lock()
	defer d.mu.Unlock()
	g := d.out.G()
	elapsed := time.Since(d.start)
	frames := g.Spinner
	i := int(elapsed / (120 * time.Millisecond))
	mark := frames[i%len(frames)]
	if i%len(frames) < len(frames)/2 {
		mark = g.Spark
	}
	label, _ := d.label.Load().(string)
	activity := d.out.Orange(mark) + " " + label + "… " +
		d.out.Dim(fmt.Sprintf("· %s · Esc or Ctrl+C to stop", elapsed.Round(time.Second)))
	activity = truncateText(activity, cols-1)

	shown := make([]rune, len(d.buf))
	for i, r := range d.buf {
		if r == '\n' {
			r = '↵'
			if d.out.ASCII() {
				r = '/'
			}
		}
		shown[i] = r
	}
	cw := frameContentWidth(cols)
	content, curRow, curCol := frameContent(d.out.Bold(g.User)+" ", shown, len(shown), cw)
	if len(content) > maxBoxRows {
		cut := len(content) - maxBoxRows
		content, curRow = content[cut:], curRow-cut
	}
	horiz := strings.Repeat(g.H, cw+2)
	lines := []string{activity, d.out.Dim(g.TL + horiz + g.TR)}
	boxTop := 1
	if gap {
		lines = append([]string{""}, lines...)
		boxTop = 2
	}
	for _, c := range content {
		lines = append(lines, d.out.Dim(g.V)+" "+c+" "+d.out.Dim(g.V))
	}
	lines = append(lines, d.out.Dim(g.BL+horiz+g.BR))
	for i, q := range d.queue {
		if i == 2 {
			lines = append(lines, d.out.Dim(fmt.Sprintf("  … %d more queued", len(d.queue)-2)))
			break
		}
		lines = append(lines, truncateText("  "+d.out.Dim(g.Arrow+" queued: ")+strings.ReplaceAll(q, "\n", " "), cols-1))
	}
	hint := "  Enter queues a message for when this task ends · Esc stops the task"
	if len(d.buf) > 0 {
		hint = "  Enter queues this message for when this task ends · Esc clears it"
	}
	lines = append(lines, d.out.Dim(truncateText(hint, cols-1)))
	if d.footer != nil {
		if f := d.footer(); f != "" {
			lines = append(lines, d.out.Dim(truncateText("  "+f, cols-1)))
		}
	}

	cursorLine := boxTop + 1 + curRow
	if h := d.heightRows(); h > 0 && len(lines)+1 > h {
		// No room for the box: show the activity line only.
		lines, cursorLine, curCol = []string{activity}, 0, visibleLen(activity)-2
		if gap && h > 2 {
			lines, cursorLine = []string{"", activity}, 1
		}
	}
	var b strings.Builder
	b.WriteString(strings.Join(lines, "\r\n"))
	if up := len(lines) - 1 - cursorLine; up > 0 {
		fmt.Fprintf(&b, "\x1b[%dA", up)
	}
	b.WriteByte('\r')
	if col := 2 + curCol; col > 0 {
		fmt.Fprintf(&b, "\x1b[%dC", col)
	}
	d.shown, d.cursorRow = true, cursorLine
	above := make([]int, cursorLine)
	for i := range above {
		above[i] = visibleLen(lines[i])
	}
	d.drawn = drawing{above: above, curCol: 2 + curCol}
	return b.String()
}

func (d *dock) heightRows() int {
	if d.height == nil {
		return 0
	}
	return d.height()
}

// erase returns what removes the last drawing, leaving the cursor where its
// first row was.
func (d *dock) erase() string { return d.eraseAt(0) }

// eraseAt is erase on a terminal that is now cols wide (0: unchanged). After
// the terminal got narrower, the lines of the last drawing take more rows.
func (d *dock) eraseAt(cols int) string {
	d.mu.Lock()
	defer d.mu.Unlock()
	if !d.shown {
		return ""
	}
	up := d.cursorRow
	if cols > 0 && up > 0 {
		up = d.drawn.rowsUp(cols)
	}
	s := "\r\x1b[J"
	if up > 0 {
		s = fmt.Sprintf("\x1b[%dA\r\x1b[J", up)
	}
	d.shown, d.cursorRow, d.drawn = false, 0, drawing{}
	return s
}

// feed handles typed bytes and reports whether the dock changed and
// whether the task should stop (Esc with nothing typed, or Ctrl+C when the
// terminal passes it on as a key). Enter queues the text, unless more text
// follows in the same read (a paste): then the line break is kept, and a
// pasted "\r\n" counts as one line break.
//
// An Esc at the end of p, or a key sequence cut short by the end of p, is
// kept back: the rest of a sequence may still be on its way. The reader
// calls flushEsc when nothing more arrives in time, and only then is a lone
// Esc taken as a key press.
func (d *dock) feed(p []byte) (changed, interrupt bool) {
	d.mu.Lock()
	defer d.mu.Unlock()
	data := append(d.partial, p...)
	d.partial = nil
	for i := 0; i < len(data); {
		c := data[i]
		switch {
		case c == '\r' || c == '\n':
			next := i + 1
			if c == '\r' && next < len(data) && data[next] == '\n' {
				next++
			}
			rest := strings.TrimLeft(string(data[next:]), "\r\n")
			if rest != "" && len(d.buf) > 0 {
				d.buf = append(d.buf, '\n')
			} else if text := strings.TrimSpace(string(d.buf)); text != "" {
				d.queue = append(d.queue, text)
				d.buf = nil
			}
			changed = true
			i = next
		case c == 0x7f || c == 0x08:
			if len(d.buf) > 0 {
				d.buf = d.buf[:len(d.buf)-1]
				changed = true
			}
			i++
		case c == 0x15: // Ctrl+U
			d.buf, changed = nil, true
			i++
		case c == 0x1b:
			if i+1 >= len(data) {
				// Esc alone so far: wait for what may follow.
				d.partial = append([]byte(nil), data[i:]...)
				return changed, interrupt
			}
			if data[i+1] == '[' || data[i+1] == 'O' {
				// A key sequence (arrows, function keys): ignored.
				j := i + 2
				for j < len(data) && !(data[j] >= 0x40 && data[j] <= 0x7e) {
					j++
				}
				if j >= len(data) {
					d.partial = append([]byte(nil), data[i:]...)
					return changed, interrupt
				}
				i = j + 1
				continue
			}
			// Alt with a key: ignored.
			i += 2
		case c == 0x03:
			interrupt = true
			i++
		case c < 0x20:
			i++
		default:
			if !utf8.FullRune(data[i:]) {
				d.partial = append([]byte(nil), data[i:]...)
				return changed, interrupt
			}
			r, size := utf8.DecodeRune(data[i:])
			if r != utf8.RuneError {
				d.buf = append(d.buf, r)
				changed = true
			}
			i += size
		}
	}
	return changed, interrupt
}

// pendingEsc reports whether feed kept back an Esc or an unfinished key
// sequence.
func (d *dock) pendingEsc() bool {
	d.mu.Lock()
	defer d.mu.Unlock()
	return len(d.partial) > 0 && d.partial[0] == 0x1b
}

// flushEsc settles what feed kept back once no more input came: a lone Esc
// clears the typed text, or stops the task when nothing is typed; an
// unfinished key sequence is dropped.
func (d *dock) flushEsc() (changed, interrupt bool) {
	d.mu.Lock()
	defer d.mu.Unlock()
	p := d.partial
	if len(p) == 0 || p[0] != 0x1b {
		return false, false
	}
	d.partial = nil
	if len(p) > 1 {
		return false, false
	}
	if len(d.buf) == 0 {
		interrupt = true
	}
	d.buf = nil
	return true, interrupt
}

// take returns the queued messages and the unsent text, and clears them.
func (d *dock) take() (queued []string, draft string) {
	d.mu.Lock()
	defer d.mu.Unlock()
	queued, draft = d.queue, strings.TrimSpace(string(d.buf))
	d.queue, d.buf = nil, nil
	return queued, draft
}

// run starts the activity animation and, when in is a terminal that can
// switch to key-at-a-time input, reading what is typed. rd, when set, is the
// buffered reader the editor reads in from: the dock reads through it, so
// bytes it already holds (typed ahead) are neither lost nor reordered.
// redraw draws the dock again.
func (d *dock) run(in *os.File, rd *bufio.Reader, redraw, interrupt func()) {
	d.done.Add(1)
	go func() {
		defer d.done.Done()
		tick := time.NewTicker(120 * time.Millisecond)
		defer tick.Stop()
		for {
			select {
			case <-d.stop:
				return
			case <-tick.C:
				redraw()
			}
		}
	}()
	if in == nil {
		return
	}
	restore, err := setDockInputMode(in)
	if err != nil {
		return
	}
	d.restore = restore
	d.done.Add(1)
	go func() {
		defer d.done.Done()
		d.readKeys(in, rd, redraw, interrupt)
	}()
}

// readKeys feeds what is typed to the dock until finish. in is polled for
// input; the bytes are read through rd when set (else from in).
func (d *dock) readKeys(in *os.File, rd *bufio.Reader, redraw, interrupt func()) {
	buffered := func() int {
		if rd == nil {
			return 0
		}
		return rd.Buffered()
	}
	read := func(p []byte) (int, error) {
		if rd != nil {
			return rd.Read(p)
		}
		return in.Read(p)
	}
	buf := make([]byte, 256)
	for {
		select {
		case <-d.stop:
			return
		default:
		}
		if buffered() == 0 && !dockKeyReady(in, 60*time.Millisecond) {
			continue
		}
		n, err := read(buf)
		if err != nil {
			return
		}
		if n == 0 {
			continue
		}
		changed, stop := d.feed(buf[:n])
		if d.pendingEsc() && buffered() == 0 && !dockKeyReady(in, escapeSeqTimeout) {
			// Nothing followed the Esc in time: it is a key press.
			c, s := d.flushEsc()
			changed, stop = changed || c, stop || s
		}
		if changed && redraw != nil {
			redraw()
		}
		if stop && interrupt != nil {
			interrupt()
		}
	}
}

// finish stops the animation and the reading and restores the terminal.
func (d *dock) finish() {
	select {
	case <-d.stop:
	default:
		close(d.stop)
	}
	d.done.Wait()
	if d.restore != nil {
		d.restore()
		d.restore = nil
	}
}
