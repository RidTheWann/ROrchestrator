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
	"io/fs"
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

// maxSymlinkHops bounds how many symbolic links resolve follows, like the
// kernel's ELOOP limit, so link cycles cannot loop forever.
const maxSymlinkHops = 40

// errTooManyLinks is returned by resolve for symlink cycles or chains longer
// than maxSymlinkHops.
var errTooManyLinks = errors.New("too many levels of symbolic links")

// resolve returns an absolute, symlink-resolved path. It walks the path one
// component at a time with os.Lstat, following every symbolic link it meets
// (relative or absolute, bounded by maxSymlinkHops) and continuing with the
// rest of the path below the link's target. A link whose target does not
// exist (a dangling link) is still followed lexically to that target, so a
// link such as <root>/evil -> /outside resolves outside root even before
// /outside is created. Components that do not exist and are not links are
// kept as they are, so paths that will be created later resolve to where
// they would be created; ".." after such a component is applied lexically.
func resolve(p string) (string, error) {
	abs, err := filepath.Abs(p)
	if err != nil {
		return "", err
	}
	vol := filepath.VolumeName(abs)
	cur := vol + string(filepath.Separator)
	pending := splitPath(abs[len(vol):])
	hops := 0
	for len(pending) > 0 {
		c := pending[0]
		pending = pending[1:]
		switch c {
		case ".":
			continue
		case "..":
			cur = filepath.Dir(cur)
			continue
		}
		next := filepath.Join(cur, c)
		fi, err := os.Lstat(next)
		if err != nil {
			if missing(err) {
				cur = next
				continue
			}
			return "", err
		}
		if !isLink(fi) {
			cur = next
			continue
		}
		target, err := os.Readlink(next)
		if err != nil {
			if fi.Mode()&os.ModeSymlink == 0 {
				// A Windows reparse point that is not a link.
				cur = next
				continue
			}
			return "", err
		}
		hops++
		if hops > maxSymlinkHops {
			return "", fmt.Errorf("resolve %s: %w", p, errTooManyLinks)
		}
		tvol := filepath.VolumeName(target)
		rest := target[len(tvol):]
		switch {
		case tvol != "":
			cur = tvol + string(filepath.Separator)
		case rest != "" && os.IsPathSeparator(rest[0]):
			// Absolute (or, on Windows, rooted on the current volume).
			cur = filepath.VolumeName(cur) + string(filepath.Separator)
		}
		// A relative target is resolved against the link's directory,
		// which is cur.
		pending = append(splitPath(rest), pending...)
	}
	return normalize(cur), nil
}

// normalize canonicalizes the deepest existing prefix of p, which resolve
// has already freed of symbolic links, with filepath.EvalSymlinks. On Unix
// this is the identity; on Windows it applies the file system's letter case
// and expands 8.3 short names, so a root and a target spelled differently
// still compare equal.
func normalize(p string) string {
	rest := ""
	for q := p; ; {
		if r, err := filepath.EvalSymlinks(q); err == nil {
			if rest == "" {
				return r
			}
			return filepath.Join(r, rest)
		}
		parent := filepath.Dir(q)
		if parent == q {
			return p
		}
		rest = filepath.Join(filepath.Base(q), rest)
		q = parent
	}
}

func splitPath(p string) []string {
	return strings.FieldsFunc(p, func(r rune) bool { return r < 0x80 && os.IsPathSeparator(uint8(r)) })
}

// missing reports whether a Lstat error means the path does not exist
// (ENOENT, or ENOTDIR for a path below a regular file).
func missing(err error) bool {
	if errors.Is(err, fs.ErrNotExist) {
		return true
	}
	var pe *fs.PathError
	return errors.As(err, &pe) && isNotDir(pe.Err)
}

// SafeJoin joins rel onto root and returns an error if the result escapes root.
func SafeJoin(root, rel string) (string, error) {
	// A rooted path ("/etc/passwd", or `\x` on Windows) or one with a volume
	// name ("C:x") is not relative to the project even where IsAbs says no.
	if filepath.IsAbs(rel) || filepath.VolumeName(rel) != "" || (rel != "" && os.IsPathSeparator(rel[0])) {
		return "", fmt.Errorf("path %q must be relative to the project", rel)
	}
	p := filepath.Join(root, rel)
	if !WithinRoot(root, p) {
		return "", fmt.Errorf("path %q escapes the project root", rel)
	}
	return p, nil
}

// ErrSymlinkPath is returned by NoSymlinkParents when a directory on the
// way to a path is a symbolic link.
var ErrSymlinkPath = errors.New("path goes through a symbolic link")

// NoSymlinkParents checks that path lies lexically inside root and that
// none of the directories between root (exclusive) and path (exclusive)
// is a symbolic link or anything other than a directory, so creating,
// writing or removing path cannot be redirected elsewhere through a parent.
// Directories that do not exist yet are fine (os.MkdirAll creates real
// ones). root itself may be reached through links (e.g. /var on macOS), and
// the final element of path is not checked: callers replace or remove a
// link there themselves. The check is not atomic with the caller's later
// file operation.
func NoSymlinkParents(root, path string) error {
	rootAbs, err := filepath.Abs(root)
	if err != nil {
		return err
	}
	p, err := filepath.Abs(path)
	if err != nil {
		return err
	}
	rel, err := filepath.Rel(rootAbs, p)
	if err != nil || rel == ".." || strings.HasPrefix(rel, ".."+string(filepath.Separator)) || filepath.IsAbs(rel) {
		return fmt.Errorf("path %q escapes %q", path, root)
	}
	parts := splitPath(rel)
	cur := rootAbs
	for i := 0; i+1 < len(parts); i++ {
		cur = filepath.Join(cur, parts[i])
		fi, err := os.Lstat(cur)
		if err != nil {
			if missing(err) {
				return nil
			}
			return err
		}
		if fi.Mode()&os.ModeSymlink != 0 || isLink(fi) {
			return fmt.Errorf("%w: %s", ErrSymlinkPath, cur)
		}
		if !fi.IsDir() {
			return fmt.Errorf("%s is not a directory", cur)
		}
	}
	return nil
}
