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
	"sort"
	"strings"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/fsutil"
	"github.com/RidTheWann/ROrchestrator/internal/gitx"
	"github.com/RidTheWann/ROrchestrator/internal/security"
	"github.com/RidTheWann/ROrchestrator/internal/tokens"
)

const (
	schemaName    = "rorch.index"
	schemaVersion = 1
	maxTerms      = 160
)

// FileEntry is the indexed metadata for one file.
type FileEntry struct {
	Path      string         `json:"path"`
	Size      int64          `json:"size"`
	ModTime   int64          `json:"mtime"`
	Hash      string         `json:"hash"`
	Lang      string         `json:"lang,omitempty"`
	Lines     int            `json:"lines"`
	Tokens    int            `json:"tokens"` // estimated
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
	Root      string                `json:"root"`
	UpdatedAt time.Time             `json:"updated_at"`
	Files     map[string]*FileEntry `json:"files"`
	Excluded  Excluded              `json:"excluded"`
	Map       ProjectMap            `json:"map"`
	GitRepo   bool                  `json:"git_repo"`
}

// Stats describes one incremental update.
type Stats struct {
	Total    int           `json:"total"`
	Added    int           `json:"added"`
	Updated  int           `json:"updated"`
	Removed  int           `json:"removed"`
	Reused   int           `json:"reused"`
	Excluded int           `json:"excluded"`
	Duration time.Duration `json:"duration"`
}

// Options control indexing.
type Options struct {
	MaxFileBytes int64
	Exclude      []string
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

// Update incrementally refreshes the index. Files whose size and mtime are
// unchanged are reused without being read; changed files are re-hashed and
// re-parsed only if their content hash differs.
func (idx *Index) Update(ctx context.Context, opts Options) (Stats, error) {
	start := time.Now()
	if opts.MaxFileBytes <= 0 {
		opts.MaxFileBytes = 512 << 10
	}
	files, isGit, err := listFiles(ctx, idx.Root)
	if err != nil {
		return Stats{}, err
	}
	idx.GitRepo = isGit
	var st Stats
	seen := map[string]bool{}
	excluded := Excluded{}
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
		prev := idx.Files[rel]
		if prev != nil && prev.Size == info.Size() && prev.ModTime == info.ModTime().UnixNano() {
			seen[rel] = true
			st.Reused++
			continue
		}
		data, err := os.ReadFile(abs)
		if err != nil {
			continue
		}
		if isBinary(data) {
			excluded["binary"]++
			continue
		}
		if security.ContainsSecret(firstKB(data, 64)) && looksLikeSecretFile(data) {
			excluded["secret content"]++
			continue
		}
		h := hash(data)
		seen[rel] = true
		if prev != nil && prev.Hash == h {
			prev.ModTime = info.ModTime().UnixNano()
			st.Reused++
			continue
		}
		e := buildEntry(rel, data, info)
		e.Hash = h
		if prev == nil {
			st.Added++
		} else {
			st.Updated++
		}
		idx.Files[rel] = e
	}
	for p := range idx.Files {
		if !seen[p] {
			delete(idx.Files, p)
			st.Removed++
		}
	}
	idx.Excluded = excluded
	for _, n := range excluded {
		st.Excluded += n
	}
	st.Total = len(idx.Files)
	idx.Map = BuildProjectMap(idx)
	idx.UpdatedAt = time.Now().UTC()
	st.Duration = time.Since(start)
	return st, nil
}

func buildEntry(rel string, data []byte, info os.FileInfo) *FileEntry {
	lang := Language(rel)
	e := &FileEntry{
		Path: rel, Size: info.Size(), ModTime: info.ModTime().UnixNano(), Lang: lang,
		Lines: bytes.Count(data, []byte("\n")) + 1, Tokens: tokens.EstimateBytes(data),
		IsTest: IsTestPath(rel), Generated: isGenerated(data),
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
