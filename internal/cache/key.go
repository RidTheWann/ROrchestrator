// Package cache implements ROrchestrator's native local Cache Intelligence
// Engine for deterministic local computation artifacts (file analysis, symbols,
// dependency graphs, project maps, ranked retrieval, filtered terminal output,
// and parsed configuration metadata).
//
// This package manages ONLY ROrchestrator's local artifact cache. It is
// strictly independent of provider-managed prompt caching (Claude Code /
// Antigravity) and never touches provider credentials or private provider state.
package cache

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"sort"
	"strconv"
	"strings"
)

// ArtifactType classifies the kind of deterministic local artifact stored in
// the cache.
type ArtifactType string

// Supported local artifact types.
const (
	ArtifactFileAnalysis ArtifactType = "file_analysis"
	ArtifactProjectMap   ArtifactType = "project_map"
	ArtifactRetrieval    ArtifactType = "retrieval"
	ArtifactOutputFilter ArtifactType = "output_filter"
	ArtifactConfigMeta   ArtifactType = "config_meta"
)

// KeySpec specifies every deterministic input that contributes to a cache key.
// Identical valid specs produce identical SHA-256 keys; changing any field
// produces a distinct key.
type KeySpec struct {
	ArtifactType     ArtifactType
	SchemaVersion    int
	GeneratorVersion string
	Namespace        string            // optional disambiguator (e.g. relative file path)
	InputHash        string            // SHA-256 hex digest of primary input content
	ConfigHash       string            // SHA-256 hex digest of relevant configuration
	Dependencies     map[string]string // sorted dependency name/path -> content hash
}

// ComputeKey produces a deterministic 64-character lowercase SHA-256 hex key
// from spec. Length-prefixed framing prevents boundary collisions between
// adjacent fields.
func ComputeKey(spec KeySpec) (string, error) {
	if spec.ArtifactType == "" {
		return "", fmt.Errorf("cache key requires artifact type")
	}
	if spec.SchemaVersion < 1 {
		return "", fmt.Errorf("cache key requires schema version >= 1")
	}
	if spec.GeneratorVersion == "" {
		return "", fmt.Errorf("cache key requires generator version")
	}
	if spec.InputHash == "" && len(spec.Dependencies) == 0 {
		return "", fmt.Errorf("cache key requires input hash or dependencies")
	}

	h := sha256.New()
	writeField := func(name, val string) {
		_, _ = h.Write([]byte(name))
		_, _ = h.Write([]byte("="))
		_, _ = h.Write([]byte(strconv.Itoa(len(val))))
		_, _ = h.Write([]byte(":"))
		_, _ = h.Write([]byte(val))
		_, _ = h.Write([]byte("\x00"))
	}

	writeField("v", "1")
	writeField("type", string(spec.ArtifactType))
	writeField("schema", strconv.Itoa(spec.SchemaVersion))
	writeField("gen", spec.GeneratorVersion)
	writeField("ns", spec.Namespace)
	writeField("in", spec.InputHash)
	writeField("cfg", spec.ConfigHash)

	if len(spec.Dependencies) > 0 {
		keys := make([]string, 0, len(spec.Dependencies))
		for k := range spec.Dependencies {
			keys = append(keys, k)
		}
		sort.Strings(keys)
		writeField("dep_count", strconv.Itoa(len(keys)))
		for _, k := range keys {
			writeField("dep_k", k)
			writeField("dep_v", spec.Dependencies[k])
		}
	} else {
		writeField("dep_count", "0")
	}

	return hex.EncodeToString(h.Sum(nil)), nil
}

// HashBytes returns the lowercase hex SHA-256 digest of b.
func HashBytes(b []byte) string {
	sum := sha256.Sum256(b)
	return hex.EncodeToString(sum[:])
}

// HashString returns the lowercase hex SHA-256 digest of s.
func HashString(s string) string {
	return HashBytes([]byte(s))
}

// HashJSON marshals v to canonical JSON (Go's encoding/json sorts map keys
// deterministically) and returns its SHA-256 hex digest.
func HashJSON(v any) (string, error) {
	b, err := json.Marshal(v)
	if err != nil {
		return "", err
	}
	return HashBytes(b), nil
}

// IsValidKey reports whether k is a valid 64-character lowercase hex SHA-256
// digest. Enforcing this prevents path traversal when keys map to filenames.
func IsValidKey(k string) bool {
	if len(k) != 64 {
		return false
	}
	for i := 0; i < len(k); i++ {
		c := k[i]
		if !((c >= '0' && c <= '9') || (c >= 'a' && c <= 'f')) {
			return false
		}
	}
	return true
}

// ShortKey returns a compact 12-character prefix of a cache key for display.
func ShortKey(k string) string {
	if len(k) > 12 {
		return k[:12]
	}
	return k
}

// CloneDeps returns a shallow copy of a dependency map.
func CloneDeps(deps map[string]string) map[string]string {
	if len(deps) == 0 {
		return nil
	}
	out := make(map[string]string, len(deps))
	for k, v := range deps {
		out[strings.TrimSpace(k)] = v
	}
	return out
}
