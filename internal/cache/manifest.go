package cache

import (
	"errors"
	"os"
	"path/filepath"

	"github.com/RidTheWann/ROrchestrator/internal/fsutil"
)

// The manifest is a small, rebuildable index of entry metadata (artifact
// type, dependencies, expiry, ...) keyed by entry key and tagged with the
// size and modification time of the entry file it was read from. Operations
// that need metadata for every entry (InvalidateWhere, Prune, Inspect) reuse
// a record while the file's stat still matches and read only new or rewritten
// entries, instead of reading, parsing and hashing every entry each time.
// Payload integrity is verified lazily when an entry is read by Get, and on
// demand by Verify.
//
// The manifest is only a memo validated against the file system: a stale,
// missing or concurrently rewritten manifest costs re-reading some entries,
// never a wrong result.
const (
	manifestFile          = "manifest.json"
	manifestSchemaName    = "rorch.cache.manifest"
	manifestSchemaVersion = 1
)

// metaRecord is the manifest record of one entry file.
type metaRecord struct {
	Size    int64    `json:"size"`
	ModTime int64    `json:"mtime_ns"`
	Meta    Metadata `json:"meta"`
}

func (r metaRecord) matches(st fileStat) bool {
	return r.Size == st.size && r.ModTime == st.mod.UnixNano()
}

// metaIndex is the in-memory manifest. It is guarded by Cache.mu.
type metaIndex struct {
	loaded  bool
	dirty   bool
	records map[string]metaRecord
}

type manifestDoc struct {
	Entries map[string]metaRecord `json:"entries"`
}

func (c *Cache) manifestPath() string { return filepath.Join(c.dir, manifestFile) }

// loadMetaLocked loads the persisted manifest once. c.mu must be held for
// writing.
func (c *Cache) loadMetaLocked() {
	if c.meta.loaded {
		return
	}
	c.meta = metaIndex{loaded: true, records: map[string]metaRecord{}}
	var doc manifestDoc
	if _, err := fsutil.ReadVersionedJSON(c.manifestPath(), manifestSchemaName, manifestSchemaVersion, &doc); err == nil && doc.Entries != nil {
		c.meta.records = doc.Entries
	}
}

// saveMetaLocked persists the manifest when it changed (best effort).
// c.mu must be held for writing.
func (c *Cache) saveMetaLocked() {
	if !c.meta.loaded || !c.meta.dirty {
		return
	}
	if len(c.meta.records) == 0 {
		if err := os.Remove(c.manifestPath()); err == nil || errors.Is(err, os.ErrNotExist) {
			c.meta.dirty = false
		}
		return
	}
	if err := fsutil.WriteVersionedJSONNoSync(c.manifestPath(), manifestSchemaName, manifestSchemaVersion,
		manifestDoc{Entries: c.meta.records}); err == nil {
		c.meta.dirty = false
	}
}

// recordMetaLocked records the metadata of an entry file just written.
func (c *Cache) recordMetaLocked(key string, st fileStat, meta Metadata) {
	if !c.meta.loaded {
		return
	}
	c.meta.records[key] = metaRecord{Size: st.size, ModTime: st.mod.UnixNano(), Meta: meta}
	c.meta.dirty = true
}

// touchMetaLocked updates the stat of a record after its file was touched.
func (c *Cache) touchMetaLocked(key string, st fileStat) {
	if !c.meta.loaded {
		return
	}
	if rec, ok := c.meta.records[key]; ok {
		rec.Size, rec.ModTime = st.size, st.mod.UnixNano()
		c.meta.records[key] = rec
		c.meta.dirty = true
	}
}

// forgetMetaLocked drops the record of a removed entry.
func (c *Cache) forgetMetaLocked(key string) {
	if !c.meta.loaded {
		return
	}
	if _, ok := c.meta.records[key]; ok {
		delete(c.meta.records, key)
		c.meta.dirty = true
	}
}

// scanLocked lists every entry with its metadata. Metadata comes from the
// manifest when the entry file is unchanged; otherwise only the entry's
// metadata is read (no payload hashing). Entries whose metadata cannot be
// parsed are returned with corrupt=true. c.mu must be held for writing.
func (c *Cache) scanLocked() ([]diskEntry, error) {
	files, err := c.store.list()
	if err != nil {
		return nil, err
	}
	c.loadMetaLocked()
	seen := make(map[string]bool, len(files))
	out := files[:0]
	for _, de := range files {
		if de.corrupt {
			out = append(out, de)
			continue
		}
		rec, ok := c.meta.records[de.key]
		if !ok || !rec.matches(de.stat) {
			meta, st, err := c.store.readMeta(de.path, de.key)
			if errors.Is(err, os.ErrNotExist) {
				c.forgetMetaLocked(de.key) // removed concurrently
				continue
			}
			if st != (fileStat{}) {
				de.stat, de.sizeBytes, de.lastAccessed = st, st.size, st.mod
			}
			if err != nil {
				de.corrupt = true
				c.forgetMetaLocked(de.key)
				out = append(out, de)
				continue
			}
			rec = metaRecord{Size: st.size, ModTime: st.mod.UnixNano(), Meta: meta}
			c.meta.records[de.key] = rec
			c.meta.dirty = true
		}
		seen[de.key] = true
		de.meta = rec.Meta
		de.artifactType = rec.Meta.ArtifactType
		de.expiresAt = rec.Meta.ExpiresAt
		if rec.Meta.LastAccessedAt.After(de.lastAccessed) {
			de.lastAccessed = rec.Meta.LastAccessedAt
		}
		out = append(out, de)
	}
	for k := range c.meta.records {
		if !seen[k] {
			delete(c.meta.records, k)
			c.meta.dirty = true
		}
	}
	c.saveMetaLocked()
	return out, nil
}
