package provider

import (
	"fmt"
	"regexp"
	"strings"

	"github.com/RidTheWann/ROrchestrator/internal/procexec"
)

// crashSignals are signals that mean a program crashed rather than being
// asked to stop.
var crashSignals = map[string]bool{
	"SIGABRT": true, "SIGSEGV": true, "SIGILL": true, "SIGBUS": true, "SIGFPE": true, "SIGTRAP": true,
}

// CrashDetail describes a crash of a provider CLI from its exit status and
// its (redacted) stderr, or returns "" when the process did not crash. A
// process stopped by a timeout or a cancellation is not a crash.
//
// A crash signal or Bun's own crash banner is conclusive. A Node.js or Go
// crash report without a crash signal could also be output of a program the
// CLI ran, so it counts only when stderr shows no sign-in, rate-limit or
// availability error: those keep their own category (an authentication
// failure must never fail over).
func CrashDetail(res procexec.Result, stderr string) string {
	if res.TimedOut || res.Canceled {
		return ""
	}
	runtime, line, conclusive := crashRuntime(stderr)
	switch {
	case runtime != "" && (conclusive || crashSignals[res.Signal] || ClassifyStderr(withoutCrashReport(stderr, line)) == ErrExecution):
	case crashSignals[res.Signal]:
		runtime, line = "the program", ""
	case res.Signal == "SIGKILL":
		return "the CLI was killed by SIGKILL (often the system running out of memory)"
	default:
		return ""
	}
	msg := runtime + " inside the CLI crashed"
	if line != "" {
		msg += ": " + Truncate(line, 160)
	}
	if res.Signal != "" {
		msg += fmt.Sprintf(" (terminated by %s)", res.Signal)
	}
	return msg
}

// stackFrameRe matches the lines of a runtime crash report that are not
// prose: indented frames ("\t/src/x.go:401 +0x1a", "    at f (x.js:12:3)",
// " 1: 0x10401a node::Abort()"), Go function lines ("main.main()",
// "pkg.(*T).Run(0xc000010401, ...)"), goroutine headers, "created by"
// lines, signal lines and V8 GC trace lines.
var stackFrameRe = regexp.MustCompile(`^(?:\s+\S+\.(?:go|s|c|js|mjs|cjs|ts):\d+.*|\s+at\s.*|\s*\d+:\s+0x[0-9a-fA-F]+.*|goroutine \d+ \[.*|created by .*|\[signal .*|\[\d+:0x[0-9a-fA-F]+\].*|<--- .* --->|[^\s(]+\(.*\)(?:\s+\+0x[0-9a-fA-F]+)?)$`)

// withoutCrashReport drops the crash line and the stack frames of a crash
// report from stderr, so that only the surrounding prose is classified:
// numbers and identifiers inside a trace ("file.go:401", "0x10401a",
// "unauthorizedHandler") must not turn a crash into a sign-in or
// availability error.
func withoutCrashReport(stderr, crashLine string) string {
	var keep []string
	for _, l := range strings.Split(strings.ReplaceAll(stderr, "\r\n", "\n"), "\n") {
		t := strings.TrimSpace(l)
		if t == "" || (crashLine != "" && t == crashLine) || stackFrameRe.MatchString(l) {
			continue
		}
		keep = append(keep, l)
	}
	return strings.Join(keep, "\n")
}

// goroutineHeader matches the first line of a Go goroutine dump.
var goroutineHeader = regexp.MustCompile(`(?m)^goroutine \d+ \[`)

// crashRuntime recognizes the crash reports that the runtimes provider CLIs
// are built on print to stderr, and returns the runtime, the most
// informative line, and whether the report is conclusive on its own. Text a
// program merely logs is not a crash report: a Node.js fatal error counts
// only with V8's diagnostics, and a Go panic only with its goroutine dump.
func crashRuntime(stderr string) (runtime, line string, conclusive bool) {
	lines := strings.Split(stderr, "\n")
	find := func(prefixes ...string) string {
		for _, l := range lines {
			l = strings.TrimSpace(l)
			for _, p := range prefixes {
				if strings.HasPrefix(l, p) {
					return l
				}
			}
		}
		return ""
	}
	switch {
	case strings.Contains(stderr, "Bun has crashed"):
		line = find("panic: ")
		if line == "" {
			line = find("oh no: Bun has crashed", "Bun has crashed")
		}
		return "the Bun runtime", line, true
	case strings.Contains(stderr, "FATAL ERROR:"):
		l := find("FATAL ERROR:")
		if l != "" && containsAny(stderr, "<--- Last few GCs --->", "<--- JS stacktrace --->", "Native stack trace", "\n 1: 0x") {
			return "the Node.js runtime", l, false
		}
	case goroutineHeader.MatchString(stderr):
		if l := find("panic: ", "fatal error: "); l != "" {
			return "the Go runtime", l, false
		}
	}
	return "", "", false
}
