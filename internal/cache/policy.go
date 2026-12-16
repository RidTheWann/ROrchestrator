package cache

import (
	"fmt"
	"sort"
	"time"
)

// Policy controls cache retention, size bounds, and eviction.
type Policy struct {
	Enabled    bool          `json:"enabled"`
	MaxBytes   int64         `json:"max_bytes"`
	MaxEntries int           `json:"max_entries"`
	TTL        time.Duration `json:"ttl"`
}

// DefaultPolicy returns safe local defaults (256 MiB, 10,000 entries, 7d TTL).
func DefaultPolicy() Policy {
	return Policy{
		Enabled:    true,
		MaxBytes:   256 << 20, // 256 MiB
		MaxEntries: 10000,
		TTL:        7 * 24 * time.Hour,
	}
}

// Validate checks that policy bounds are sensible.
func (p Policy) Validate() error {
	if p.MaxBytes < 0 {
		return fmt.Errorf("cache max_bytes must not be negative")
	}
	if p.MaxEntries < 0 {
		return fmt.Errorf("cache max_entries must not be negative")
	}
	if p.TTL < 0 {
		return fmt.Errorf("cache ttl must not be negative")
	}
	return nil
}

// normalized fills zero bounds with defaults while preserving Enabled=false.
func (p Policy) normalized() Policy {
	def := DefaultPolicy()
	if p.MaxBytes == 0 {
		p.MaxBytes = def.MaxBytes
	}
	if p.MaxEntries == 0 {
		p.MaxEntries = def.MaxEntries
	}
	if p.TTL == 0 {
		p.TTL = def.TTL
	}
	return p
}

// diskEntry is an internal summary of an entry on disk for pruning/eviction.
type diskEntry struct {
	key          string
	path         string
	artifactType ArtifactType
	sizeBytes    int64
	stat         fileStat // identity of the file version that was listed
	lastAccessed time.Time
	expiresAt    time.Time
	corrupt      bool
	meta         Metadata
}

// selectEvictions returns entries to delete (expired, corrupt, or LRU beyond
// MaxBytes / MaxEntries).
func selectEvictions(entries []diskEntry, policy Policy, now time.Time, expiredOnly bool) (expired []diskEntry, corrupt []diskEntry, evicted []diskEntry) {
	var live []diskEntry
	var totalBytes int64
	for _, e := range entries {
		if e.corrupt {
			corrupt = append(corrupt, e)
			continue
		}
		if !e.expiresAt.IsZero() && now.After(e.expiresAt) {
			expired = append(expired, e)
			continue
		}
		live = append(live, e)
		totalBytes += e.sizeBytes
	}
	if expiredOnly {
		return expired, corrupt, nil
	}
	// Sort oldest-accessed first (LRU) with key tie-breaker for determinism.
	// An entry that alone exceeds MaxBytes can never fit, so it goes first:
	// otherwise a single oversized entry would evict every other entry.
	tooBig := func(e diskEntry) bool { return policy.MaxBytes > 0 && e.sizeBytes > policy.MaxBytes }
	sort.Slice(live, func(i, j int) bool {
		if bi, bj := tooBig(live[i]), tooBig(live[j]); bi != bj {
			return bi
		}
		if !live[i].lastAccessed.Equal(live[j].lastAccessed) {
			return live[i].lastAccessed.Before(live[j].lastAccessed)
		}
		return live[i].key < live[j].key
	})
	remainingCount := len(live)
	for _, e := range live {
		overBytes := policy.MaxBytes > 0 && totalBytes > policy.MaxBytes
		overCount := policy.MaxEntries > 0 && remainingCount > policy.MaxEntries
		if !overBytes && !overCount {
			break
		}
		evicted = append(evicted, e)
		totalBytes -= e.sizeBytes
		remainingCount--
	}
	return expired, corrupt, evicted
}
