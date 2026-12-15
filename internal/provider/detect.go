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

// capCache caches detected capabilities keyed by executable identity, so
// help text is parsed once per installed CLI version.
type capCache struct {
	mu      sync.Mutex
	entries map[string]Installation
}

var memCache = &capCache{entries: map[string]Installation{}}

// CacheDir, when set, enables an on-disk capability cache.
var CacheDir string

func exeKey(path string) string {
	st, err := os.Stat(path)
	if err != nil {
		return ""
	}
	h := sha256.Sum256([]byte(fmt.Sprintf("%s|%d|%d", path, st.Size(), st.ModTime().UnixNano())))
	return hex.EncodeToString(h[:12])
}

// capsSchemaVersion is the on-disk capability cache version. Version 2 adds
// Capabilities.DocumentedModels; older entries are re-detected once.
const capsSchemaVersion = 2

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
			if v, err := fsutil.ReadVersionedJSON(filepath.Join(CacheDir, "caps-"+name+"-"+key+".json"), "rorch.caps", capsSchemaVersion, &inst); err == nil && v == capsSchemaVersion && inst.Path == path {
				memCache.mu.Lock()
				memCache.entries[key] = inst
				memCache.mu.Unlock()
				return inst, nil
			}
		}
	}
	inst, err := detect()
	if err != nil {
		return inst, err
	}
	if key != "" {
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

// ClassifyStderr maps common failure text to an error category.
func ClassifyStderr(stderr string) error {
	l := strings.ToLower(stderr)
	switch {
	case containsAny(l, "not logged in", "please log in", "please run /login", "authentication required",
		"invalid api key", "unauthorized", "401", "login required", "oauth token has expired", "not authenticated", "sign in"):
		return ErrAuth
	case containsAny(l, "overloaded", "529", "503", "service unavailable", "econnrefused", "enotfound",
		"network error", "connection refused", "timed out", "rate limit", "429", "unavailable"):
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
