package cli

import (
	"context"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"

	"github.com/RidTheWann/ROrchestrator/internal/config"
	"github.com/RidTheWann/ROrchestrator/internal/fsutil"
	"github.com/RidTheWann/ROrchestrator/internal/orchestrator"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/quality"
	"github.com/RidTheWann/ROrchestrator/internal/router"
	"github.com/RidTheWann/ROrchestrator/internal/store"
	"github.com/RidTheWann/ROrchestrator/internal/version"
)

const projectConfigTemplate = `# ROrchestrator project configuration.
# Settings here override your user config (~/.config/rorchestrator/config.toml).
# Until you review this file and run 'RO config trust', only non-security
# settings apply (context, cache, routing, REPL display, timeouts, ...).
# Everything else, including quality switches and commands, isolation,
# permissions and providers.*.path / providers.*.extra_args, needs trust.
# Editing the file revokes trust.

[general]
# routing_mode = "auto"        # auto | claude | antigravity | manual | cross-review

[context]
# budget_tokens = 12000        # upper bound for retrieved context (estimated tokens)
# max_files = 12
# exclude = ["*.generated.ts", "fixtures/"]

[cache]
# enabled = true               # local artifact cache under .rorch/cache
# max_size_mb = 256
# ttl = "168h"

[quality]
# max_fix_attempts = 2
# [quality.commands]
# test = [["go", "test", "./..."]]
`

func (a *App) cmdInit(ctx context.Context, args []string) error {
	fs := a.newFlags("init", "init")
	if _, err := parse(fs, args); err != nil {
		return err
	}
	root, err := a.projectRoot(ctx)
	if err != nil {
		return err
	}
	created, err := store.Ensure(root)
	if err != nil {
		return err
	}
	// With --json, stdout carries only the JSON document: progress and
	// warnings go to stderr.
	human := a.out
	if a.jsonOut {
		human = a.errOut
	}
	cfgPath := config.ProjectConfigPath(root)
	wroteCfg := false
	if _, err := os.Stat(cfgPath); errors.Is(err, os.ErrNotExist) {
		if err := fsutil.AtomicWrite(cfgPath, []byte(projectConfigTemplate), 0o644); err != nil {
			return err
		}
		wroteCfg = true
		// The user just created this file through rorch: trust it.
		if err := config.Trust(root); err != nil {
			human.Warn("could not record config trust: " + err.Error())
		}
	}
	cfg, err := config.Load(root)
	if err != nil {
		return err
	}
	eng := a.newEngine(ctx, root, cfg.Config, human)
	human.Stage("Index", "building project index")
	idx, st, err := eng.LoadIndex(ctx)
	if err != nil {
		return err
	}
	if a.jsonOut {
		return a.printJSON(map[string]any{"root": root, "created": created, "config_written": wroteCfg, "index": st, "map": idx.Map})
	}
	a.out.Println()
	a.out.Title(version.Name + " initialized")
	rows := [][]string{{"Project", root}, {"Data directory", store.Dir(root) + " (git-ignored)"}}
	if wroteCfg {
		rows = append(rows, []string{"Project config", cfgPath})
	}
	rows = append(rows, []string{"Indexed files", fmt.Sprintf("%d (%d excluded)", st.Total, st.Excluded)})
	a.out.Rows(rows)
	a.out.Println()
	a.out.Println(idx.Map.Summary(12))
	a.out.Println()
	a.out.Println("Next: `rorch doctor` to check provider CLIs, then `rorch run \"<task>\"`.")
	return nil
}

type doctorCheck struct {
	Name   string `json:"name"`
	Status string `json:"status"` // OK | WARN | MISSING | ERROR
	Detail string `json:"detail"`
}

func (a *App) cmdDoctor(ctx context.Context, args []string) error {
	fs := a.newFlags("doctor", "doctor")
	if _, err := parse(fs, args); err != nil {
		return err
	}
	var checks []doctorCheck
	add := func(name, status, detail string) { checks = append(checks, doctorCheck{name, status, detail}) }

	add("Runtime", "OK", fmt.Sprintf("%s %s/%s", version.Version, runtime.GOOS, runtime.GOARCH))
	root, err := a.projectRoot(ctx)
	if err != nil {
		return err
	}
	cfg, cfgErr := config.Load(root)
	if cfgErr != nil {
		add("Configuration", "ERROR", cfgErr.Error())
		cfg = &config.Loaded{Config: config.Default()}
	} else {
		detail := "defaults"
		var src []string
		if cfg.UserLoaded {
			src = append(src, cfg.UserPath)
		}
		if cfg.ProjectLoaded {
			t := "untrusted"
			if cfg.ProjectTrusted {
				t = "trusted"
			}
			src = append(src, cfg.ProjectPath+" ("+t+")")
		}
		if len(src) > 0 {
			detail = strings.Join(src, ", ")
		}
		status := "OK"
		if len(cfg.Warnings) > 0 {
			status = "WARN"
			detail += "; " + strings.Join(cfg.Warnings, "; ")
		}
		add("Configuration", status, detail)
	}
	if d, err := config.UserStateDir(); err == nil {
		provider.CacheDir = filepath.Join(d, "cache")
	}
	if p, err := exec.LookPath("git"); err == nil {
		add("git", "OK", p)
	} else {
		add("git", "WARN", "git not found: change tracking, review and worktree isolation are unavailable")
	}
	eng := a.newEngine(ctx, root, cfg.Config, nil)
	if eng.Git != nil {
		add("Project", "OK", root+" (git repository)")
	} else {
		add("Project", "WARN", root+" (not a git repository: changes cannot be verified precisely)")
	}
	if store.Initialized(root) {
		add("Initialized", "OK", store.Dir(root))
	} else {
		add("Initialized", "WARN", "run `rorch init` (rorch run also initializes automatically)")
	}
	statuses := eng.DetectProviders(ctx, true)
	usable := 0
	for _, s := range statuses {
		name := s.DisplayName
		switch {
		case !s.Enabled:
			add(name, "WARN", "disabled in configuration")
		case !s.Installed:
			add(name, "MISSING", installHint(s.Name))
		default:
			caps := s.Installation.Capabilities
			var feats []string
			if caps.StreamJSON {
				feats = append(feats, "stream-json")
			}
			if caps.StreamJSONInput {
				feats = append(feats, "stream-json input")
			}
			if caps.Resume {
				feats = append(feats, "resume")
			}
			if len(caps.PermissionModes) > 0 {
				feats = append(feats, "modes: "+strings.Join(caps.PermissionModes, ","))
			}
			detail := fmt.Sprintf("v%s at %s; %s", s.Installation.Version, s.Installation.Path, strings.Join(feats, ", "))
			status := "OK"
			if !caps.StreamJSON {
				status, detail = "ERROR", detail+"; stream-json output not detected (CLI too old?)"
			}
			add(name, status, detail)
			authDetail := string(s.Auth.State)
			if s.Auth.Method != "" {
				authDetail += " (" + s.Auth.Method + ")"
			}
			if s.Auth.Detail != "" {
				authDetail += "; " + s.Auth.Detail
			}
			authStatus := "OK"
			switch s.Auth.State {
			case provider.AuthMissing:
				authStatus = "MISSING"
			case provider.AuthUnknown, provider.AuthExpired, provider.AuthNotIsolated, provider.AuthUnavailable:
				authStatus = "WARN"
			}
			authName := name + " auth"
			if s.Account != "" {
				authName += " (" + s.Account + ")"
			}
			add(authName, authStatus, authDetail)
			if providerReady(s) {
				usable++
			}
		}
	}
	if eng.Accounts != nil && eng.Accounts.Len() > 0 {
		sum := eng.Accounts.Summary()
		add("Accounts", "OK", fmt.Sprintf("%d registered (claude %d, antigravity %d); details: `%s accounts doctor`", eng.Accounts.Len(), sum["claude"], sum["antigravity"], a.binaryName()))
	}
	checks2 := quality.Detect(root, cfg.Quality, nil)
	if len(checks2) == 0 {
		add("Verification", "WARN", "no build/test commands detected; configure [quality.commands]")
	} else {
		var names []string
		for _, c := range checks2 {
			n := c.Name
			if c.SkipReason != "" {
				n += " (skipped: " + c.SkipReason + ")"
			}
			names = append(names, n)
		}
		add("Verification", "OK", strings.Join(names, ", "))
	}
	ready := usable > 0 && cfgErr == nil
	if a.jsonOut {
		if err := a.printJSON(map[string]any{"ready": ready, "checks": checks}); err != nil {
			return err
		}
	} else {
		a.out.Title(version.Name + " doctor")
		var rows [][]string
		for _, c := range checks {
			rows = append(rows, []string{c.Name, a.out.Badge(c.Status), c.Detail})
		}
		a.out.Rows(rows)
		a.out.Println()
		a.printReadiness(cfg.Config, statuses, ready, cfgErr != nil)
	}
	if !ready {
		if cfgErr != nil {
			return fmt.Errorf("%w", errReported)
		}
		return fmt.Errorf("%w: %w", router.ErrNoProvider, errReported)
	}
	return nil
}

// providerReady reports whether doctor counts s as a usable provider: enabled,
// installed, signed in, not blocked and able to stream JSON (the same test
// as provider routing, plus stream-json).
func providerReady(s orchestrator.ProviderStatus) bool {
	return s.Installed && s.Availability().Usable() && s.Installation.Capabilities.StreamJSON
}

func installHint(name string) string {
	switch name {
	case "claude":
		return "Claude Code CLI (`claude`) not found on PATH; install it from https://code.claude.com/docs and sign in"
	case "antigravity":
		return "Antigravity CLI (`agy`) not found on PATH; install it from https://antigravity.google/docs and run `agy login`"
	}
	return "not installed"
}

// printReadiness prints the status board. ready is doctor's verdict (which
// also decides its exit code), so the board never says READY when doctor
// fails.
func (a *App) printReadiness(cfg *config.Config, statuses []orchestrator.ProviderStatus, ready, cfgFailed bool) {
	a.out.Section("Providers")
	var rows [][]string
	for _, s := range statuses {
		state := "NOT INSTALLED"
		switch {
		case !s.Enabled:
			state = "DISABLED"
		case s.Installed && s.Auth.State == provider.AuthOK:
			state = "CONNECTED"
		case s.Installed && s.Auth.State == provider.AuthMissing:
			state = "UNAUTHENTICATED"
		case s.Installed:
			state = "INSTALLED (auth unknown)"
		}
		rows = append(rows, []string{s.DisplayName, a.out.Badge(state)})
	}
	a.out.Rows(rows)
	a.out.Println()
	onoff := func(b bool) string {
		if b {
			return a.out.Badge("ENABLED")
		}
		return a.out.Badge("DISABLED")
	}
	o := cfg.Optimization
	a.out.Section("Optimization")
	a.out.Rows([][]string{
		{"Smart Retrieval", onoff(o.SmartRetrieval)}, {"Context Cache", onoff(o.ContextCache)},
		{"Deduplication", onoff(o.Deduplication)}, {"Compression", onoff(o.Compression)},
		{"Session Dedup", onoff(o.SessionDedup)}, {"Output Filtering", onoff(o.OutputFiltering)},
	})
	a.out.Println()
	a.out.Section("Quality")
	a.out.Rows([][]string{
		{"Git Verification", onoff(cfg.Quality.Enabled)}, {"Test Validation", onoff(cfg.Quality.Enabled && cfg.Quality.RunTests)},
		{"Cross Review", a.out.Badge(strings.ToUpper(cfg.Review.CrossReview))},
		{"Permission Policy", a.out.Badge(strings.ToUpper(cfg.Permissions.Policy))},
	})
	a.out.Println()
	a.out.Section("Status")
	switch {
	case ready:
		a.out.Rows([][]string{{a.out.Badge("READY")}})
	case cfgFailed:
		a.out.Rows([][]string{{a.out.Badge("NOT READY"), "fix the configuration error above"}})
	default:
		a.out.Rows([][]string{{a.out.Badge("NOT READY"), "install and sign in to at least one provider CLI that supports stream-json output"}})
	}
}

func (a *App) cmdAuth(ctx context.Context, args []string) error {
	fs := a.newFlags("auth", "auth status")
	pos, err := parse(fs, args)
	if err != nil {
		return err
	}
	if len(pos) > 0 && pos[0] != "status" {
		return usagef("unknown auth subcommand %q (only `rorch auth status` exists; sign in with the provider CLIs themselves)", pos[0])
	}
	root, cfg, err := a.load(ctx)
	if err != nil {
		return err
	}
	statuses := a.newEngine(ctx, root, cfg.Config, nil).DetectProviders(ctx, true)
	ready := false
	for _, s := range statuses {
		if s.Enabled && s.Installed && s.Auth.State == provider.AuthOK {
			ready = true
		}
	}
	// Scripts can rely on the exit code: 0 when at least one enabled provider
	// is signed in, 3 (provider unavailable) otherwise.
	var notReady error
	if !ready {
		notReady = fmt.Errorf("%w: %w", router.ErrNoProvider, errReported)
	}
	if a.jsonOut {
		out := map[string]any{}
		for _, s := range statuses {
			out[s.Name] = map[string]any{"installed": s.Installed, "enabled": s.Enabled, "auth": s.Auth, "account": s.Account}
		}
		if err := a.printJSON(out); err != nil {
			return err
		}
		return notReady
	}
	a.out.Title("Native provider authentication")
	var rows [][]string
	for _, s := range statuses {
		state := "NOT INSTALLED"
		detail := installHint(s.Name)
		if s.Installed {
			state = s.Auth.State.Label()
			detail = s.Auth.Method
			if s.Auth.Detail != "" {
				detail = strings.TrimPrefix(detail+"; "+s.Auth.Detail, "; ")
			}
		}
		label := s.DisplayName
		if s.Account != "" {
			label += " (" + s.Account + ")"
		}
		rows = append(rows, []string{label, a.out.Badge(state), detail})
	}
	a.out.Rows(rows)
	a.out.Println()
	a.out.Println(a.out.Dim("ROrchestrator never reads or stores provider credentials; status comes from each CLI's own auth command."))
	if !ready {
		a.out.Warn("no enabled provider is signed in; sign in with `claude` or `agy login` first")
	}
	return notReady
}

func (a *App) cmdProviders(ctx context.Context, args []string) error {
	fs := a.newFlags("providers", "providers [--adapters]")
	adapters := fs.Bool("adapters", false, "show the registered adapters and which optional adapter interfaces each implements")
	if _, err := parse(fs, args); err != nil {
		return err
	}
	root, cfg, err := a.load(ctx)
	if err != nil {
		return err
	}
	statuses := a.newEngine(ctx, root, cfg.Config, nil).DetectProviders(ctx, false)
	if a.jsonOut {
		return a.printJSON(statuses)
	}
	a.out.Title("Providers")
	rows := [][]string{{a.out.Bold("NAME"), a.out.Bold("ENABLED"), a.out.Bold("INSTALLED"), a.out.Bold("VERSION"), a.out.Bold("PATH")}}
	for _, s := range statuses {
		v, p := "-", "-"
		if s.Installed {
			v, p = s.Installation.Version, s.Installation.Path
		}
		rows = append(rows, []string{s.Name + " (" + s.DisplayName + ")", yesNo(s.Enabled), yesNo(s.Installed), v, p})
	}
	a.out.Rows(rows)
	if *adapters {
		a.out.Println()
		a.out.Section("Adapters (compiled in; no code is loaded at run time)")
		frows := [][]string{{a.out.Bold("ADAPTER"), a.out.Bold("MODEL LIST"), a.out.Bold("MODEL SELECTION"), a.out.Bold("CAPABILITIES"), a.out.Bold("ACCOUNTS"), a.out.Bold("INIT"), a.out.Bold("CLEANUP")}}
		for _, s := range statuses {
			f := s.Features
			frows = append(frows, []string{s.Name, yesNo(f.ModelListing), yesNo(f.ModelSelection), yesNo(f.CapabilityAssessment), yesNo(f.EnvBinding), yesNo(f.Initialization), yesNo(f.Cleanup)})
		}
		a.out.Rows(frows)
		a.out.Println(a.out.Dim("  \"no\" means the adapter does not offer that optional feature; it is reported, never treated as an error."))
	}
	return nil
}

func (a *App) cmdVersion(ctx context.Context, args []string) error {
	fs := a.newFlags("version", "version")
	if _, err := parse(fs, args); err != nil {
		return err
	}
	if a.jsonOut {
		return a.printJSON(map[string]string{"name": version.Name, "version": version.Version, "commit": version.Commit, "go": runtime.Version()})
	}
	fmt.Fprintln(a.Stdout, version.Info())
	return nil
}
