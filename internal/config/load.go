package config

import (
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"reflect"
	"runtime"
	"sort"
	"strings"

	"github.com/BurntSushi/toml"

	"github.com/RidTheWann/ROrchestrator/internal/fsutil"
)

// ProjectDirName is the per-project data directory.
const ProjectDirName = ".rorch"

// restrictedKeys are settings a repository-provided project config may only
// set once the user has explicitly trusted that config. They control which
// commands run and how much autonomy agents receive, so a cloned repository
// must not be able to grant them to itself.
var restrictedKeys = []string{
	"permissions.policy",
	"permissions.claude_allowed_tools",
	"permissions.claude_disallowed_tools",
	"permissions.allow_personal_tools",
	"computer",
	"quality.commands",
	"quality.command_timeout",
	"security",
	"providers.claude.path",
	"providers.claude.extra_args",
	"providers.antigravity.path",
	"providers.antigravity.extra_args",
}

// Loaded is an effective configuration with its provenance.
type Loaded struct {
	*Config
	UserPath       string
	ProjectPath    string
	UserLoaded     bool
	ProjectLoaded  bool
	ProjectTrusted bool
	// Warnings lists settings that were ignored (for example restricted keys
	// in an untrusted project config).
	Warnings []string
}

// UserConfigDir returns the user configuration directory, following
// XDG_CONFIG_HOME on Unix-like systems (default ~/.config/rorchestrator).
func UserConfigDir() (string, error) {
	if d := os.Getenv("RORCH_CONFIG_DIR"); d != "" {
		return d, nil
	}
	if runtime.GOOS == "windows" {
		d, err := os.UserConfigDir()
		if err != nil {
			return "", err
		}
		return filepath.Join(d, "rorchestrator"), nil
	}
	if x := os.Getenv("XDG_CONFIG_HOME"); x != "" {
		return filepath.Join(x, "rorchestrator"), nil
	}
	home, err := os.UserHomeDir()
	if err != nil {
		return "", err
	}
	return filepath.Join(home, ".config", "rorchestrator"), nil
}

// UserStateDir returns the directory for user-level state such as the trust
// store and provider capability cache (default ~/.local/state/rorchestrator).
func UserStateDir() (string, error) {
	if d := os.Getenv("RORCH_STATE_DIR"); d != "" {
		return d, nil
	}
	if runtime.GOOS == "windows" {
		d, err := os.UserCacheDir()
		if err != nil {
			return "", err
		}
		return filepath.Join(d, "rorchestrator", "state"), nil
	}
	if x := os.Getenv("XDG_STATE_HOME"); x != "" {
		return filepath.Join(x, "rorchestrator"), nil
	}
	home, err := os.UserHomeDir()
	if err != nil {
		return "", err
	}
	return filepath.Join(home, ".local", "state", "rorchestrator"), nil
}

// UserConfigPath returns the user config file path.
func UserConfigPath() (string, error) {
	d, err := UserConfigDir()
	if err != nil {
		return "", err
	}
	return filepath.Join(d, "config.toml"), nil
}

// ProjectConfigPath returns the project config path for a project root.
func ProjectConfigPath(root string) string {
	return filepath.Join(root, ProjectDirName, "config.toml")
}

// Load builds the effective configuration: defaults, then the user config,
// then the project config (restricted keys only when trusted).
func Load(projectRoot string) (*Loaded, error) {
	cfg := Default()
	l := &Loaded{Config: cfg}
	up, err := UserConfigPath()
	if err != nil {
		return nil, err
	}
	l.UserPath = up
	if b, err := os.ReadFile(up); err == nil {
		if err := decodeOnto(b, cfg); err != nil {
			return nil, fmt.Errorf("user config %s: %w", up, err)
		}
		l.UserLoaded = true
	} else if !errors.Is(err, os.ErrNotExist) {
		return nil, err
	}
	if projectRoot != "" {
		pp := ProjectConfigPath(projectRoot)
		l.ProjectPath = pp
		if b, err := os.ReadFile(pp); err == nil {
			trusted, err := IsTrusted(projectRoot, b)
			if err != nil {
				return nil, err
			}
			l.ProjectTrusted = trusted
			raw := map[string]any{}
			if _, err := toml.NewDecoder(bytes.NewReader(b)).Decode(&raw); err != nil {
				return nil, fmt.Errorf("project config %s: %w", pp, err)
			}
			// Account settings are user-level only: a repository can never
			// select, register or reconfigure accounts, trusted or not.
			if deleteKey(raw, "accounts") {
				l.Warnings = append(l.Warnings, fmt.Sprintf("ignored [accounts] from project config %s: account settings are only read from your user config", pp))
			}
			if !trusted {
				for _, k := range restrictedKeys {
					if deleteKey(raw, k) {
						l.Warnings = append(l.Warnings, fmt.Sprintf("ignored %q from untrusted project config (run `rorch config trust` after reviewing %s)", k, pp))
					}
				}
			}
			var buf bytes.Buffer
			if err := toml.NewEncoder(&buf).Encode(raw); err != nil {
				return nil, err
			}
			before := captureRestricted(cfg)
			accountsBefore := cfg.Accounts
			if err := decodeOnto(buf.Bytes(), cfg); err != nil {
				return nil, fmt.Errorf("project config %s: %w", pp, err)
			}
			// Defense in depth: whatever spelling reached the decoder, an
			// untrusted project config cannot change a restricted value.
			if !reflect.DeepEqual(accountsBefore, cfg.Accounts) {
				cfg.Accounts = accountsBefore
				l.Warnings = append(l.Warnings, fmt.Sprintf("ignored account settings from project config %s", pp))
			}
			if !trusted && !reflect.DeepEqual(before, captureRestricted(cfg)) {
				before.restore(cfg)
				l.Warnings = append(l.Warnings, fmt.Sprintf("ignored restricted settings from untrusted project config (run `rorch config trust` after reviewing %s)", pp))
			}
			l.ProjectLoaded = true
		} else if !errors.Is(err, os.ErrNotExist) {
			return nil, err
		}
	}
	if p := NormalizePolicy(cfg.Permissions.Policy); p != "" {
		cfg.Permissions.Policy = p // "manual", "bypass", "ultra-bypass", ...
	}
	if err := cfg.Validate(); err != nil {
		return nil, err
	}
	return l, nil
}

// decodeOnto decodes TOML onto an existing config so unspecified keys keep
// their current values. Unknown keys are rejected to catch typos.
func decodeOnto(b []byte, cfg *Config) error {
	prev := map[string]Provider{}
	for name, p := range cfg.Providers {
		if p != nil {
			prev[name] = *p
		}
	}
	md, err := toml.NewDecoder(bytes.NewReader(b)).Decode(cfg)
	if err != nil {
		return err
	}
	mergeProviders(cfg, prev, md)
	if und := md.Undecoded(); len(und) > 0 {
		keys := make([]string, 0, len(und))
		for _, k := range und {
			keys = append(keys, k.String())
		}
		sort.Strings(keys)
		return fmt.Errorf("unknown configuration keys: %s", strings.Join(keys, ", "))
	}
	return nil
}

// mergeProviders restores the fields of existing providers that the TOML
// document did not set. The decoder replaces map values wholesale, so without
// this `[providers.claude] model = "x"` would reset `enabled` to false.
func mergeProviders(cfg *Config, prev map[string]Provider, md toml.MetaData) {
	defined := func(name, field string) bool {
		for _, k := range md.Keys() {
			if len(k) == 3 && strings.EqualFold(k[0], "providers") && k[1] == name && strings.EqualFold(k[2], field) {
				return true
			}
		}
		return false
	}
	for name, p := range cfg.Providers {
		old, ok := prev[name]
		if !ok || p == nil {
			continue
		}
		merged := old
		if defined(name, "enabled") {
			merged.Enabled = p.Enabled
		}
		if defined(name, "path") {
			merged.Path = p.Path
		}
		if defined(name, "model") {
			merged.Model = p.Model
		}
		if defined(name, "extra_args") {
			merged.ExtraArgs = p.ExtraArgs
		}
		if defined(name, "model_discovery") {
			merged.ModelDiscovery = p.ModelDiscovery
		}
		if defined(name, "quota_aware_routing") {
			merged.QuotaAwareRouting = p.QuotaAwareRouting
		}
		*p = merged
	}
}

// deleteKey removes a dotted key from a decoded TOML document, matching
// every segment case-insensitively: the decoder maps keys onto struct fields
// without regard to case, so `[Security]` must be treated like `[security]`.
// It reports whether anything was removed.
func deleteKey(m map[string]any, dotted string) bool {
	return deleteParts(m, strings.Split(dotted, "."))
}

func deleteParts(m map[string]any, parts []string) bool {
	removed := false
	for k, v := range m {
		if !strings.EqualFold(k, parts[0]) {
			continue
		}
		if len(parts) == 1 {
			delete(m, k)
			removed = true
			continue
		}
		if next, ok := v.(map[string]any); ok && deleteParts(next, parts[1:]) {
			removed = true
		}
	}
	return removed
}

// restrictedValues holds every setting an untrusted project config may not
// change, so Load can detect and undo a change however it was spelled.
type restrictedValues struct {
	Policy        string
	Allowed       []string
	Disallowed    []string
	PersonalTools bool
	Computer      Computer
	Commands      Commands
	Security      Security
	Timeout       Duration
	ProviderPaths map[string]string
	ProviderArgs  map[string][]string
}

func cloneStrings(s []string) []string {
	if s == nil {
		return nil
	}
	return append([]string{}, s...)
}

func cloneArgv(cmds [][]string) [][]string {
	if cmds == nil {
		return nil
	}
	out := make([][]string, len(cmds))
	for i, c := range cmds {
		out[i] = cloneStrings(c)
	}
	return out
}

func captureRestricted(c *Config) restrictedValues {
	r := restrictedValues{
		Policy:        c.Permissions.Policy,
		Allowed:       cloneStrings(c.Permissions.ClaudeAllowedTools),
		Disallowed:    cloneStrings(c.Permissions.ClaudeDisallowedTools),
		PersonalTools: c.Permissions.AllowPersonalTools,
		Computer:      c.Computer,
		Commands: Commands{Build: cloneArgv(c.Quality.Commands.Build), Test: cloneArgv(c.Quality.Commands.Test),
			Lint: cloneArgv(c.Quality.Commands.Lint)},
		Security:      c.Security,
		Timeout:       c.Quality.CommandTimeout,
		ProviderPaths: map[string]string{},
		ProviderArgs:  map[string][]string{},
	}
	for name, p := range c.Providers {
		if p != nil {
			r.ProviderPaths[name] = p.Path
			r.ProviderArgs[name] = cloneStrings(p.ExtraArgs)
		}
	}
	return r
}

func (r restrictedValues) restore(c *Config) {
	c.Permissions.Policy = r.Policy
	c.Permissions.ClaudeAllowedTools = cloneStrings(r.Allowed)
	c.Permissions.ClaudeDisallowedTools = cloneStrings(r.Disallowed)
	c.Permissions.AllowPersonalTools = r.PersonalTools
	c.Computer = r.Computer
	c.Quality.Commands = Commands{Build: cloneArgv(r.Commands.Build), Test: cloneArgv(r.Commands.Test),
		Lint: cloneArgv(r.Commands.Lint)}
	c.Security = r.Security
	c.Quality.CommandTimeout = r.Timeout
	for name, p := range c.Providers {
		if p != nil {
			p.Path = r.ProviderPaths[name]
			p.ExtraArgs = cloneStrings(r.ProviderArgs[name])
		}
	}
}

// Encode renders a configuration as TOML.
func Encode(c *Config) ([]byte, error) {
	var buf bytes.Buffer
	enc := toml.NewEncoder(&buf)
	enc.Indent = ""
	if err := enc.Encode(c); err != nil {
		return nil, err
	}
	return buf.Bytes(), nil
}

// ---- trust store -------------------------------------------------------

type trustStore struct {
	// Projects maps an absolute project root to the SHA-256 of the trusted
	// project config content.
	Projects map[string]string `json:"projects"`
}

func trustPath() (string, error) {
	d, err := UserStateDir()
	if err != nil {
		return "", err
	}
	return filepath.Join(d, "trust.json"), nil
}

func hashBytes(b []byte) string {
	h := sha256.Sum256(b)
	return hex.EncodeToString(h[:])
}

func loadTrust() (*trustStore, string, error) {
	p, err := trustPath()
	if err != nil {
		return nil, "", err
	}
	ts := &trustStore{Projects: map[string]string{}}
	if _, err := fsutil.ReadVersionedJSON(p, "rorch.trust", 1, ts); err != nil && !errors.Is(err, os.ErrNotExist) {
		return nil, p, err
	}
	if ts.Projects == nil {
		ts.Projects = map[string]string{}
	}
	return ts, p, nil
}

// IsTrusted reports whether content is the trusted project config for root.
func IsTrusted(root string, content []byte) (bool, error) {
	ts, _, err := loadTrust()
	if err != nil {
		return false, err
	}
	abs, _ := filepath.Abs(root)
	return ts.Projects[abs] == hashBytes(content), nil
}

// Trust records the current project config of root as trusted.
func Trust(root string) error {
	b, err := os.ReadFile(ProjectConfigPath(root))
	if err != nil {
		return err
	}
	ts, p, err := loadTrust()
	if err != nil {
		return err
	}
	abs, _ := filepath.Abs(root)
	ts.Projects[abs] = hashBytes(b)
	return fsutil.WriteVersionedJSON(p, "rorch.trust", 1, ts)
}
