// Package index builds and incrementally maintains the persistent project
// intelligence map: file inventory with content hashes, languages, symbols,
// imports, retrieval terms and a project-level summary.
//
// File discovery honours .gitignore exactly by asking git (`git ls-files
// --cached --others --exclude-standard`). Outside git repositories a
// directory walk with built-in exclusions is used. Secret files, binaries,
// generated files and oversized files are never indexed.
package index

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"io/fs"
	"os"
	"path"
	"path/filepath"
	"runtime"
	"sort"
	"strings"
	"sync"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/cache"
	"github.com/RidTheWann/ROrchestrator/internal/fsutil"
	"github.com/RidTheWann/ROrchestrator/internal/gitx"
	"github.com/RidTheWann/ROrchestrator/internal/security"
	"github.com/RidTheWann/ROrchestrator/internal/tokens"
)

const (
	schemaName    = "rorch.index"
	schemaVersion = 2
	maxTerms      = 160

	// ParserVersion identifies the symbol/import/term extraction logic.
	// Bumping this invalidates cached file analysis entries automatically.
	ParserVersion = "2"

	// ProjectMapVersion identifies the project map and module-graph generator.
	ProjectMapVersion = "2"

	// racyWindow protects against same-size, same-mtime edits occurring within
	// coarse filesystem timestamp resolution around the time a file was indexed.
	racyWindow = 2 * time.Second
)

// FileEntry is the indexed metadata for one file.
type FileEntry struct {
	Path          string         `json:"path"`
	Size          int64          `json:"size"`
	ModTime       int64          `json:"mtime"`
	CTime         int64          `json:"ctime,omitempty"`
	Inode         uint64         `json:"inode,omitempty"`
	IndexedAt     int64          `json:"indexed_at,omitempty"`
	ParserVersion string         `json:"parser_version,omitempty"`
	Hash          string         `json:"hash"`
	Lang          string         `json:"lang,omitempty"`
	Lines         int            `json:"lines"`
	Tokens        int            `json:"tokens"` // estimated
	IsTest        bool           `json:"test,omitempty"`
	Generated     bool           `json:"generated,omitempty"`
	Package       string         `json:"pkg,omitempty"`
	IsMain        bool           `json:"main,omitempty"`
	Imports       []string       `json:"imports,omitempty"`
	Symbols       []Symbol       `json:"symbols,omitempty"`
	Terms         map[string]int `json:"terms,omitempty"`
}

// cachedFileAnalysis is the deterministic parsed portion of a FileEntry stored
// in the content-addressed local artifact cache.
type cachedFileAnalysis struct {
	Lang      string         `json:"lang,omitempty"`
	Lines     int            `json:"lines"`
	Tokens    int            `json:"tokens"`
	IsTest    bool           `json:"test,omitempty"`
	Generated bool           `json:"generated,omitempty"`
	Package   string         `json:"pkg,omitempty"`
	IsMain    bool           `json:"main,omitempty"`
	Imports   []string       `json:"imports,omitempty"`
	Symbols   []Symbol       `json:"symbols,omitempty"`
	Terms     map[string]int `json:"terms,omitempty"`
}

// Excluded counts files skipped during indexing, by reason.
type Excluded map[string]int

// Index is the persisted project index.
type Index struct {
	Root           string                `json:"root"`
	UpdatedAt      time.Time             `json:"updated_at"`
	ParserVersion  string                `json:"parser_version,omitempty"`
	MapFingerprint string                `json:"map_fingerprint,omitempty"`
	Files          map[string]*FileEntry `json:"files"`
	Excluded       Excluded              `json:"excluded"`
	Map            ProjectMap            `json:"map"`
	GitRepo        bool                  `json:"git_repo"`
}

// Stats describes one incremental update.
type Stats struct {
	Total           int           `json:"total"`
	Added           int           `json:"added"`
	Updated         int           `json:"updated"`
	Removed         int           `json:"removed"`
	Reused          int           `json:"reused"`
	Excluded        int           `json:"excluded"`
	FilesRead       int           `json:"files_read"`
	FilesParsed     int           `json:"files_parsed"`
	CacheHits       int           `json:"cache_hits"`
	CacheMisses     int           `json:"cache_misses"`
	BytesReused     int64         `json:"bytes_reused"`
	BytesRecomputed int64         `json:"bytes_recomputed"`
	MapCacheHit     bool          `json:"map_cache_hit,omitempty"`
	Duration        time.Duration `json:"duration"`
}

// Options control indexing.
type Options struct {
	MaxFileBytes int64
	Exclude      []string
	// Cache, when non-nil and enabled, stores and reuses content-addressed
	// per-file analysis and project-map artifacts.
	Cache *cache.Cache
	// VerifyHashes forces reading and hashing every file, bypassing the
	// stat fast path.
	VerifyHashes bool
}

// Path returns the index file location for a project root.
func Path(root string) string { return filepath.Join(root, ".rorch", "index.json") }

// Load reads a persisted index. A missing or incompatible index yields an
// empty one (it will be rebuilt), never an error.
func Load(root string) *Index {
	idx := &Index{}
	if _, err := fsutil.ReadVersionedJSON(Path(root), schemaName, schemaVersion, idx); err != nil || idx.Files == nil {
		return &Index{Root: root, Files: map[string]*FileEntry{}, Excluded: Excluded{}}
	}
	idx.Root = root
	return idx
}

// Save persists the index atomically.
func (idx *Index) Save() error {
	return fsutil.WriteVersionedJSON(Path(idx.Root), schemaName, schemaVersion, idx)
}

// Fingerprint computes a deterministic SHA-256 fingerprint over all indexed
// file paths and their content hashes.
func (idx *Index) Fingerprint() string {
	if idx == nil || len(idx.Files) == 0 {
		return cache.HashString("empty-index")
	}
	h := sha256.New()
	for _, p := range idx.SortedPaths() {
		f := idx.Files[p]
		if f == nil {
			continue
		}
		_, _ = h.Write([]byte(p))
		_, _ = h.Write([]byte("\x00"))
		_, _ = h.Write([]byte(f.Hash))
		_, _ = h.Write([]byte("\n"))
	}
	return hex.EncodeToString(h.Sum(nil))
}

// FileHashes returns a copy of path -> content SHA-256 for all indexed files.
func (idx *Index) FileHashes() map[string]string {
	if idx == nil {
		return nil
	}
	out := make(map[string]string, len(idx.Files))
	for p, f := range idx.Files {
		if f != nil {
			out[p] = f.Hash
		}
	}
	return out
}

// canReuseStatFastPath reports whether prev's stat metadata safely guarantees
// the file has not changed without reading it from disk.
//
// Same-size, same-mtime edits are caught in two ways:
//  1. On Unix, inode and ctime are also checked (both in-place rewrites with
//     os.Chtimes backdating and atomic renames alter ctime/inode).
//  2. Racy-mtime protection: if a file's mtime is within racyWindow of when
//     it was indexed (or of the current scan), it is always re-read and
//     content-hashed so rapid same-tick modifications never serve stale data.
func canReuseStatFastPath(prev *FileEntry, info os.FileInfo, sm fileStatMeta, scanStart time.Time, indexUpdated time.Time) bool {
	if prev == nil || prev.Hash == "" || prev.ParserVersion != ParserVersion {
		return false
	}
	mtime := info.ModTime().UnixNano()
	if prev.Size != info.Size() || prev.ModTime != mtime {
		return false
	}
	if sm.Valid {
		if prev.Inode == 0 || prev.Inode != sm.Inode || prev.CTime != sm.CTime {
			return false
		}
	}
	if prev.IndexedAt == 0 {
		return false
	}
	racyNS := racyWindow.Nanoseconds()
	if diff := prev.IndexedAt - mtime; diff < racyNS && diff > -racyNS {
		return false
	}
	if !indexUpdated.IsZero() {
		if diff := indexUpdated.UnixNano() - mtime; diff < racyNS && diff > -racyNS {
			return false
		}
	}
	if diff := scanStart.UnixNano() - mtime; diff < racyNS && diff > -racyNS {
		return false
	}
	return true
}

// Update incrementally refreshes the index. Unchanged files outside the racy
// timestamp window are reused without being read; changed or racy files are
// re-hashed and re-parsed only if their content hash differs (or retrieved
// from the content-addressed local artifact cache when available).
func (idx *Index) Update(ctx context.Context, opts Options) (Stats, error) {
	start := time.Now().UTC()
	if opts.MaxFileBytes <= 0 {
		opts.MaxFileBytes = 512 << 10
	}
	files, isGit, err := listFiles(ctx, idx.Root)
	if err != nil {
		return Stats{}, err
	}
	idx.GitRepo = isGit
	if idx.Files == nil {
		idx.Files = map[string]*FileEntry{}
	}
	var st Stats
	seen := map[string]bool{}
	excluded := Excluded{}
	var changedPaths []string
	useCache := opts.Cache != nil && opts.Cache.Enabled()

	// Pass 1 (sequential, metadata only): apply path rules and the stat
	// fast path, and collect the files whose content must be read.
	var work []fileWork
	for _, rel := range files {
		if err := ctx.Err(); err != nil {
			return st, err
		}
		rel = filepath.ToSlash(rel)
		if security.IsSecretPath(rel) {
			excluded["secret file"]++
			continue
		}
		if reason := ExcludeReason(rel, opts.Exclude); reason != "" {
			excluded[reason]++
			continue
		}
		abs := filepath.Join(idx.Root, filepath.FromSlash(rel))
		info, err := os.Lstat(abs)
		if err != nil || !info.Mode().IsRegular() {
			continue // deleted, symlink or special file
		}
		if info.Size() > opts.MaxFileBytes {
			excluded["too large"]++
			continue
		}
		sm := extractStatMeta(info, abs)
		prev := idx.Files[rel]
		if !opts.VerifyHashes && canReuseStatFastPath(prev, info, sm, start, idx.UpdatedAt) {
			seen[rel] = true
			st.Reused++
			st.BytesReused += info.Size()
			continue
		}
		work = append(work, fileWork{rel: rel, abs: abs, info: info, sm: sm, prev: prev})
	}

	// Pass 2 (parallel): read, classify, hash and analyze each file. Every
	// result depends only on its own file, so the outcome is identical to a
	// sequential pass; the cache is safe for concurrent use.
	results := make([]fileResult, len(work))
	analyzeFiles(ctx, work, results, func(w fileWork) fileResult {
		return analyzeFile(w, start, opts.Cache, useCache)
	})
	if err := ctx.Err(); err != nil {
		return st, err
	}

	// Pass 3 (sequential, in listing order): merge the results.
	for i, w := range work {
		r := results[i]
		if !r.read {
			continue
		}
		st.FilesRead++
		if r.excluded != "" {
			excluded[r.excluded]++
			continue
		}
		seen[w.rel] = true
		if r.unchanged {
			prev := w.prev
			prev.Size = w.info.Size()
			prev.ModTime = w.info.ModTime().UnixNano()
			prev.CTime = w.sm.CTime
			prev.Inode = w.sm.Inode
			prev.IndexedAt = start.UnixNano()
			st.Reused++
			st.BytesReused += r.size
			continue
		}
		if r.cacheChecked {
			if r.cacheHit {
				st.CacheHits++
				st.BytesReused += r.size
			} else {
				st.CacheMisses++
			}
		}
		if !r.cacheHit {
			st.FilesParsed++
			st.BytesRecomputed += r.size
		}
		if w.prev == nil {
			st.Added++
		} else {
			st.Updated++
			changedPaths = append(changedPaths, w.rel)
		}
		idx.Files[w.rel] = r.entry
	}
	for p := range idx.Files {
		if !seen[p] {
			delete(idx.Files, p)
			st.Removed++
			changedPaths = append(changedPaths, p)
		}
	}
	// Proactively invalidate stale cache artifacts whose recorded dependency
	// hashes no longer match the current index (including deleted files).
	if useCache && len(changedPaths) > 0 {
		changedSet := make(map[string]bool, len(changedPaths))
		for _, p := range changedPaths {
			changedSet[p] = true
		}
		currentHashes := idx.FileHashes()
		_, _ = opts.Cache.InvalidateWhere(func(meta cache.Metadata) bool {
			for depPath, wantHash := range meta.Dependencies {
				if !changedSet[depPath] {
					continue
				}
				curHash, exists := currentHashes[depPath]
				if !exists || curHash != wantHash {
					return true
				}
			}
			return false
		})
	}

	idx.Excluded = excluded
	for _, n := range excluded {
		st.Excluded += n
	}
	st.Total = len(idx.Files)

	// Refresh or reuse the project map (keyed by index + manifest fingerprints).
	idxFP := idx.Fingerprint()
	manFP := manifestsFingerprint(idx.Root)
	combinedFP := cache.HashString(idxFP + "|" + manFP + "|" + ProjectMapVersion)

	if st.Added == 0 && st.Updated == 0 && st.Removed == 0 &&
		idx.MapFingerprint == combinedFP && idx.Map.TotalFiles == len(idx.Files) {
		st.MapCacheHit = true
	} else {
		reusedMap := false
		if useCache {
			mspec := projectMapKeySpec(idxFP, manFP, manifestHashes(idx.Root))
			if key, kerr := cache.ComputeKey(mspec); kerr == nil {
				var pm ProjectMap
				if hit, _, gerr := opts.Cache.Get(key, cache.ArtifactProjectMap, &pm); gerr == nil && hit {
					idx.Map = pm
					idx.MapFingerprint = combinedFP
					reusedMap = true
					st.MapCacheHit = true
					st.CacheHits++
				} else {
					st.CacheMisses++
				}
			}
		}
		if !reusedMap {
			idx.Map = BuildProjectMap(idx)
			idx.MapFingerprint = combinedFP
			if useCache {
				mspec := projectMapKeySpec(idxFP, manFP, manifestHashes(idx.Root))
				_, _ = opts.Cache.Put(mspec, idx.Map, cache.PutOptions{})
			}
		}
	}

	idx.ParserVersion = ParserVersion
	idx.UpdatedAt = time.Now().UTC()
	st.Duration = time.Since(start)
	return st, nil
}

// fileWork is a file whose content must be read during an index update.
type fileWork struct {
	rel, abs string
	info     os.FileInfo
	sm       fileStatMeta
	prev     *FileEntry
}

// fileResult is the outcome of analyzing one fileWork.
type fileResult struct {
	read         bool   // the file was read
	excluded     string // exclusion reason, if excluded by content
	unchanged    bool   // same content and parser version as prev
	size         int64  // bytes read
	cacheChecked bool
	cacheHit     bool
	entry        *FileEntry
}

// maxIndexWorkers bounds the parallel analysis of files.
const maxIndexWorkers = 8

// analyzeFiles runs fn for every work item on up to maxIndexWorkers
// goroutines, storing each result at its item's index.
func analyzeFiles(ctx context.Context, work []fileWork, results []fileResult, fn func(fileWork) fileResult) {
	workers := runtime.NumCPU()
	if workers > maxIndexWorkers {
		workers = maxIndexWorkers
	}
	if workers > len(work) {
		workers = len(work)
	}
	if workers <= 1 {
		for i, w := range work {
			if ctx.Err() != nil {
				return
			}
			results[i] = fn(w)
		}
		return
	}
	next := make(chan int)
	var wg sync.WaitGroup
	for n := 0; n < workers; n++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			for i := range next {
				results[i] = fn(work[i])
			}
		}()
	}
	for i := range work {
		if ctx.Err() != nil {
			break
		}
		next <- i
	}
	close(next)
	wg.Wait()
}

// analyzeFile reads and analyzes one file. It only touches the shared cache
// (which is safe for concurrent use) and never the index itself.
func analyzeFile(w fileWork, start time.Time, c *cache.Cache, useCache bool) fileResult {
	data, err := os.ReadFile(w.abs)
	if err != nil {
		return fileResult{}
	}
	r := fileResult{read: true, size: int64(len(data))}
	if isBinary(data) {
		r.excluded = "binary"
		return r
	}
	if security.ContainsSecret(firstKB(data, 64)) && looksLikeSecretFile(data) {
		r.excluded = "secret content"
		return r
	}
	h := hash(data)
	if w.prev != nil && w.prev.Hash == h && w.prev.ParserVersion == ParserVersion {
		r.unchanged = true
		return r
	}

	// Try the content-addressed local artifact cache before parsing.
	lang := Language(w.rel)
	if useCache {
		spec := fileAnalysisKeySpec(w.rel, lang, h)
		if key, kerr := cache.ComputeKey(spec); kerr == nil {
			r.cacheChecked = true
			var cached cachedFileAnalysis
			if hit, _, gerr := c.Get(key, cache.ArtifactFileAnalysis, &cached); gerr == nil && hit {
				r.cacheHit = true
				r.entry = &FileEntry{
					Path:          w.rel,
					Size:          w.info.Size(),
					ModTime:       w.info.ModTime().UnixNano(),
					CTime:         w.sm.CTime,
					Inode:         w.sm.Inode,
					IndexedAt:     start.UnixNano(),
					ParserVersion: ParserVersion,
					Hash:          h,
					Lang:          cached.Lang,
					Lines:         cached.Lines,
					Tokens:        cached.Tokens,
					IsTest:        cached.IsTest,
					Generated:     cached.Generated,
					Package:       cached.Package,
					IsMain:        cached.IsMain,
					Imports:       cached.Imports,
					Symbols:       cached.Symbols,
					Terms:         cached.Terms,
				}
				return r
			}
		}
	}

	e := buildEntry(w.rel, data, w.info, w.sm, start)
	e.Hash = h
	r.entry = e
	if useCache {
		c.RecordRecomputed(int64(len(data)))
		_, _ = c.Put(fileAnalysisKeySpec(w.rel, lang, h), cachedFileAnalysis{
			Lang:      e.Lang,
			Lines:     e.Lines,
			Tokens:    e.Tokens,
			IsTest:    e.IsTest,
			Generated: e.Generated,
			Package:   e.Package,
			IsMain:    e.IsMain,
			Imports:   e.Imports,
			Symbols:   e.Symbols,
			Terms:     e.Terms,
		}, cache.PutOptions{})
	}
	return r
}

func fileAnalysisKeySpec(rel, lang, contentHash string) cache.KeySpec {
	return cache.KeySpec{
		ArtifactType:     cache.ArtifactFileAnalysis,
		SchemaVersion:    1,
		GeneratorVersion: ParserVersion,
		Namespace:        rel,
		InputHash:        contentHash,
		ConfigHash:       cache.HashString(lang),
		Dependencies:     map[string]string{rel: contentHash},
	}
}

func projectMapKeySpec(idxFP, manFP string, manifests map[string]string) cache.KeySpec {
	return cache.KeySpec{
		ArtifactType:     cache.ArtifactProjectMap,
		SchemaVersion:    1,
		GeneratorVersion: ProjectMapVersion,
		InputHash:        idxFP,
		ConfigHash:       manFP,
		Dependencies:     manifests,
	}
}

var manifestFiles = []string{"go.mod", "package.json", "requirements.txt", "pyproject.toml", "Cargo.toml"}

func manifestHashes(root string) map[string]string {
	out := map[string]string{}
	for _, name := range manifestFiles {
		b, err := os.ReadFile(filepath.Join(root, name))
		if err == nil {
			out[name] = hash(b)
		}
	}
	return out
}

func manifestsFingerprint(root string) string {
	h := sha256.New()
	for _, name := range manifestFiles {
		b, err := os.ReadFile(filepath.Join(root, name))
		if err != nil {
			continue
		}
		_, _ = h.Write([]byte(name))
		_, _ = h.Write([]byte("\x00"))
		_, _ = h.Write([]byte(hash(b)))
		_, _ = h.Write([]byte("\n"))
	}
	return hex.EncodeToString(h.Sum(nil))
}

func buildEntry(rel string, data []byte, info os.FileInfo, sm fileStatMeta, now time.Time) *FileEntry {
	lang := Language(rel)
	e := &FileEntry{
		Path:          rel,
		Size:          info.Size(),
		ModTime:       info.ModTime().UnixNano(),
		CTime:         sm.CTime,
		Inode:         sm.Inode,
		IndexedAt:     now.UnixNano(),
		ParserVersion: ParserVersion,
		Lang:          lang,
		Lines:         bytes.Count(data, []byte("\n")) + 1,
		Tokens:        tokens.EstimateBytes(data),
		IsTest:        IsTestPath(rel),
		Generated:     isGenerated(data),
	}
	ex := Extract(rel, lang, data)
	e.Imports, e.Symbols, e.IsMain = ex.Imports, ex.Symbols, ex.IsMain
	if lang == "Go" {
		e.Package = path.Dir(rel)
	}
	terms := Terms(string(data))
	// Path components are strong signals; weight them.
	for t := range Terms(strings.NewReplacer("/", " ", ".", " ").Replace(rel)) {
		terms[t] += 5
	}
	e.Terms = TopTerms(terms, maxTerms)
	return e
}

func listFiles(ctx context.Context, root string) ([]string, bool, error) {
	if g, err := gitx.Open(ctx, root); err == nil {
		gr, _ := filepath.EvalSymlinks(g.Root)
		rr, _ := filepath.EvalSymlinks(root)
		if gr == rr {
			files, err := g.ListFiles(ctx)
			return files, true, err
		}
	}
	var files []string
	err := filepath.WalkDir(root, func(p string, d fs.DirEntry, err error) error {
		if err != nil {
			return nil
		}
		rel, _ := filepath.Rel(root, p)
		rel = filepath.ToSlash(rel)
		if d.IsDir() {
			if rel != "." && (defaultExcludedDirs[d.Name()] || strings.HasPrefix(d.Name(), ".") && d.Name() != ".github") {
				return filepath.SkipDir
			}
			return nil
		}
		files = append(files, rel)
		if len(files) > 200000 {
			return errors.New("too many files to index without git; run inside a git repository or add context.exclude patterns")
		}
		return nil
	})
	sort.Strings(files)
	return files, false, err
}

func hash(b []byte) string {
	h := sha256.Sum256(b)
	return hex.EncodeToString(h[:])
}

// HashBytes exposes the content hash used by the index.
func HashBytes(b []byte) string { return hash(b) }

func isBinary(b []byte) bool {
	n := len(b)
	if n > 8000 {
		n = 8000
	}
	return bytes.IndexByte(b[:n], 0) >= 0
}

func isGenerated(b []byte) bool {
	head := firstKB(b, 2)
	return strings.Contains(head, "Code generated") && strings.Contains(head, "DO NOT EDIT") || strings.Contains(head, "@generated")
}

func firstKB(b []byte, kb int) string {
	if len(b) > kb<<10 {
		b = b[:kb<<10]
	}
	return string(b)
}

// looksLikeSecretFile is true when a file is dominated by secret material
// (e.g. a key file with an innocuous name), as opposed to source code that
// merely mentions a token format.
func looksLikeSecretFile(b []byte) bool {
	s := firstKB(b, 64)
	if strings.Contains(s, "PRIVATE KEY-----") {
		return true
	}
	redacted := security.Redact(s)
	return len(s) > 0 && float64(len(s)-len(redacted)) > 0.3*float64(len(s))
}

// SortedPaths returns all indexed paths sorted.
func (idx *Index) SortedPaths() []string {
	out := make([]string, 0, len(idx.Files))
	for p := range idx.Files {
		out = append(out, p)
	}
	sort.Strings(out)
	return out
}
