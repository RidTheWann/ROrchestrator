package procexec

import (
	"context"
	"errors"
	"fmt"
	"math/rand"
	"os"
	"strings"
	"testing"
	"time"
)

// The test binary doubles as the child process under test.
func TestMain(m *testing.M) {
	switch os.Getenv("PROCEXEC_HELPER") {
	case "echo":
		fmt.Println("line1")
		fmt.Fprintln(os.Stderr, "err-output")
		fmt.Print("line2-no-newline")
		os.Exit(3)
	case "sleep":
		time.Sleep(30 * time.Second)
		os.Exit(0)
	case "stdin":
		b := make([]byte, 100)
		n, _ := os.Stdin.Read(b)
		fmt.Print(strings.ToUpper(string(b[:n])))
		os.Exit(0)
	case "long":
		fmt.Println(strings.Repeat("x", 1000))
		fmt.Println("short")
		os.Exit(0)
	}
	os.Exit(m.Run())
}

func helper(mode string) Spec {
	return Spec{Path: os.Args[0], Env: append(os.Environ(), "PROCEXEC_HELPER="+mode)}
}

func TestRunCapturesSeparately(t *testing.T) {
	res, err := Run(context.Background(), helper("echo"))
	if err != nil {
		t.Fatal(err)
	}
	if res.ExitCode != 3 {
		t.Fatalf("exit=%d", res.ExitCode)
	}
	if string(res.Stdout) != "line1\nline2-no-newline" || strings.TrimSpace(string(res.Stderr)) != "err-output" {
		t.Fatalf("stdout=%q stderr=%q", res.Stdout, res.Stderr)
	}
}

func TestStreamLines(t *testing.T) {
	var lines []string
	_, err := Stream(context.Background(), helper("echo"), func(l []byte, tr bool) { lines = append(lines, string(l)) })
	if err != nil {
		t.Fatal(err)
	}
	if len(lines) != 2 || lines[1] != "line2-no-newline" {
		t.Fatalf("lines=%q", lines)
	}
}

func TestStreamTruncatesLongLines(t *testing.T) {
	s := helper("long")
	s.MaxLine = 100
	var got []string
	var flags []bool
	if _, err := Stream(context.Background(), s, func(l []byte, tr bool) { got = append(got, string(l)); flags = append(flags, tr) }); err != nil {
		t.Fatal(err)
	}
	if len(got) != 2 || len(got[0]) != 100 || !flags[0] || got[1] != "short" || flags[1] {
		t.Fatalf("got %d lines, flags=%v", len(got), flags)
	}
}

func TestTimeoutKills(t *testing.T) {
	s := helper("sleep")
	s.Timeout = 200 * time.Millisecond
	s.KillGrace = 200 * time.Millisecond
	start := time.Now()
	res, err := Run(context.Background(), s)
	if !errors.Is(err, ErrTimeout) || !res.TimedOut {
		t.Fatalf("err=%v res=%+v", err, res)
	}
	if time.Since(start) > 5*time.Second {
		t.Fatal("process was not killed promptly")
	}
}

func TestCancel(t *testing.T) {
	ctx, cancel := context.WithCancel(context.Background())
	go func() { time.Sleep(100 * time.Millisecond); cancel() }()
	s := helper("sleep")
	s.KillGrace = 100 * time.Millisecond
	res, err := Run(ctx, s)
	if !errors.Is(err, context.Canceled) || !res.Canceled {
		t.Fatalf("err=%v res=%+v", err, res)
	}
}

func TestStdin(t *testing.T) {
	s := helper("stdin")
	s.Stdin = strings.NewReader("hello")
	res, err := Run(context.Background(), s)
	if err != nil || string(res.Stdout) != "HELLO" {
		t.Fatalf("%q %v", res.Stdout, err)
	}
}

func TestTailBuffer(t *testing.T) {
	tb := &tailBuffer{max: 4}
	tb.Write([]byte("abcdef"))
	if string(tb.Bytes()) != "cdef" || !tb.truncated {
		t.Fatalf("%q", tb.Bytes())
	}
	hb := &tailBuffer{max: 4, keepHead: true}
	hb.Write([]byte("abcdef"))
	if string(hb.Bytes()) != "abcd" || !hb.truncated {
		t.Fatalf("%q", hb.Bytes())
	}
}

// The tail ring buffer keeps exactly what the old append-and-copy buffer
// kept: the last max bytes and whether anything was dropped.
func TestTailBufferRingMatchesNaive(t *testing.T) {
	rng := rand.New(rand.NewSource(1))
	for _, max := range []int{1, 3, 7, 64} {
		for trial := 0; trial < 50; trial++ {
			tb := &tailBuffer{max: max}
			var all []byte
			for w := 0; w < 20; w++ {
				p := make([]byte, rng.Intn(2*max+2))
				for i := range p {
					p[i] = byte('a' + rng.Intn(26))
				}
				if n, err := tb.Write(p); n != len(p) || err != nil {
					t.Fatalf("Write = %d, %v", n, err)
				}
				all = append(all, p...)
				want := all
				if len(want) > max {
					want = want[len(want)-max:]
				}
				got, truncated := tb.snapshot()
				if string(got) != string(want) || truncated != (len(all) > max) {
					t.Fatalf("max=%d: got %q (truncated=%v), want %q (truncated=%v)", max, got, truncated, want, len(all) > max)
				}
			}
		}
	}
}

func BenchmarkTailBufferFull(b *testing.B) {
	tb := &tailBuffer{max: 4 << 20}
	chunk := make([]byte, 32<<10)
	b.ReportAllocs()
	for i := 0; i < b.N; i++ {
		_, _ = tb.Write(chunk)
	}
}
