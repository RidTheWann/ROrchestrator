package cache

import (
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strings"
	"sync/atomic"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/fsutil"
)

// storage handles atomic content-addressed persistence under <dir>/objects/.
type storage struct {
	root    string // e.g. <project>/.rorch/cache
	objects string // <root>/objects
	// fullReads and metaReads count entry files read in full (with payload
	// verification) and for metadata only; tests use them to prove that hot
	// paths do not read every entry.
	fullReads atomic.Int64
	metaReads atomic.Int64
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

// fileStat identifies one version of an entry file on disk. Entries are
// replaced by atomic rename, so a rewrite changes the modification time (and
// usually the size): an operation that decided to delete an entry based on an
// earlier read compares the stat first and leaves a freshly written entry
// alone.
type fileStat struct {
	size int64
	mod  time.Time
}

func statOf(info os.FileInfo) fileStat { return fileStat{size: info.Size(), mod: info.ModTime()} }

func (a fileStat) same(b fileStat) bool { return a.size == b.size && a.mod.Equal(b.mod) }

// read loads and fully validates an entry by key, including the payload
// SHA-256. The returned stat describes exactly the bytes that were read.
// Returns (nil, {}, false, nil) when absent.
// Returns (nil, stat, true, ErrCorruptEntry) when the stored file is
// malformed, schema-incompatible, or fails integrity checks.
func (s *storage) read(key string) (*Entry, fileStat, bool, error) {
	p, err := s.entryPath(key)
	if err != nil {
		return nil, fileStat{}, false, err
	}
	s.fullReads.Add(1)
	f, err := os.Open(p)
	if err != nil {
		if errors.Is(err, os.ErrNotExist) {
			return nil, fileStat{}, false, nil
		}
		return nil, fileStat{}, false, err
	}
	defer f.Close()
	info, err := f.Stat()
	if err != nil {
		return nil, fileStat{}, false, err
	}
	st := statOf(info)
	b, err := io.ReadAll(f)
	if err != nil {
		return nil, st, true, fmt.Errorf("%w: %v", ErrCorruptEntry, err)
	}
	var e Entry
	if err := decodeEnvelope(b, &e); err != nil {
		return nil, st, true, fmt.Errorf("%w: %v", ErrCorruptEntry, err)
	}
	if err := e.VerifyIntegrity(key); err != nil {
		return nil, st, true, err
	}
	return &e, st, true, nil
}

// readMeta loads only the metadata of the entry file at path and checks its
// structure, without hashing the payload (that is verified lazily by read on
// Get, and by Cache.Verify).
func (s *storage) readMeta(path, key string) (Metadata, fileStat, error) {
	s.metaReads.Add(1)
	f, err := os.Open(path)
	if err != nil {
		return Metadata{}, fileStat{}, err
	}
	defer f.Close()
	info, err := f.Stat()
	if err != nil {
		return Metadata{}, fileStat{}, err
	}
	b, err := io.ReadAll(f)
	if err != nil {
		return Metadata{}, statOf(info), err
	}
	var e struct {
		Meta Metadata `json:"meta"`
	}
	if err := decodeEnvelope(b, &e); err != nil {
		return Metadata{}, statOf(info), fmt.Errorf("%w: %v", ErrCorruptEntry, err)
	}
	if err := checkMeta(e.Meta, key); err != nil {
		return Metadata{}, statOf(info), err
	}
	return e.Meta, statOf(info), nil
}

// decodeEnvelope decodes a versioned cache entry document into v.
func decodeEnvelope(b []byte, v any) error {
	var env fsutil.Envelope
	if err := json.Unmarshal(b, &env); err != nil {
		return err
	}
	if env.Schema != entrySchemaName || env.Version < 1 || env.Version > entrySchemaVersion {
		return fmt.Errorf("%w: schema %q v%d", fsutil.ErrSchemaMismatch, env.Schema, env.Version)
	}
	return json.Unmarshal(env.Data, v)
}

// touch updates the file modification time for cross-process LRU tracking
// and returns the entry's new stat.
func (s *storage) touch(key string, now time.Time) (fileStat, bool) {
	p, err := s.entryPath(key)
	if err != nil {
		return fileStat{}, false
	}
	if err := os.Chtimes(p, now, now); err != nil {
		return fileStat{}, false
	}
	info, err := os.Stat(p)
	if err != nil {
		return fileStat{}, false
	}
	return statOf(info), true
}

// statKey returns the current stat of an entry.
func (s *storage) statKey(key string) (fileStat, bool) {
	p, err := s.entryPath(key)
	if err != nil {
		return fileStat{}, false
	}
	info, err := os.Stat(p)
	if err != nil {
		return fileStat{}, false
	}
	return statOf(info), true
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

// removeIfUnchanged deletes the entry for key only if it is still the
// version described by want. A concurrent writer (another goroutine or
// process) that replaced the entry after it was read keeps its fresh entry.
// A tiny cross-process window between the stat and the delete remains; it
// only costs a recomputation, never a wrong hit.
func (s *storage) removeIfUnchanged(key string, want fileStat) (bool, int64) {
	p, err := s.entryPath(key)
	if err != nil {
		return false, 0
	}
	return s.removePathIfUnchanged(p, want)
}

// removePathIfUnchanged is removeIfUnchanged for an entry path.
func (s *storage) removePathIfUnchanged(p string, want fileStat) (bool, int64) {
	info, err := os.Stat(p)
	if err != nil || !statOf(info).same(want) {
		return false, 0
	}
	ok, size, _ := s.removePath(p)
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

// list enumerates the entry files in the objects directory from directory
// metadata only (name, size, modification time), without reading any entry.
// Files whose names are not valid keys are returned with corrupt=true.
func (s *storage) list() ([]diskEntry, error) {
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
			info, err := f.Info()
			if err != nil {
				continue
			}
			key := strings.TrimSuffix(name, ".json")
			out = append(out, diskEntry{
				key:          key,
				path:         filepath.Join(shardDir, name),
				sizeBytes:    info.Size(),
				stat:         statOf(info),
				lastAccessed: info.ModTime(),
				corrupt:      !IsValidKey(key),
			})
		}
	}
	return out, nil
}
