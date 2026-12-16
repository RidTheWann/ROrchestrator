package cache

import (
	"os"
	"path/filepath"
	"strings"

	"github.com/RidTheWann/ROrchestrator/internal/fsutil"
	"github.com/RidTheWann/ROrchestrator/internal/security"
)

// InvalidateKey deletes a single cache entry by key.
func (c *Cache) InvalidateKey(key string) (bool, error) {
	if c == nil {
		return false, nil
	}
	c.mu.Lock()
	defer c.mu.Unlock()
	removed, size, err := c.store.remove(key)
	if err != nil {
		return false, err
	}
	c.forgetLocked(removed, size)
	if removed {
		c.forgetMetaLocked(key)
		c.stats.recordInvalidated(1)
	}
	return removed, nil
}

// InvalidateByPath invalidates every cache entry whose dependencies or
// namespace reference relPath (slash-normalized).
func (c *Cache) InvalidateByPath(relPath string) (int, error) {
	if c == nil {
		return 0, nil
	}
	norm := filepath.ToSlash(strings.TrimSpace(relPath))
	if norm == "" {
		return 0, nil
	}
	return c.InvalidateWhere(func(meta Metadata) bool {
		if filepath.ToSlash(meta.Namespace) == norm {
			return true
		}
		_, ok := meta.Dependencies[norm]
		return ok
	})
}

// InvalidateByArtifact invalidates every entry of the given artifact type.
func (c *Cache) InvalidateByArtifact(t ArtifactType) (int, error) {
	if c == nil {
		return 0, nil
	}
	return c.InvalidateWhere(func(meta Metadata) bool {
		return meta.ArtifactType == t
	})
}

// InvalidateWhere removes every entry matching predicate (plus any corrupt
// entries encountered during the scan).
func (c *Cache) InvalidateWhere(predicate func(Metadata) bool) (int, error) {
	if c == nil {
		return 0, nil
	}
	c.mu.Lock()
	defer c.mu.Unlock()
	// Metadata comes from the manifest for unchanged entries, so this does
	// not read (let alone hash) every entry on every file change.
	entries, err := c.scanLocked()
	if err != nil {
		return 0, err
	}
	removed := 0
	for _, de := range entries {
		if de.corrupt {
			if ok, sz := c.store.removePathIfUnchanged(de.path, de.stat); ok {
				c.forgetLocked(ok, sz)
				c.stats.recordCorruption()
				removed++
			}
			continue
		}
		if predicate(de.meta) {
			if ok, sz := c.store.removePathIfUnchanged(de.path, de.stat); ok {
				c.forgetLocked(ok, sz)
				c.forgetMetaLocked(de.key)
				c.stats.recordInvalidated(1)
				removed++
			}
		}
	}
	c.saveMetaLocked()
	return removed, nil
}

// ValidateDepsAgainstHashes verifies that every dependency recorded in meta
// still exists in currentHashes with the exact same content hash.
func ValidateDepsAgainstHashes(deps map[string]string, currentHashes map[string]string) bool {
	if len(deps) == 0 {
		return true
	}
	for depPath, wantHash := range deps {
		if security.IsSecretPath(depPath) {
			return false
		}
		got, ok := currentHashes[depPath]
		if !ok || got != wantHash {
			return false
		}
	}
	return true
}

// ValidateDepsOnDisk verifies that every relative file path in deps exists
// inside projectRoot, is not a secret path, and matches its recorded SHA-256
// content hash on disk.
func ValidateDepsOnDisk(projectRoot string, deps map[string]string) bool {
	if len(deps) == 0 {
		return true
	}
	for depPath, wantHash := range deps {
		if security.IsSecretPath(depPath) {
			return false
		}
		abs, err := fsutil.SafeJoin(projectRoot, filepath.FromSlash(depPath))
		if err != nil {
			return false
		}
		data, err := os.ReadFile(abs)
		if err != nil {
			return false
		}
		if HashBytes(data) != wantHash {
			return false
		}
	}
	return true
}
