package config

import (
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"os"
	"path/filepath"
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
	"quality.commands",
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
			if err := decodeOnto(buf.Bytes(), cfg); err != nil {
				return nil, fmt.Errorf("project config %s: %w", pp, err)
			}
			l.ProjectLoaded = true
		} else if !errors.Is(err, os.ErrNotExist) {
			return nil, err
		}
	}
	if err := cfg.Validate(); err != nil {
		return nil, err
	}
	return l, nil
}

// decodeOnto decodes TOML onto an existing config so unspecified keys keep
// their current values. Unknown keys are rejected to catch typos.
func decodeOnto(b []byte, cfg *Config) error {
	md, err := toml.NewDecoder(bytes.NewReader(b)).Decode(cfg)
	if err != nil {
		return err
	}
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

func deleteKey(m map[string]any, dotted string) bool {
	parts := strings.Split(dotted, ".")
	cur := m
	for i, p := range parts {
		v, ok := cur[p]
		if !ok {
			return false
		}
		if i == len(parts)-1 {
			delete(cur, p)
			return true
		}
		next, ok := v.(map[string]any)
		if !ok {
			return false
		}
		cur = next
	}
	return false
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
