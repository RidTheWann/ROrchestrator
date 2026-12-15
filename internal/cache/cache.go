package cache

import (
	"encoding/json"
	"errors"
	"fmt"
	"path/filepath"
	"sort"
	"sync"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/store"
)

// Cache is ROrchestrator's local content-addressed artifact cache.
// All operations are safe for concurrent use within a process and use atomic
// writes on disk so concurrent processes never observe partial entries.
type Cache struct {
	mu     sync.RWMutex
	dir    string
	policy Policy
	store  *storage
	stats  *statsTracker
	nowFn  func() time.Time
	// usage is the entry count and size of the cache directory, tracked in
	// memory so a write does not need to read every entry to enforce the
	// policy bounds. It is initialized lazily from a metadata-only listing
	// and corrected by every full prune.
	usage usage
	// sweepChecked records that this instance has already decided whether
	// the periodic sweep of expired and corrupt entries is due.
	sweepChecked bool
}

// sweepInterval is how often a full sweep of expired and corrupt entries runs
// on write, across processes (tracked by the sweepMarker file).
const sweepInterval = 24 * time.Hour

const sweepMarker = "last-sweep"

// usage is the tracked size of the cache directory.
type usage struct {
	known   bool
	entries int
	bytes   int64
}

// forgetLocked updates the tracked usage after an entry was removed.
// c.mu must be held for writing.
func (c *Cache) forgetLocked(removed bool, size int64) {
	if !removed || !c.usage.known {
		return
	}
	c.usage.entries--
	c.usage.bytes -= size
	if c.usage.entries < 0 || c.usage.bytes < 0 {
		c.usage = usage{}
	}
}

// PutOptions configure a single Put call.
type PutOptions struct {
	// TTL overrides the cache-wide policy TTL for this entry when > 0.
	TTL time.Duration
	// ReusedBytes is an optional hint of raw source bytes represented by this
	// artifact (defaults to payload size).
	ReusedBytes int64
	// TrackedDependencies are additional path -> content_hash dependencies
	// discovered while computing the artifact (e.g. selected files in a
	// retrieval result). They are recorded in Metadata.Dependencies for
	// invalidation and validation without changing the deterministic lookup key.
	TrackedDependencies map[string]string
}

// InspectOptions filter entries returned by Inspect.
type InspectOptions struct {
	ArtifactType ArtifactType
	Limit        int
}

// PruneOptions configure cache pruning.
type PruneOptions struct {
	ExpiredOnly bool
	MaxBytes    int64 // overrides policy when > 0
	MaxEntries  int   // overrides policy when > 0
}

// PruneResult summarizes a Prune operation.
type PruneResult struct {
	ExpiredRemoved int   `json:"expired_removed"`
	CorruptRemoved int   `json:"corrupt_removed"`
	EvictedRemoved int   `json:"evicted_removed"`
	BytesFreed     int64 `json:"bytes_freed"`
	RemainingCount int   `json:"remaining_count"`
	RemainingBytes int64 `json:"remaining_bytes"`
	// scanned reports that the cache directory was read, so the remaining
	// figures describe it.
	scanned bool
}

// ClearOptions configure cache clearing.
type ClearOptions struct {
	ResetStats bool
}

// ClearResult summarizes a Clear operation.
type ClearResult struct {
	EntriesRemoved int   `json:"entries_removed"`
	BytesFreed     int64 `json:"bytes_freed"`
}

// Dir returns the local cache directory for a project root (.rorch/cache).
func Dir(projectRoot string) string {
	return filepath.Join(store.Dir(projectRoot), "cache")
}

// Open opens (or initializes lazily) the project's local artifact cache under
// <projectRoot>/.rorch/cache.
func Open(projectRoot string, policy Policy) (*Cache, error) {
	return OpenDir(Dir(projectRoot), policy)
}

// OpenDir opens a cache backed by an explicit directory.
func OpenDir(dir string, policy Policy) (*Cache, error) {
	if err := policy.Validate(); err != nil {
		return nil, err
	}
	p := policy.normalized()
	return &Cache{
		dir:    dir,
		policy: p,
		store:  newStorage(dir),
		stats:  newStatsTracker(),
		nowFn:  func() time.Time { return time.Now().UTC() },
	}, nil
}

// Dir returns the on-disk root directory of this cache instance.
func (c *Cache) Dir() string {
	if c == nil {
		return ""
	}
	return c.dir
}

// Policy returns the active cache policy.
func (c *Cache) Policy() Policy {
	if c == nil {
		return Policy{}
	}
	c.mu.RLock()
	defer c.mu.RUnlock()
	return c.policy
}

// Enabled reports whether this cache is non-nil and enabled.
func (c *Cache) Enabled() bool {
	if c == nil {
		return false
	}
	c.mu.RLock()
	defer c.mu.RUnlock()
	return c.policy.Enabled
}

// Get retrieves and decodes a cached artifact by key into out.
// A cache hit is reported ONLY when a valid, non-expired, integrity-verified
// artifact is actually decoded into out. Corrupt or expired entries are
// automatically removed and reported as cache misses.
func (c *Cache) Get(key string, artifactType ArtifactType, out any) (bool, Metadata, error) {
	return c.GetValidated(key, artifactType, out, nil)
}

// GetValidated retrieves a cached artifact and runs validate(meta) before
// accepting it as a hit. If validate returns false, the entry is invalidated
// and a miss is recorded.
func (c *Cache) GetValidated(key string, artifactType ArtifactType, out any, validate func(Metadata) bool) (bool, Metadata, error) {
	if !c.Enabled() {
		return false, Metadata{}, nil
	}
	start := time.Now()
	if !IsValidKey(key) {
		c.stats.recordMiss(artifactType, time.Since(start))
		return false, Metadata{}, ErrInvalidKey
	}

	c.mu.RLock()
	now := c.nowFn()
	entry, diskBytes, mtime, exists, err := c.store.read(key)
	c.mu.RUnlock()

	if err != nil {
		if errors.Is(err, ErrCorruptEntry) {
			c.mu.Lock()
			c.forgetLocked(c.store.removeQuiet(key))
			c.mu.Unlock()
			c.stats.recordCorruption()
			c.stats.recordMiss(artifactType, time.Since(start))
			return false, Metadata{}, nil
		}
		c.stats.recordMiss(artifactType, time.Since(start))
		return false, Metadata{}, err
	}
	if !exists || entry == nil {
		c.stats.recordMiss(artifactType, time.Since(start))
		return false, Metadata{}, nil
	}
	if artifactType != "" && entry.Meta.ArtifactType != artifactType {
		c.stats.recordMiss(artifactType, time.Since(start))
		return false, Metadata{}, nil
	}
	if entry.Meta.IsExpired(now) {
		c.mu.Lock()
		c.forgetLocked(c.store.removeQuiet(key))
		c.mu.Unlock()
		c.stats.recordInvalidated(1)
		c.stats.recordMiss(entry.Meta.ArtifactType, time.Since(start))
		return false, Metadata{}, nil
	}
	if validate != nil && !validate(entry.Meta) {
		c.mu.Lock()
		c.forgetLocked(c.store.removeQuiet(key))
		c.mu.Unlock()
		c.stats.recordInvalidated(1)
		c.stats.recordMiss(entry.Meta.ArtifactType, time.Since(start))
		return false, Metadata{}, nil
	}
	if out != nil {
		if err := json.Unmarshal(entry.Payload, out); err != nil {
			// Payload failed to decode into the target type: treat as corrupt.
			c.mu.Lock()
			c.forgetLocked(c.store.removeQuiet(key))
			c.mu.Unlock()
			c.stats.recordCorruption()
			c.stats.recordMiss(entry.Meta.ArtifactType, time.Since(start))
			return false, Metadata{}, nil
		}
	}

	// Update LRU recency lazily (at most once per second per entry to avoid
	// unnecessary metadata syscalls during tight loops).
	if now.Sub(mtime) > time.Second {
		c.store.touch(key, now)
	}
	c.stats.recordHit(entry.Meta.ArtifactType, diskBytes, entry.Meta.PayloadBytes, time.Since(start))
	return true, entry.Meta, nil
}

// Put computes the deterministic cache key from spec, verifies that payload
// contains no secret material, and writes the entry atomically.
func (c *Cache) Put(spec KeySpec, payload any, opts PutOptions) (string, error) {
	key, err := ComputeKey(spec)
	if err != nil {
		return "", err
	}
	if !c.Enabled() {
		return key, nil
	}
	start := time.Now()
	raw, err := json.Marshal(payload)
	if err != nil {
		return "", fmt.Errorf("marshal cache payload: %w", err)
	}
	mergedDeps := CloneDeps(spec.Dependencies)
	if len(opts.TrackedDependencies) > 0 {
		if mergedDeps == nil {
			mergedDeps = make(map[string]string, len(opts.TrackedDependencies))
		}
		for k, v := range opts.TrackedDependencies {
			mergedDeps[k] = v
		}
	}
	checkSpec := spec
	checkSpec.Dependencies = mergedDeps
	if err := checkNoSecrets(checkSpec, raw); err != nil {
		return "", err
	}

	c.mu.Lock()
	now := c.nowFn()
	ttl := c.policy.TTL
	if opts.TTL > 0 {
		ttl = opts.TTL
	}
	var exp time.Time
	if ttl > 0 {
		exp = now.Add(ttl)
	}
	entry := &Entry{
		Meta: Metadata{
			Key:              key,
			ArtifactType:     spec.ArtifactType,
			SchemaVersion:    spec.SchemaVersion,
			GeneratorVersion: spec.GeneratorVersion,
			Namespace:        spec.Namespace,
			InputHash:        spec.InputHash,
			ConfigHash:       spec.ConfigHash,
			Dependencies:     mergedDeps,
			CreatedAt:        now,
			LastAccessedAt:   now,
			ExpiresAt:        exp,
			PayloadBytes:     int64(len(raw)),
			PayloadSHA256:    HashBytes(raw),
		},
		Payload: raw,
	}
	prevSize, existed := c.store.sizeOf(key)
	diskBytes, err := c.store.write(entry)
	if err != nil {
		c.mu.Unlock()
		return "", err
	}
	c.stats.recordPut(spec.ArtifactType, diskBytes, time.Since(start))

	// Enforce the policy bounds without reading every entry on every write:
	// the entry count and size are tracked in memory (initialized once from
	// a metadata-only listing), and the full prune, which reads all entries
	// to order them by last access, runs only when a bound is exceeded or
	// the daily sweep of expired and corrupt entries is due. Expired entries
	// are also removed whenever they are read.
	switch {
	case !c.usage.known:
		c.usage = c.store.usage()
	case existed:
		c.usage.bytes += diskBytes - prevSize
	default:
		c.usage.entries++
		c.usage.bytes += diskBytes
	}
	over := (c.policy.MaxBytes > 0 && (c.usage.bytes > c.policy.MaxBytes || diskBytes > c.policy.MaxBytes/4)) ||
		(c.policy.MaxEntries > 0 && c.usage.entries > c.policy.MaxEntries)
	sweep := false
	if !c.sweepChecked {
		c.sweepChecked = true
		sweep = c.store.sweepDue(c.nowFn(), sweepInterval)
	}
	if over || sweep {
		var opts PruneOptions
		if over {
			// Evict to a low-water mark below the limits, so a cache that
			// stays full prunes once every few hundred writes instead of
			// rereading every entry on every write.
			opts = PruneOptions{MaxBytes: lowWater(c.policy.MaxBytes), MaxEntries: lowWater(c.policy.MaxEntries)}
		}
		res := c.pruneLocked(opts)
		if sweep && res.scanned {
			c.store.markSwept(c.nowFn())
		}
		if res.scanned {
			c.usage = usage{known: true, entries: res.RemainingCount, bytes: res.RemainingBytes}
		}
	}
	c.mu.Unlock()
	return key, nil
}

// RecordRecomputed records bytes that had to be recomputed on a cache miss.
func (c *Cache) RecordRecomputed(bytes int64) {
	if c == nil {
		return
	}
	c.stats.recordRecomputed(bytes)
}

// Prune removes expired, corrupt, and LRU-evicted entries according to policy.
func (c *Cache) Prune(opts PruneOptions) (PruneResult, error) {
	if c == nil {
		return PruneResult{}, nil
	}
	c.mu.Lock()
	defer c.mu.Unlock()
	res := c.pruneLocked(opts)
	if res.scanned {
		c.usage = usage{known: true, entries: res.RemainingCount, bytes: res.RemainingBytes}
	}
	return res, nil
}

func (c *Cache) pruneLocked(opts PruneOptions) PruneResult {
	entries, err := c.store.scan()
	if err != nil {
		return PruneResult{}
	}
	pol := c.policy
	if opts.MaxBytes > 0 {
		pol.MaxBytes = opts.MaxBytes
	}
	if opts.MaxEntries > 0 {
		pol.MaxEntries = opts.MaxEntries
	}
	now := c.nowFn()
	expired, corrupt, evicted := selectEvictions(entries, pol, now, opts.ExpiredOnly)

	var res PruneResult
	var totalBefore int64
	for _, e := range entries {
		totalBefore += e.sizeBytes
	}
	for _, e := range expired {
		if ok, sz, _ := c.store.removePath(e.path); ok {
			res.ExpiredRemoved++
			res.BytesFreed += sz
			c.stats.recordInvalidated(1)
		}
	}
	for _, e := range corrupt {
		if ok, sz, _ := c.store.removePath(e.path); ok {
			res.CorruptRemoved++
			res.BytesFreed += sz
			c.stats.recordCorruption()
		}
	}
	for _, e := range evicted {
		if ok, sz, _ := c.store.removePath(e.path); ok {
			res.EvictedRemoved++
			res.BytesFreed += sz
			c.stats.recordEvicted(1)
		}
	}
	removed := res.ExpiredRemoved + res.CorruptRemoved + res.EvictedRemoved
	res.RemainingCount = len(entries) - removed
	if res.RemainingCount < 0 {
		res.RemainingCount = 0
	}
	res.RemainingBytes = totalBefore - res.BytesFreed
	if res.RemainingBytes < 0 {
		res.RemainingBytes = 0
	}
	res.scanned = true
	return res
}

// Clear removes all cached artifact entries under .rorch/cache/objects.
// It never touches .rorch/index.json or any project files.
func (c *Cache) Clear(opts ClearOptions) (ClearResult, error) {
	if c == nil {
		return ClearResult{}, nil
	}
	c.mu.Lock()
	defer c.mu.Unlock()
	c.usage = usage{}
	entries, err := c.store.scan()
	if err != nil {
		return ClearResult{}, err
	}
	var res ClearResult
	for _, e := range entries {
		if ok, sz, _ := c.store.removePath(e.path); ok {
			res.EntriesRemoved++
			res.BytesFreed += sz
		}
	}
	if opts.ResetStats {
		c.stats.resetSession()
		_ = removePersistedStats(c.dir)
	} else if res.EntriesRemoved > 0 {
		c.stats.recordInvalidated(int64(res.EntriesRemoved))
	}
	return res, nil
}

// Inspect returns safe metadata summaries for cached entries (never raw
// payload contents). Most recently accessed entries are returned first.
func (c *Cache) Inspect(opts InspectOptions) ([]InspectItem, error) {
	if c == nil {
		return nil, nil
	}
	c.mu.RLock()
	entries, err := c.store.scan()
	now := c.nowFn()
	c.mu.RUnlock()
	if err != nil {
		return nil, err
	}
	var out []InspectItem
	for _, de := range entries {
		if de.corrupt {
			continue
		}
		if opts.ArtifactType != "" && de.meta.ArtifactType != opts.ArtifactType {
			continue
		}
		out = append(out, InspectItem{
			Key:              de.meta.Key,
			ShortKey:         ShortKey(de.meta.Key),
			ArtifactType:     de.meta.ArtifactType,
			SchemaVersion:    de.meta.SchemaVersion,
			GeneratorVersion: de.meta.GeneratorVersion,
			Namespace:        de.meta.Namespace,
			DependencyCount:  len(de.meta.Dependencies),
			SizeBytes:        de.sizeBytes,
			PayloadBytes:     de.meta.PayloadBytes,
			CreatedAt:        de.meta.CreatedAt,
			LastAccessedAt:   de.lastAccessed,
			ExpiresAt:        de.meta.ExpiresAt,
			Expired:          de.meta.IsExpired(now),
		})
	}
	sort.Slice(out, func(i, j int) bool {
		if !out[i].LastAccessedAt.Equal(out[j].LastAccessedAt) {
			return out[i].LastAccessedAt.After(out[j].LastAccessedAt)
		}
		return out[i].Key < out[j].Key
	})
	if opts.Limit > 0 && len(out) > opts.Limit {
		out = out[:opts.Limit]
	}
	return out, nil
}

// SessionStats returns counters accumulated in this Cache instance since it
// was opened (useful for per-run metrics recording).
func (c *Cache) SessionStats() Snapshot {
	if c == nil {
		return Snapshot{}
	}
	return c.stats.sessionSnapshot()
}

// Stats returns the cumulative cache statistics (persisted + unflushed
// in-process activity) plus live on-disk entry count and storage size.
func (c *Cache) Stats() Snapshot {
	if c == nil {
		return Snapshot{}
	}
	c.mu.RLock()
	persisted := loadPersistedStats(c.dir)
	entries, _ := c.store.scan()
	c.mu.RUnlock()

	c.stats.mu.Lock()
	unflushed := cloneSnapshot(c.stats.unflush)
	c.stats.mu.Unlock()

	persisted.Add(unflushed)
	var liveCount int
	var liveBytes int64
	for _, de := range entries {
		if de.corrupt {
			continue
		}
		liveCount++
		liveBytes += de.sizeBytes
	}
	persisted.CurrentEntries = liveCount
	persisted.CurrentSizeBytes = liveBytes
	persisted.computeAverages()
	return persisted
}

// FlushStats persists any accumulated in-process statistics to disk atomically.
func (c *Cache) FlushStats() error {
	if c == nil {
		return nil
	}
	delta := c.stats.takeUnflushed()
	if delta.Hits == 0 && delta.Misses == 0 && delta.EntriesCreated == 0 &&
		delta.EntriesInvalidated == 0 && delta.EntriesEvicted == 0 &&
		delta.CorruptionRecoveries == 0 && delta.BytesRecomputed == 0 {
		return nil
	}
	c.mu.Lock()
	defer c.mu.Unlock()
	persisted := loadPersistedStats(c.dir)
	persisted.Add(delta)
	return savePersistedStats(c.dir, persisted)
}

// lowWaterPercent is how full the cache is left, relative to each limit,
// after a write pushed it over that limit.
const lowWaterPercent = 90

// lowWater returns the eviction target for a limit: lowWaterPercent of it,
// at least 1, or 0 (no limit) when limit is 0.
func lowWater[T int | int64](limit T) T {
	if limit <= 0 {
		return 0
	}
	if lw := limit * lowWaterPercent / 100; lw > 0 {
		return lw
	}
	return 1
}
