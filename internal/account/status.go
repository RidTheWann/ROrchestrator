package account

import (
	"context"
	"errors"
	"fmt"
	"io"
	"sync"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/procexec"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/provider/antigravity"
	"github.com/RidTheWann/ROrchestrator/internal/provider/claude"
)

// Checker verifies account authentication through the native CLIs.
type Checker struct {
	Registry   *Registry
	ClaudePath string // configured providers.claude.path ("" = PATH)
	AgyPath    string // configured providers.antigravity.path
	Timeout    time.Duration
	// Now is injected for tests.
	Now func() time.Time
}

func (c *Checker) now() time.Time {
	if c.Now != nil {
		return c.Now()
	}
	return time.Now()
}

// Check verifies one account. It runs the CLI's status command inside the
// account's own context and never reports AUTHENTICATED without that check.
// Accounts without an independent context are reported NOT ISOLATED and no
// command is run for them, so one shared login can never make several
// profiles look signed in.
func (c *Checker) Check(ctx context.Context, a *Account) Status {
	st := Status{CheckedAt: c.now().UTC()}
	if a == nil {
		st.State = provider.AuthUnknown
		return st
	}
	timeout := c.Timeout
	if timeout <= 0 {
		timeout = 25 * time.Second
	}
	ctx, cancel := context.WithTimeout(ctx, timeout)
	defer cancel()

	switch a.Provider {
	case ProviderClaude:
		env, err := c.Registry.EnvFor(a)
		if err != nil {
			st.State, st.Detail = provider.AuthUnavailable, err.Error()
			return st
		}
		ad := claude.New(c.ClaudePath)
		if env != nil {
			ad.Env = env
		}
		expect := ""
		if a.Isolation == IsolationConfigDir {
			expect = profileDirFromEnv(env)
		}
		pa, err := ad.ProfileAuthStatus(ctx, expect)
		if err != nil && errors.Is(err, provider.ErrNotInstalled) {
			st.State, st.Detail = provider.AuthNotInstalled, "Claude Code CLI not found"
			return st
		}
		st.State, st.Method, st.Detail, st.DirVerified = pa.State, pa.Method, pa.Detail, pa.DirVerified
		return st
	case ProviderAntigravity:
		ad := antigravity.New(c.AgyPath)
		as, err := ad.AuthStatus(ctx)
		if err != nil && errors.Is(err, provider.ErrNotInstalled) {
			st.State, st.Detail = provider.AuthNotInstalled, "Antigravity CLI (agy) not found"
			return st
		}
		st.State, st.Method, st.Detail = as.State, as.Method, as.Detail
		switch st.State {
		case provider.AuthOK:
			st.Detail = "native agy login"
		case provider.AuthMissing:
			st.Detail = "not signed in: run `agy login` manually"
		}
		return st
	}
	st.State, st.Detail = provider.AuthUnknown, "unknown provider "+a.Provider
	return st
}

func profileDirFromEnv(env []string) string {
	for i := len(env) - 1; i >= 0; i-- {
		if len(env[i]) > len("CLAUDE_CONFIG_DIR=") && env[i][:len("CLAUDE_CONFIG_DIR=")] == "CLAUDE_CONFIG_DIR=" {
			return env[i][len("CLAUDE_CONFIG_DIR="):]
		}
	}
	return ""
}

// CheckAll verifies accounts concurrently (bounded), records each status in
// the registry and returns them keyed by account ID.
func (c *Checker) CheckAll(ctx context.Context, accounts []*Account) map[string]Status {
	out := make(map[string]Status, len(accounts))
	var mu sync.Mutex
	var wg sync.WaitGroup
	sem := make(chan struct{}, 4)
	for _, a := range accounts {
		a := a
		wg.Add(1)
		go func() {
			defer wg.Done()
			sem <- struct{}{}
			defer func() { <-sem }()
			st := c.Check(ctx, a)
			mu.Lock()
			out[a.ID] = st
			mu.Unlock()
		}()
	}
	wg.Wait()
	if c.Registry != nil {
		for id, st := range out {
			_ = c.Registry.RecordStatus(id, st)
		}
	}
	return out
}

// LoginIO are the terminal streams handed to a native sign-in flow.
type LoginIO struct {
	Stdin  io.Reader
	Stdout io.Writer
	Stderr io.Writer
}

// ErrManualLogin is returned for providers whose sign-in ROrchestrator never
// starts itself (Antigravity): the user runs the official login manually.
var ErrManualLogin = errors.New("sign-in is managed by the provider CLI")

// Login launches the provider's official, unmodified sign-in flow inside the
// account's context and then verifies the result. Output goes straight to
// the terminal and is never captured or logged.
func (c *Checker) Login(ctx context.Context, a *Account, tio LoginIO) (Status, error) {
	if !StaticCapabilities(a.Provider).SupportsManagedLogin {
		return Status{State: provider.AuthUnknown}, fmt.Errorf("%w: %s manages its own sign-in; run `agy login` yourself, then check with `RO accounts status`", ErrManualLogin, DisplayProvider(a.Provider))
	}
	var path string
	var args []string
	var err error
	env, err := c.Registry.EnvFor(a)
	if err != nil {
		return Status{State: provider.AuthUnavailable}, err
	}
	switch a.Provider {
	case ProviderClaude:
		path, err = claude.New(c.ClaudePath).Path()
		args = claude.LoginArgs()
	default:
		return Status{}, fmt.Errorf("unknown provider %q", a.Provider)
	}
	if err != nil {
		return Status{State: provider.AuthUnavailable}, err
	}
	code, err := procexec.RunInteractive(ctx, procexec.InteractiveSpec{Path: path, Args: args, Env: env,
		Stdin: tio.Stdin, Stdout: tio.Stdout, Stderr: tio.Stderr, Timeout: 30 * time.Minute})
	if err != nil {
		return Status{State: provider.AuthUnknown}, err
	}
	st := c.Check(ctx, a)
	if c.Registry != nil {
		_ = c.Registry.RecordStatus(a.ID, st)
	}
	if code != 0 && st.State != provider.AuthOK {
		return st, fmt.Errorf("sign-in exited with code %d", code)
	}
	return st, nil
}
