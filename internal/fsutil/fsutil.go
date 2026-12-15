// Package fsutil provides safe file-system helpers: atomic writes, versioned
// JSON persistence and project-root containment checks.
package fsutil

import (
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
)

// AtomicWrite writes data to path by writing a temporary file in the same
// directory and renaming it over the destination. The rename is atomic on
// POSIX file systems, so readers never observe a partially written file.
func AtomicWrite(path string, data []byte, perm os.FileMode) error {
	return atomicWrite(path, data, perm, true)
}

// AtomicWriteNoSync is AtomicWrite without forcing the data to stable
// storage before the rename. Readers still never observe a partially
// written file while the system runs, but after a power loss the file may be
// empty or truncated. Use it only for data that is verified on read and can
// be recomputed, such as cache entries.
func AtomicWriteNoSync(path string, data []byte, perm os.FileMode) error {
	return atomicWrite(path, data, perm, false)
}

func atomicWrite(path string, data []byte, perm os.FileMode, sync bool) error {
	dir := filepath.Dir(path)
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return fmt.Errorf("create directory %s: %w", dir, err)
	}
	tmp, err := os.CreateTemp(dir, "."+filepath.Base(path)+".tmp-*")
	if err != nil {
		return fmt.Errorf("create temp file: %w", err)
	}
	tmpName := tmp.Name()
	cleanup := func() { _ = os.Remove(tmpName) }
	if _, err := tmp.Write(data); err != nil {
		tmp.Close()
		cleanup()
		return fmt.Errorf("write temp file: %w", err)
	}
	if sync {
		if err := tmp.Sync(); err != nil {
			tmp.Close()
			cleanup()
			return fmt.Errorf("sync temp file: %w", err)
		}
	}
	if err := tmp.Close(); err != nil {
		cleanup()
		return fmt.Errorf("close temp file: %w", err)
	}
	if err := os.Chmod(tmpName, perm); err != nil {
		cleanup()
		return fmt.Errorf("chmod temp file: %w", err)
	}
	if err := os.Rename(tmpName, path); err != nil {
		cleanup()
		return fmt.Errorf("rename temp file: %w", err)
	}
	return nil
}

// Envelope wraps persisted JSON documents with a schema version so stored data
// can be migrated or rejected safely when the format changes.
type Envelope struct {
	Schema  string          `json:"schema"`
	Version int             `json:"version"`
	Data    json.RawMessage `json:"data"`
	// Checksum is the SHA-256 of Data, written by WriteVersionedJSONSum.
	// Readers verify it when present; documents without one are accepted.
	Checksum string `json:"checksum,omitempty"`
}

// ErrCorrupt is returned when a stored document fails its checksum.
var ErrCorrupt = errors.New("stored data is corrupt")

// ErrSchemaMismatch is returned when a stored document has an unexpected
// schema name or a newer version than this binary understands.
var ErrSchemaMismatch = errors.New("stored data schema mismatch")

// WriteVersionedJSON atomically writes v wrapped in an Envelope.
func WriteVersionedJSON(path, schema string, version int, v any) error {
	raw, err := json.Marshal(v)
	if err != nil {
		return err
	}
	env := Envelope{Schema: schema, Version: version, Data: raw}
	out, err := json.MarshalIndent(env, "", "  ")
	if err != nil {
		return err
	}
	return AtomicWrite(path, append(out, '\n'), 0o600)
}

// WriteVersionedJSONNoSync is WriteVersionedJSON using AtomicWriteNoSync,
// for recomputable data that is verified on read.
func WriteVersionedJSONNoSync(path, schema string, version int, v any) error {
	raw, err := json.Marshal(v)
	if err != nil {
		return err
	}
	env := Envelope{Schema: schema, Version: version, Data: raw}
	out, err := json.MarshalIndent(env, "", "  ")
	if err != nil {
		return err
	}
	return AtomicWriteNoSync(path, append(out, '\n'), 0o600)
}

// WriteVersionedJSONSum is WriteVersionedJSON with a checksum over the
// data, so later reads detect partial or edited documents.
func WriteVersionedJSONSum(path, schema string, version int, v any) error {
	raw, err := json.Marshal(v)
	if err != nil {
		return err
	}
	sum := sha256.Sum256(raw)
	env := Envelope{Schema: schema, Version: version, Data: raw, Checksum: hex.EncodeToString(sum[:])}
	out, err := json.MarshalIndent(env, "", "  ")
	if err != nil {
		return err
	}
	return AtomicWrite(path, append(out, '\n'), 0o600)
}

// ReadVersionedJSON reads an Envelope from path into v. It returns
// os.ErrNotExist (wrapped) when the file is absent and ErrSchemaMismatch when
// the schema differs or the version is newer than maxVersion. The stored
// version is returned so callers can migrate older data.
func ReadVersionedJSON(path, schema string, maxVersion int, v any) (int, error) {
	b, err := os.ReadFile(path)
	if err != nil {
		return 0, err
	}
	var env Envelope
	if err := json.Unmarshal(b, &env); err != nil {
		return 0, fmt.Errorf("parse %s: %w", path, err)
	}
	if env.Checksum != "" {
		// json.RawMessage keeps the indented form; checksums cover the
		// compact encoding that was written.
		var buf bytes.Buffer
		if err := json.Compact(&buf, env.Data); err != nil {
			return env.Version, fmt.Errorf("%w: %s: %v", ErrCorrupt, path, err)
		}
		sum := sha256.Sum256(buf.Bytes())
		if hex.EncodeToString(sum[:]) != env.Checksum {
			return env.Version, fmt.Errorf("%w: %s: checksum mismatch", ErrCorrupt, path)
		}
	}
	if env.Schema != schema || env.Version > maxVersion || env.Version < 1 {
		return env.Version, fmt.Errorf("%w: %s has schema %q v%d, want %q <= v%d",
			ErrSchemaMismatch, path, env.Schema, env.Version, schema, maxVersion)
	}
	if err := json.Unmarshal(env.Data, v); err != nil {
		return env.Version, fmt.Errorf("decode %s: %w", path, err)
	}
	return env.Version, nil
}

// WithinRoot reports whether target, after resolving symlinks where possible,
// is located inside root. It is used to stop any operation from touching files
// outside the project.
func WithinRoot(root, target string) bool {
	r, err := resolve(root)
	if err != nil {
		return false
	}
	t, err := resolve(target)
	if err != nil {
		return false
	}
	rel, err := filepath.Rel(r, t)
	if err != nil {
		return false
	}
	return rel == "." || (rel != ".." && !strings.HasPrefix(rel, ".."+string(filepath.Separator)) && !filepath.IsAbs(rel))
}

// resolve returns an absolute, symlink-resolved path. For paths that do not
// exist yet it resolves the deepest existing parent and re-appends the rest.
func resolve(p string) (string, error) {
	abs, err := filepath.Abs(p)
	if err != nil {
		return "", err
	}
	if r, err := filepath.EvalSymlinks(abs); err == nil {
		return r, nil
	}
	parent := filepath.Dir(abs)
	if parent == abs {
		return abs, nil
	}
	rp, err := resolve(parent)
	if err != nil {
		return "", err
	}
	return filepath.Join(rp, filepath.Base(abs)), nil
}

// SafeJoin joins rel onto root and returns an error if the result escapes root.
func SafeJoin(root, rel string) (string, error) {
	if filepath.IsAbs(rel) {
		return "", fmt.Errorf("path %q must be relative to the project", rel)
	}
	p := filepath.Join(root, rel)
	if !WithinRoot(root, p) {
		return "", fmt.Errorf("path %q escapes the project root", rel)
	}
	return p, nil
}
