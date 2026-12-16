package cache

import (
	"errors"
	"os"
	"path/filepath"
	"sync"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/fsutil"
)

const (
	statsSchemaName    = "rorch.cache.stats"
	statsSchemaVersion = 1
)

// ArtifactStats tracks hits, misses, and bytes for one artifact type.
type ArtifactStats struct {
	Hits         int64 `json:"hits"`
	Misses       int64 `json:"misses"`
	Created      int64 `json:"created"`
	BytesRead    int64 `json:"bytes_read"`
	BytesWritten int64 `json:"bytes_written"`
	BytesReused  int64 `json:"bytes_reused"`
}

// Snapshot is an immutable point-in-time view of local cache observability
// metrics. All values are locally measured; none represent provider billing
// or provider prompt-cache hits.
type Snapshot struct {
	Hits                 int64                           `json:"hits"`
	Misses               int64                           `json:"misses"`
	EntriesCreated       int64                           `json:"entries_created"`
	EntriesInvalidated   int64                           `json:"entries_invalidated"`
	EntriesEvicted       int64                           `json:"entries_evicted"`
	CorruptionRecoveries int64                           `json:"corruption_recoveries"`
	BytesRead            int64                           `json:"bytes_read"`
	BytesWritten         int64                           `json:"bytes_written"`
	BytesReused          int64                           `json:"bytes_reused"`
	BytesRecomputed      int64                           `json:"bytes_recomputed"`
	CurrentEntries       int                             `json:"current_entries"`
	CurrentSizeBytes     int64                           `json:"current_size_bytes"`
	GetOps               int64                           `json:"get_ops"`
	PutOps               int64                           `json:"put_ops"`
	TotalGetNS           int64                           `json:"total_get_ns"`
	TotalPutNS           int64                           `json:"total_put_ns"`
	AvgGetMicros         float64                         `json:"avg_get_us"`
	AvgPutMicros         float64                         `json:"avg_put_us"`
	ByArtifact           map[ArtifactType]*ArtifactStats `json:"by_artifact,omitempty"`
	UpdatedAt            time.Time                       `json:"updated_at,omitempty"`
}

// HitRate returns hits / (hits + misses) in [0, 1], or 0 when there have been
// no lookups.
func (s Snapshot) HitRate() float64 {
	total := s.Hits + s.Misses
	if total == 0 {
		return 0
	}
	return float64(s.Hits) / float64(total)
}

// Add merges another snapshot's cumulative counters into s.
func (s *Snapshot) Add(o Snapshot) {
	s.Hits += o.Hits
	s.Misses += o.Misses
	s.EntriesCreated += o.EntriesCreated
	s.EntriesInvalidated += o.EntriesInvalidated
	s.EntriesEvicted += o.EntriesEvicted
	s.CorruptionRecoveries += o.CorruptionRecoveries
	s.BytesRead += o.BytesRead
	s.BytesWritten += o.BytesWritten
	s.BytesReused += o.BytesReused
	s.BytesRecomputed += o.BytesRecomputed
	s.GetOps += o.GetOps
	s.PutOps += o.PutOps
	s.TotalGetNS += o.TotalGetNS
	s.TotalPutNS += o.TotalPutNS
	if len(o.ByArtifact) > 0 {
		if s.ByArtifact == nil {
			s.ByArtifact = map[ArtifactType]*ArtifactStats{}
		}
		for k, v := range o.ByArtifact {
			if v == nil {
				continue
			}
			dst := s.ByArtifact[k]
			if dst == nil {
				dst = &ArtifactStats{}
				s.ByArtifact[k] = dst
			}
			dst.Hits += v.Hits
			dst.Misses += v.Misses
			dst.Created += v.Created
			dst.BytesRead += v.BytesRead
			dst.BytesWritten += v.BytesWritten
			dst.BytesReused += v.BytesReused
		}
	}
	s.computeAverages()
}

func (s *Snapshot) computeAverages() {
	if s.GetOps > 0 {
		s.AvgGetMicros = float64(s.TotalGetNS) / float64(s.GetOps) / 1000.0
	}
	if s.PutOps > 0 {
		s.AvgPutMicros = float64(s.TotalPutNS) / float64(s.PutOps) / 1000.0
	}
}

// statsTracker holds both in-process delta counters (since open/last flush)
// and cumulative stats.
type statsTracker struct {
	mu      sync.Mutex
	session Snapshot // counters accumulated in this Cache instance
	unflush Snapshot // counters not yet flushed to disk
}

func newStatsTracker() *statsTracker {
	return &statsTracker{
		session: Snapshot{ByArtifact: map[ArtifactType]*ArtifactStats{}},
		unflush: Snapshot{ByArtifact: map[ArtifactType]*ArtifactStats{}},
	}
}

func artifactBucket(s *Snapshot, t ArtifactType) *ArtifactStats {
	if t == "" {
		return nil
	}
	if s.ByArtifact == nil {
		s.ByArtifact = map[ArtifactType]*ArtifactStats{}
	}
	b := s.ByArtifact[t]
	if b == nil {
		b = &ArtifactStats{}
		s.ByArtifact[t] = b
	}
	return b
}

func (st *statsTracker) recordHit(t ArtifactType, diskBytes, payloadBytes int64, dur time.Duration) {
	st.mu.Lock()
	defer st.mu.Unlock()
	for _, s := range []*Snapshot{&st.session, &st.unflush} {
		s.Hits++
		s.BytesRead += diskBytes
		s.BytesReused += payloadBytes
		s.GetOps++
		s.TotalGetNS += dur.Nanoseconds()
		if b := artifactBucket(s, t); b != nil {
			b.Hits++
			b.BytesRead += diskBytes
			b.BytesReused += payloadBytes
		}
	}
}

func (st *statsTracker) recordMiss(t ArtifactType, dur time.Duration) {
	st.mu.Lock()
	defer st.mu.Unlock()
	for _, s := range []*Snapshot{&st.session, &st.unflush} {
		s.Misses++
		s.GetOps++
		s.TotalGetNS += dur.Nanoseconds()
		if b := artifactBucket(s, t); b != nil {
			b.Misses++
		}
	}
}

func (st *statsTracker) recordPut(t ArtifactType, diskBytes int64, dur time.Duration) {
	st.mu.Lock()
	defer st.mu.Unlock()
	for _, s := range []*Snapshot{&st.session, &st.unflush} {
		s.EntriesCreated++
		s.BytesWritten += diskBytes
		s.PutOps++
		s.TotalPutNS += dur.Nanoseconds()
		if b := artifactBucket(s, t); b != nil {
			b.Created++
			b.BytesWritten += diskBytes
		}
	}
}

func (st *statsTracker) recordRecomputed(bytes int64) {
	if bytes <= 0 {
		return
	}
	st.mu.Lock()
	defer st.mu.Unlock()
	st.session.BytesRecomputed += bytes
	st.unflush.BytesRecomputed += bytes
}

func (st *statsTracker) recordInvalidated(n int64) {
	if n <= 0 {
		return
	}
	st.mu.Lock()
	defer st.mu.Unlock()
	st.session.EntriesInvalidated += n
	st.unflush.EntriesInvalidated += n
}

func (st *statsTracker) recordEvicted(n int64) {
	if n <= 0 {
		return
	}
	st.mu.Lock()
	defer st.mu.Unlock()
	st.session.EntriesEvicted += n
	st.unflush.EntriesEvicted += n
}

func (st *statsTracker) recordCorruption() {
	st.mu.Lock()
	defer st.mu.Unlock()
	st.session.CorruptionRecoveries++
	st.unflush.CorruptionRecoveries++
}

func cloneSnapshot(src Snapshot) Snapshot {
	dst := src
	if len(src.ByArtifact) > 0 {
		dst.ByArtifact = make(map[ArtifactType]*ArtifactStats, len(src.ByArtifact))
		for k, v := range src.ByArtifact {
			if v != nil {
				cp := *v
				dst.ByArtifact[k] = &cp
			}
		}
	} else {
		dst.ByArtifact = nil
	}
	dst.computeAverages()
	return dst
}

func (st *statsTracker) sessionSnapshot() Snapshot {
	st.mu.Lock()
	defer st.mu.Unlock()
	return cloneSnapshot(st.session)
}

func (st *statsTracker) takeUnflushed() Snapshot {
	st.mu.Lock()
	defer st.mu.Unlock()
	out := cloneSnapshot(st.unflush)
	st.unflush = Snapshot{ByArtifact: map[ArtifactType]*ArtifactStats{}}
	return out
}

// restoreUnflushed merges a delta taken by takeUnflushed back into the
// unflushed counters after a failed flush, so it is retried later.
func (st *statsTracker) restoreUnflushed(delta Snapshot) {
	st.mu.Lock()
	defer st.mu.Unlock()
	st.unflush.Add(delta)
}

func (st *statsTracker) resetSession() {
	st.mu.Lock()
	defer st.mu.Unlock()
	st.session = Snapshot{ByArtifact: map[ArtifactType]*ArtifactStats{}}
	st.unflush = Snapshot{ByArtifact: map[ArtifactType]*ArtifactStats{}}
}

func statsFilePath(root string) string {
	return filepath.Join(root, "stats.json")
}

func loadPersistedStats(root string) Snapshot {
	var snap Snapshot
	if _, err := fsutil.ReadVersionedJSON(statsFilePath(root), statsSchemaName, statsSchemaVersion, &snap); err != nil {
		return Snapshot{}
	}
	snap.computeAverages()
	return snap
}

func savePersistedStats(root string, snap Snapshot) error {
	snap.UpdatedAt = time.Now().UTC()
	snap.computeAverages()
	return fsutil.WriteVersionedJSON(statsFilePath(root), statsSchemaName, statsSchemaVersion, snap)
}

func removePersistedStats(root string) error {
	err := os.Remove(statsFilePath(root))
	if errors.Is(err, os.ErrNotExist) {
		return nil
	}
	return err
}
