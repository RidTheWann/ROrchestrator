package provider

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"strings"
	"sync"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/fsutil"
	"github.com/RidTheWann/ROrchestrator/internal/procexec"
)

// LocateExecutable resolves a provider executable. A configured path must be
// absolute (or resolvable on PATH); otherwise the default name is searched on
// PATH. No shell is involved.
func LocateExecutable(configured, defaultName string) (string, error) {
	name := defaultName
	if configured != "" {
		name = configured
	}
	if filepath.IsAbs(name) {
		st, err := os.Stat(name)
		if err != nil {
			return "", fmt.Errorf("%w: %s", ErrNotInstalled, name)
		}
		if st.IsDir() {
			return "", fmt.Errorf("%w: %s is a directory", ErrNotInstalled, name)
		}
		return name, nil
	}
	if strings.ContainsAny(name, `/\`) {
		return "", fmt.Errorf("provider path %q must be absolute or a bare command name", name)
	}
	p, err := exec.LookPath(name)
	if err != nil {
		return "", fmt.Errorf("%w: %q not found on PATH", ErrNotInstalled, name)
	}
	return p, nil
}

var semverRe = regexp.MustCompile(`\bv?(\d+\.\d+(?:\.\d+)?(?:[-+][0-9A-Za-z.\-]+)?)\b`)

// ParseVersion extracts the first semantic-version-like token from text.
func ParseVersion(s string) string {
	if m := semverRe.FindStringSubmatch(s); m != nil {
		return m[1]
	}
	return ""
}

var flagRe = regexp.MustCompile(`(?m)(?:^|[\s,])(--?[A-Za-z][A-Za-z0-9\-]*)`)

// ParseHelpFlags extracts all flags mentioned in CLI help text.
func ParseHelpFlags(help string) map[string]bool {
	flags := map[string]bool{}
	for _, m := range flagRe.FindAllStringSubmatch(help, -1) {
		flags[m[1]] = true
	}
	return flags
}

// RunQuick runs a short informational command (version, help, auth status)
// with a timeout.
func RunQuick(ctx context.Context, path string, timeout time.Duration, args ...string) (procexec.Result, error) {
	return procexec.Run(ctx, procexec.Spec{
		Path: path, Args: args, Timeout: timeout, KillGrace: time.Second,
		MaxStdout: 1 << 20, MaxStderr: 64 << 10,
	})
}

// VersionAndHelp runs `<path> --version` and `<path> --help` at the same
// time (each a full CLI start, which can take seconds on slow devices) and
// returns both results.
func VersionAndHelp(ctx context.Context, path string, timeout time.Duration) (version procexec.Result, versionErr error, help procexec.Result, helpErr error) {
	done := make(chan struct{})
	go func() {
		defer close(done)
		version, versionErr = RunQuick(ctx, path, timeout, "--version")
	}()
	help, helpErr = RunQuick(ctx, path, timeout, "--help")
	<-done
	return version, versionErr, help, helpErr
}

// HelpOutput returns the text of a `--help` run, or an error when the run
// did not print help: no flags at all, or a non-zero exit with output that
// mentions only a flag or two (an error message such as "unknown option
// --help"). A CLI that prints its full help but exits non-zero is accepted.
func HelpOutput(name string, r procexec.Result, err error) (string, error) {
	if err != nil {
		return "", fmt.Errorf("%s --help: %w", name, err)
	}
	help := string(r.Stdout) + "\n" + string(r.Stderr)
	if n := len(ParseHelpFlags(help)); n == 0 || (r.ExitCode != 0 && n < 3) {
		msg := strings.TrimSpace(string(r.Stderr))
		if msg == "" {
			msg = strings.TrimSpace(string(r.Stdout))
		}
		if msg == "" {
			msg = "no output"
		}
		return "", fmt.Errorf("%w: %s --help exited with code %d and listed no flags: %s", ErrExecution, name, r.ExitCode, Truncate(msg, 200))
	}
	return help, nil
}

// capCache caches detected capabilities keyed by executable identity, so
// help text is parsed once per installed CLI version.
type capCache struct {
	mu      sync.Mutex
	entries map[string]Installation
}

var memCache = &capCache{entries: map[string]Installation{}}

// CacheDir, when set, enables an on-disk capability cache.
var CacheDir string

// exeKey identifies an installed CLI: the configured path, the link itself
// and the binary it resolves to (path, size and modification time). Version
// managers and package managers (nvm, Homebrew, npm) update a CLI by
// pointing a stable link at a new target, which changes the key.
func exeKey(path string) string {
	st, err := os.Stat(path)
	if err != nil {
		return ""
	}
	id := fmt.Sprintf("%s|%d|%d", path, st.Size(), st.ModTime().UnixNano())
	if lst, err := os.Lstat(path); err == nil && lst.Mode()&os.ModeSymlink != 0 {
		id += fmt.Sprintf("|link %d", lst.ModTime().UnixNano())
	}
	if resolved, err := filepath.EvalSymlinks(path); err == nil && resolved != path {
		if rst, err := os.Stat(resolved); err == nil {
			id += fmt.Sprintf("|%s|%d|%d", resolved, rst.Size(), rst.ModTime().UnixNano())
		}
	}
	h := sha256.Sum256([]byte(id))
	return hex.EncodeToString(h[:12])
}

// capsSchemaVersion is the on-disk capability cache version. Version 2 adds
// Capabilities.DocumentedModels, version 3 Capabilities.UsageCommand; older
// entries are re-detected once.
const capsSchemaVersion = 3

// capsDiskTTL bounds how long an on-disk capability entry is trusted. Some
// wrappers (asdf shims, shell scripts that exec a versioned binary) stay
// byte-identical when the CLI behind them is updated, so exeKey alone
// cannot notice; re-detecting once a day bounds how stale they can get.
const capsDiskTTL = 24 * time.Hour

// cacheable reports whether a detected installation may be cached. A help
// run that failed or printed nothing yields no flags at all; caching that
// would disable the provider until the cache is cleared by hand.
func cacheable(inst Installation) bool {
	return len(inst.Capabilities.Flags) > 0
}

// CachedDetect returns a cached Installation for path or calls detect.
func CachedDetect(name, path string, detect func() (Installation, error)) (Installation, error) {
	key := exeKey(path)
	if key != "" {
		memCache.mu.Lock()
		if inst, ok := memCache.entries[key]; ok {
			memCache.mu.Unlock()
			return inst, nil
		}
		memCache.mu.Unlock()
		if CacheDir != "" {
			var inst Installation
			file := filepath.Join(CacheDir, "caps-"+name+"-"+key+".json")
			if st, err := os.Stat(file); err == nil && time.Since(st.ModTime()) < capsDiskTTL {
				if v, err := fsutil.ReadVersionedJSON(file, "rorch.caps", capsSchemaVersion, &inst); err == nil && v == capsSchemaVersion && inst.Path == path && cacheable(inst) {
					memCache.mu.Lock()
					memCache.entries[key] = inst
					memCache.mu.Unlock()
					return inst, nil
				}
			}
		}
	}
	inst, err := detect()
	if err != nil {
		return inst, err
	}
	if key != "" && cacheable(inst) {
		memCache.mu.Lock()
		memCache.entries[key] = inst
		memCache.mu.Unlock()
		if CacheDir != "" {
			_ = fsutil.WriteVersionedJSON(filepath.Join(CacheDir, "caps-"+name+"-"+key+".json"), "rorch.caps", capsSchemaVersion, inst)
		}
	}
	return inst, nil
}

// ResetCache clears the in-memory capability cache (used by tests).
func ResetCache() {
	memCache.mu.Lock()
	memCache.entries = map[string]Installation{}
	memCache.mu.Unlock()
}

// Truncate shortens s to n runes for display.
func Truncate(s string, n int) string {
	r := []rune(s)
	if len(r) <= n {
		return s
	}
	return string(r[:n]) + "…"
}

// statusCodeRe builds a pattern that matches an HTTP status code only where
// it is reported as one: after "status", "HTTP", "code" or "error" (as in
// "API Error: 429", `"status":503`, "HTTP/1.1 401") or right before its
// reason phrase. A bare number is never enough: line numbers ("file.go:401"),
// addresses ("0x10401a") and byte counts must not be read as API failures.
func statusCodeRe(codes, reasons string) *regexp.Regexp {
	return regexp.MustCompile(`(?i)(?:\b(?:status(?:[ _]?code)?|http(?:/\d(?:\.\d)?)?|code|error|api error)\b["'\s:=#(\[]{0,4}(?:` + codes + `)\b)|(?:\b(?:` + codes + `)\b[\s:\-]{0,3}(?:` + reasons + `))`)
}

var (
	authCodeRe        = statusCodeRe(`401`, `unauthorized|authentication`)
	unavailableCodeRe = statusCodeRe(`429|503|529`, `too many requests|service unavailable|overloaded|rate limit`)
	// signInRe matches the phrases CLIs print when a sign-in is required,
	// not every mention of "sign in" (a model's answer may well say it).
	signInRe = regexp.MustCompile(`(?i)\b(?:please|must|need to|needs to|to continue,?) sign in\b|\bsign in (?:again|to continue|first|required)\b|\bnot signed in\b`)
)

// ClassifyStderr maps common failure text to an error category.
func ClassifyStderr(stderr string) error {
	l := strings.ToLower(stderr)
	switch {
	case containsAny(l, "not logged in", "please log in", "please run /login", "authentication required",
		"invalid api key", "unauthorized", "login required", "oauth token has expired", "not authenticated",
		"authentication_error"),
		authCodeRe.MatchString(l), signInRe.MatchString(l):
		return ErrAuth
	case containsAny(l, "overloaded", "service unavailable", "econnrefused", "enotfound",
		"network error", "connection refused", "timed out", "rate limit", "rate_limit", "too many requests", "unavailable"),
		unavailableCodeRe.MatchString(l):
		return ErrUnavailable
	}
	return ErrExecution
}

func containsAny(s string, subs ...string) bool {
	for _, x := range subs {
		if strings.Contains(s, x) {
			return true
		}
	}
	return false
}
