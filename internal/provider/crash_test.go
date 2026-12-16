package provider

import (
	"strings"
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/procexec"
)

// bunCrash is the stderr of a real Claude Code crash (Bun runtime panic).
const bunCrash = `malloc: pointer is not the start of an allocated block: 0x76ec4d4b39
============================================================
Bun v1.5.0 (c7e9f9674) Linux arm64
Elapsed: 1635ms | User: 594ms | Sys: 574ms
panic: malloc: pointer is not the start of an allocated block
oh no: Bun has crashed. This indicates a bug in Bun, not your code.

 https://bun.report/1.5.0/La1c7e9f96kgggkwBugogCmgs30I`

func TestCrashDetail(t *testing.T) {
	cases := []struct {
		name   string
		res    procexec.Result
		stderr string
		want   string // substring; "" means no crash
	}{
		{"bun panic with abort", procexec.Result{ExitCode: -1, Signal: "SIGABRT"}, bunCrash,
			"the Bun runtime inside the CLI crashed: panic: malloc: pointer is not the start of an allocated block (terminated by SIGABRT)"},
		{"bun banner without signal", procexec.Result{ExitCode: 3}, "oh no: Bun has crashed. This indicates a bug in Bun", "the Bun runtime inside the CLI crashed: oh no: Bun has crashed"},
		{"node heap", procexec.Result{ExitCode: 134}, "<--- Last few GCs --->\nFATAL ERROR: Reached heap limit Allocation failed - JavaScript heap out of memory", "the Node.js runtime inside the CLI crashed: FATAL ERROR: Reached heap limit"},
		{"go panic", procexec.Result{ExitCode: 2}, "panic: runtime error: index out of range\n\ngoroutine 1 [running]:\nmain.main()", "the Go runtime inside the CLI crashed: panic: runtime error"},
		{"segfault signal only", procexec.Result{ExitCode: -1, Signal: "SIGSEGV"}, "", "the program inside the CLI crashed (terminated by SIGSEGV)"},
		{"oom kill", procexec.Result{ExitCode: -1, Signal: "SIGKILL"}, "", "killed by SIGKILL"},
		{"node fatal line alone is not a crash", procexec.Result{ExitCode: 1}, "FATAL ERROR: could not open config", ""},
		{"go dump text with auth error stays auth", procexec.Result{ExitCode: 1},
			"panic: boom\n\ngoroutine 1 [running]:\nmain.main()\nError: not logged in", ""},
		{"node report with rate limit stays rate limit", procexec.Result{ExitCode: 1},
			"<--- Last few GCs --->\nFATAL ERROR: heap\nrate limit reached", ""},
		{"go dump with crash signal is a crash even with auth text", procexec.Result{ExitCode: -1, Signal: "SIGABRT"},
			"panic: boom\n\ngoroutine 1 [running]:\nunauthorized", "the Go runtime inside the CLI crashed: panic: boom (terminated by SIGABRT)"},
		{"goroutine word in prose is not a dump", procexec.Result{ExitCode: 1}, "panic: x\nthe goroutine leaked", ""},
		{"logged panic text is not a crash", procexec.Result{ExitCode: 1}, "error: panic: could not parse config", ""},
		{"go panic with numbers in its trace", procexec.Result{ExitCode: 2},
			"panic: runtime error: invalid memory address or nil pointer dereference\n[signal SIGSEGV: segmentation violation code=0x1 addr=0x10401a pc=0x4401]\n\ngoroutine 1 [running]:\nmain.(*Server).handle(0xc000010401, {0x529, 0x503})\n\t/src/app/main.go:401 +0x1a\nmain.main()\n\t/src/app/main.go:429 +0x25\n",
			"the Go runtime inside the CLI crashed: panic: runtime error: invalid memory address"},
		{"go panic mentioning a status code in its frames", procexec.Result{ExitCode: 2},
			"panic: boom\n\ngoroutine 7 [running]:\nnet/http.unauthorizedHandler(...)\n\t/usr/lib/go/src/net/http/server.go:401\ncreated by main.main in goroutine 1\n",
			"the Go runtime inside the CLI crashed: panic: boom"},
		{"node crash with numbers in its trace", procexec.Result{ExitCode: 134},
			"<--- Last few GCs --->\n[4011:0x10401a]   5290 ms: Mark-Compact 4029.5 (4130.8) -> 4013.4 MB\n<--- JS stacktrace --->\nFATAL ERROR: Reached heap limit Allocation failed - JavaScript heap out of memory\n 1: 0xb09c10 node::Abort() [node]\n 2: 0xa1c193 node::FatalError(char const*, char const*) [node]\n    at handler (/app/cli.js:401:12)\n",
			"the Node.js runtime inside the CLI crashed: FATAL ERROR: Reached heap limit"},
		{"plain error", procexec.Result{ExitCode: 1}, "Error: not logged in", ""},
		{"terminated", procexec.Result{ExitCode: -1, Signal: "SIGTERM"}, "", ""},
		{"timeout is not a crash", procexec.Result{ExitCode: -1, Signal: "SIGKILL", TimedOut: true}, "", ""},
		{"cancel is not a crash", procexec.Result{ExitCode: -1, Signal: "SIGABRT", Canceled: true}, bunCrash, ""},
	}
	for _, c := range cases {
		got := CrashDetail(c.res, c.stderr)
		if c.want == "" {
			if got != "" {
				t.Errorf("%s: got %q, want no crash", c.name, got)
			}
			continue
		}
		if !strings.Contains(got, c.want) {
			t.Errorf("%s: got %q, want it to contain %q", c.name, got, c.want)
		}
	}
}
