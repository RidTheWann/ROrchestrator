//go:build linux

package repl

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"os"
	"strings"
	"sync"
	"syscall"
	"testing"
	"time"

	"golang.org/x/sys/unix"
)

// ptyPair opens a pseudo-terminal; the editor uses the slave side as its
// terminal and the test types into the master side.
func ptyPair(t *testing.T) (master, slave *os.File) {
	t.Helper()
	m, err := os.OpenFile("/dev/ptmx", os.O_RDWR|syscall.O_NOCTTY, 0)
	if err != nil {
		t.Skipf("no pty: %v", err)
	}
	if err := unix.IoctlSetPointerInt(int(m.Fd()), unix.TIOCSPTLCK, 0); err != nil {
		m.Close()
		t.Skipf("unlock pty: %v", err)
	}
	n, err := unix.IoctlGetInt(int(m.Fd()), unix.TIOCGPTN)
	if err != nil {
		m.Close()
		t.Skipf("pty number: %v", err)
	}
	s, err := os.OpenFile(fmt.Sprintf("/dev/pts/%d", n), os.O_RDWR|syscall.O_NOCTTY, 0)
	if err != nil {
		m.Close()
		t.Skipf("open pty slave: %v", err)
	}
	t.Cleanup(func() { s.Close(); m.Close() })
	return m, s
}

// ptyOutput collects what the editor draws, so tests can wait for it.
type ptyOutput struct {
	mu  sync.Mutex
	buf bytes.Buffer
}

func (o *ptyOutput) waitFor(t *testing.T, s string) {
	t.Helper()
	deadline := time.Now().Add(3 * time.Second)
	for {
		o.mu.Lock()
		ok := strings.Contains(o.buf.String(), s)
		o.mu.Unlock()
		if ok {
			return
		}
		if time.Now().After(deadline) {
			t.Fatalf("timed out waiting for %q in the editor output", s)
		}
		time.Sleep(5 * time.Millisecond)
	}
}

type ptyResult struct {
	text string
	err  error
}

// startPTYEditor reads one prompt on a fresh pty and returns the master
// side, the drawing output and the result channel.
func startPTYEditor(t *testing.T, ctx context.Context) (*os.File, *os.File, *ptyOutput, chan ptyResult) {
	t.Helper()
	t.Setenv("TERM", "xterm")
	m, s := ptyPair(t)
	out := &ptyOutput{}
	go func() {
		b := make([]byte, 4096)
		for {
			n, err := m.Read(b)
			if n > 0 {
				out.mu.Lock()
				out.buf.Write(b[:n])
				out.mu.Unlock()
			}
			if err != nil {
				return
			}
		}
	}()
	e := NewEditor(s, s, NewHistory(10, ""), nil)
	if !e.Interactive() {
		t.Skip("pty not detected as a terminal")
	}
	res := make(chan ptyResult, 1)
	go func() {
		text, err := e.ReadPromptContext(ctx, "> ", "… ")
		res <- ptyResult{text, err}
	}()
	out.waitFor(t, "\x1b[?2004h") // raw mode is on
	return m, s, out, res
}

func waitResult(t *testing.T, res chan ptyResult) ptyResult {
	t.Helper()
	select {
	case r := <-res:
		return r
	case <-time.After(3 * time.Second):
		t.Fatal("the editor did not return")
	}
	return ptyResult{}
}

// SIGTERM at the prompt cancels ctx: the read must end and the terminal
// must leave raw mode (echo and canonical input back on).
func TestEditorReadStopsOnContextCancel(t *testing.T) {
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	_, s, _, res := startPTYEditor(t, ctx)
	time.Sleep(30 * time.Millisecond)
	cancel()
	r := waitResult(t, res)
	if !errors.Is(r.err, context.Canceled) {
		t.Fatalf("err = %v, want context.Canceled", r.err)
	}
	tio, err := unix.IoctlGetTermios(int(s.Fd()), unix.TCGETS)
	if err != nil {
		t.Fatal(err)
	}
	if tio.Lflag&unix.ECHO == 0 || tio.Lflag&unix.ICANON == 0 {
		t.Fatalf("terminal left in raw mode: lflag=%#x", tio.Lflag)
	}
}

func TestEditorPasteCRLFIsOneLineBreak(t *testing.T) {
	m, _, _, res := startPTYEditor(t, context.Background())
	_, _ = m.Write([]byte("\x1b[200~one\r\ntwo\r\nthree\x1b[201~"))
	time.Sleep(20 * time.Millisecond)
	_, _ = m.Write([]byte("\r"))
	r := waitResult(t, res)
	if r.err != nil || r.text != "one\ntwo\nthree" {
		t.Fatalf("got %q, %v", r.text, r.err)
	}
}

// Ctrl+J after a paste continues the prompt with the pasted lines kept.
func TestEditorCtrlJKeepsPastedLines(t *testing.T) {
	m, _, _, res := startPTYEditor(t, context.Background())
	_, _ = m.Write([]byte("\x1b[200~a\nb\x1b[201~"))
	time.Sleep(20 * time.Millisecond)
	_, _ = m.Write([]byte("\n"))
	time.Sleep(20 * time.Millisecond)
	_, _ = m.Write([]byte("c\r"))
	r := waitResult(t, res)
	if r.err != nil || r.text != "a\nb\nc" {
		t.Fatalf("got %q, %v", r.text, r.err)
	}
}

// A key sequence whose bytes arrive in two writes is still that key, not a
// lone Esc (which would discard the input) followed by typed text.
func TestEditorSplitEscapeSequence(t *testing.T) {
	m, _, _, res := startPTYEditor(t, context.Background())
	_, _ = m.Write([]byte("ab\x1b"))
	time.Sleep(15 * time.Millisecond)
	_, _ = m.Write([]byte("[D"))
	time.Sleep(15 * time.Millisecond)
	_, _ = m.Write([]byte("X\r"))
	r := waitResult(t, res)
	if r.err != nil || r.text != "aXb" {
		t.Fatalf("got %q, %v", r.text, r.err)
	}
}
