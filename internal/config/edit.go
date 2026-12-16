package config

import (
	"bytes"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"strconv"
	"strings"

	"github.com/BurntSushi/toml"

	"github.com/RidTheWann/ROrchestrator/internal/fsutil"
)

// ParseValue infers a TOML value from command-line text: booleans, integers,
// JSON arrays, otherwise a string.
func ParseValue(s string) any {
	switch strings.ToLower(s) {
	case "true":
		return true
	case "false":
		return false
	}
	if i, err := strconv.ParseInt(s, 10, 64); err == nil {
		return i
	}
	if strings.HasPrefix(strings.TrimSpace(s), "[") {
		var arr []any
		if err := json.Unmarshal([]byte(s), &arr); err == nil {
			return arr
		}
	}
	return s
}

// SetKey sets a dotted key in the TOML file at path, validating the result
// against the full schema before writing it atomically.
func SetKey(path, dotted string, value any) error {
	raw := map[string]any{}
	if b, err := os.ReadFile(path); err == nil {
		if _, err := toml.NewDecoder(bytes.NewReader(b)).Decode(&raw); err != nil {
			return fmt.Errorf("parse %s: %w", path, err)
		}
	} else if !errors.Is(err, os.ErrNotExist) {
		return err
	}
	parts := strings.Split(dotted, ".")
	cur := raw
	for _, p := range parts[:len(parts)-1] {
		next, ok := cur[p].(map[string]any)
		if !ok {
			next = map[string]any{}
			cur[p] = next
		}
		cur = next
	}
	cur[parts[len(parts)-1]] = value
	var buf bytes.Buffer
	if err := toml.NewEncoder(&buf).Encode(raw); err != nil {
		return err
	}
	cfg := Default()
	if err := decodeOnto(buf.Bytes(), cfg); err != nil {
		return err
	}
	if err := cfg.Validate(); err != nil {
		return err
	}
	return fsutil.AtomicWrite(path, buf.Bytes(), 0o600)
}

// GetKey returns the effective value of a dotted key from c.
func GetKey(c *Config, dotted string) (any, error) {
	b, err := Encode(c)
	if err != nil {
		return nil, err
	}
	raw := map[string]any{}
	if _, err := toml.Decode(string(b), &raw); err != nil {
		return nil, err
	}
	var cur any = raw
	for _, p := range strings.Split(dotted, ".") {
		m, ok := cur.(map[string]any)
		if !ok {
			return nil, fmt.Errorf("unknown key %q", dotted)
		}
		cur, ok = m[p]
		if !ok {
			return nil, fmt.Errorf("unknown key %q", dotted)
		}
	}
	return cur, nil
}

// SetProjectKey sets a dotted key in the project config of root. It keeps
// the file trusted only when the user's own edits are all it holds: the
// file did not exist before (this call created it) or it was already
// trusted. A pre-existing untrusted file, for example one that came with a
// cloned repository, stays untrusted so that changing one harmless setting
// never approves restricted settings the user has not reviewed. It reports
// whether the file is trusted afterwards.
func SetProjectKey(root, dotted string, value any) (trusted bool, err error) {
	path := ProjectConfigPath(root)
	keepTrust := false
	switch b, err := os.ReadFile(path); {
	case err == nil:
		if keepTrust, err = IsTrusted(root, b); err != nil {
			return false, err
		}
	case errors.Is(err, os.ErrNotExist):
		keepTrust = true
	default:
		return false, err
	}
	if err := SetKey(path, dotted, value); err != nil {
		return false, err
	}
	if !keepTrust {
		return false, nil
	}
	if err := Trust(root); err != nil {
		return false, err
	}
	return true, nil
}
