package cache

import (
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/fsutil"
)

// storage handles atomic content-addressed persistence under <dir>/objects/.
type storage struct {
	root    string // e.g. <project>/.rorch/cache
	objects string // <root>/objects
}

func newStorage(root string) *storage {
	return &storage{
		root:    root,
		objects: filepath.Join(root, "objects"),
	}
}

// entryPath maps a validated 64-char SHA-256 key to a sharded path under
// objects/<2-hex>/<key>.json and enforces containment within the cache root.
func (s *storage) entryPath(key string) (string, error) {
	if !IsValidKey(key) {
		return "", fmt.Errorf("%w: %q", ErrInvalidKey, key)
	}
	rel := filepath.Join(key[:2], key+".json")
	p, err := fsutil.SafeJoin(s.objects, rel)
	if err != nil {
		return "", fmt.Errorf("%w: %v", ErrInvalidKey, err)
	}
	return p, nil
}

// write atomically persists an entry and returns bytes written on disk.
func (s *storage) write(e *Entry) (int64, error) {
	p, err := s.entryPath(e.Meta.Key)
	if err != nil {
		return 0, err
	}
	// Entries are derived data that can always be recomputed, and every read
	// verifies their integrity, so they are written atomically but without
	// forcing them to stable storage: a torn entry after a power loss is
	// detected, removed and recomputed. This avoids one fsync per indexed
	// file, which dominates indexing time on slow flash storage.
	if err := fsutil.WriteVersionedJSONNoSync(p, entrySchemaName, entrySchemaVersion, e); err != nil {
		return 0, err
	}
	st, err := os.Stat(p)
	if err != nil {
		return e.Meta.PayloadBytes, nil
	}
	return st.Size(), nil
}

// read loads and validates an entry by key.
// Returns (nil, 0, false, nil) when absent.
// Returns (nil, 0, true, ErrCorruptEntry) when the stored file is malformed,
// schema-incompatible, or fails integrity checks.
func (s *storage) read(key string) (*Entry, int64, time.Time, bool, error) {
	p, err := s.entryPath(key)
	if err != nil {
		return nil, 0, time.Time{}, false, err
	}
	st, err := os.Stat(p)
	if err != nil {
		if errors.Is(err, os.ErrNotExist) {
			return nil, 0, time.Time{}, false, nil
		}
		return nil, 0, time.Time{}, false, err
	}
	var e Entry
	if _, err := fsutil.ReadVersionedJSON(p, entrySchemaName, entrySchemaVersion, &e); err != nil {
		return nil, st.Size(), st.ModTime(), true, fmt.Errorf("%w: %v", ErrCorruptEntry, err)
	}
	if err := e.VerifyIntegrity(key); err != nil {
		return nil, st.Size(), st.ModTime(), true, err
	}
	return &e, st.Size(), st.ModTime(), true, nil
}

// touch updates the file modification time for cross-process LRU tracking.
func (s *storage) touch(key string, now time.Time) {
	p, err := s.entryPath(key)
	if err != nil {
		return
	}
	_ = os.Chtimes(p, now, now)
}

// sizeOf returns the on-disk size of an entry and whether it exists.
func (s *storage) sizeOf(key string) (int64, bool) {
	p, err := s.entryPath(key)
	if err != nil {
		return 0, false
	}
	st, err := os.Stat(p)
	if err != nil {
		return 0, false
	}
	return st.Size(), true
}

// removeQuiet is remove for callers that only need the tracked usage update.
func (s *storage) removeQuiet(key string) (bool, int64) {
	ok, size, _ := s.remove(key)
	return ok, size
}

// usage counts entry files and their sizes from directory metadata only,
// without reading any entry.
func (s *storage) usage() usage {
	u := usage{known: true}
	shards, err := os.ReadDir(s.objects)
	if err != nil {
		return u
	}
	for _, shard := range shards {
		if !shard.IsDir() {
			continue
		}
		files, err := os.ReadDir(filepath.Join(s.objects, shard.Name()))
		if err != nil {
			continue
		}
		for _, f := range files {
			name := f.Name()
			if f.IsDir() || strings.HasPrefix(name, ".") || !strings.HasSuffix(name, ".json") {
				continue
			}
			info, err := f.Info()
			if err != nil {
				continue
			}
			u.entries++
			u.bytes += info.Size()
		}
	}
	return u
}

// sweepDue reports whether the periodic sweep has not run within interval.
func (s *storage) sweepDue(now time.Time, interval time.Duration) bool {
	st, err := os.Stat(filepath.Join(s.root, sweepMarker))
	if err != nil {
		return true
	}
	return now.Sub(st.ModTime()) >= interval
}

// markSwept records the time of a completed sweep.
func (s *storage) markSwept(now time.Time) {
	p := filepath.Join(s.root, sweepMarker)
	if err := os.MkdirAll(s.root, 0o700); err != nil {
		return
	}
	if err := os.WriteFile(p, nil, 0o600); err != nil {
		return
	}
	_ = os.Chtimes(p, now, now)
}

// remove deletes a cached entry by key. Returns true if a file was removed and
// its size in bytes.
func (s *storage) remove(key string) (bool, int64, error) {
	p, err := s.entryPath(key)
	if err != nil {
		return false, 0, err
	}
	return s.removePath(p)
}

func (s *storage) removePath(p string) (bool, int64, error) {
	if !fsutil.WithinRoot(s.objects, p) {
		return false, 0, fmt.Errorf("refusing to delete path outside cache directory")
	}
	var size int64
	if st, err := os.Stat(p); err == nil {
		size = st.Size()
	}
	err := os.Remove(p)
	if err != nil {
		if errors.Is(err, os.ErrNotExist) {
			return false, 0, nil
		}
		return false, 0, err
	}
	return true, size, nil
}

// scan enumerates all entry files currently in the objects directory.
// Corrupt or malformed files are returned with corrupt=true so callers can
// recover from them cleanly.
func (s *storage) scan() ([]diskEntry, error) {
	shards, err := os.ReadDir(s.objects)
	if err != nil {
		if errors.Is(err, os.ErrNotExist) {
			return nil, nil
		}
		return nil, err
	}
	var out []diskEntry
	for _, shard := range shards {
		if !shard.IsDir() {
			continue
		}
		shardDir := filepath.Join(s.objects, shard.Name())
		files, err := os.ReadDir(shardDir)
		if err != nil {
			continue
		}
		for _, f := range files {
			if f.IsDir() {
				continue
			}
			name := f.Name()
			if strings.HasPrefix(name, ".") || !strings.HasSuffix(name, ".json") {
				continue
			}
			full := filepath.Join(shardDir, name)
			info, err := f.Info()
			if err != nil {
				continue
			}
			key := strings.TrimSuffix(name, ".json")
			de := diskEntry{
				key:          key,
				path:         full,
				sizeBytes:    info.Size(),
				lastAccessed: info.ModTime(),
			}
			if !IsValidKey(key) {
				de.corrupt = true
				out = append(out, de)
				continue
			}
			var e Entry
			if _, err := fsutil.ReadVersionedJSON(full, entrySchemaName, entrySchemaVersion, &e); err != nil {
				de.corrupt = true
				out = append(out, de)
				continue
			}
			if err := e.VerifyIntegrity(key); err != nil {
				de.corrupt = true
				out = append(out, de)
				continue
			}
			de.artifactType = e.Meta.ArtifactType
			de.expiresAt = e.Meta.ExpiresAt
			de.meta = e.Meta
			if e.Meta.LastAccessedAt.After(de.lastAccessed) {
				de.lastAccessed = e.Meta.LastAccessedAt
			}
			out = append(out, de)
		}
	}
	return out, nil
}
