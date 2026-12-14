package retrieval

import (
	"path/filepath"
	"sort"

	"github.com/RidTheWann/ROrchestrator/internal/cache"
	"github.com/RidTheWann/ROrchestrator/internal/index"
	"github.com/RidTheWann/ROrchestrator/internal/security"
)

// GeneratorVersion identifies the retrieval ranking and chunking algorithm.
const GeneratorVersion = "2"

type cachedChunk struct {
	Path      string `json:"path"`
	StartLine int    `json:"start"`
	EndLine   int    `json:"end"`
	Kind      string `json:"kind"`
	Content   string `json:"content"`
	Hash      string `json:"hash"`
	Tokens    int    `json:"tokens"`
	Redacted  bool   `json:"redacted,omitempty"`
}

type cachedFile struct {
	Path       string        `json:"path"`
	Score      float64       `json:"score"`
	Reasons    []string      `json:"reasons"`
	Mode       string        `json:"mode"`
	FileHash   string        `json:"file_hash"`
	Chunks     []cachedChunk `json:"chunks,omitempty"`
	Tokens     int           `json:"tokens"`
	FullTokens int           `json:"full_tokens"`
}

type cachedSelection struct {
	Files             []cachedFile                `json:"files"`
	QueryTerms        []string                    `json:"query_terms"`
	FilesConsidered   int                         `json:"files_considered"`
	CandidateFiles    int                         `json:"candidate_files"`
	CandidateTokens   int                         `json:"candidate_tokens"`
	SelectedTokens    int                         `json:"selected_tokens"`
	ProjectTokens     int                         `json:"project_tokens"`
	InjectionFindings []security.InjectionFinding `json:"injection_findings,omitempty"`
	RedactedChunks    int                         `json:"redacted_chunks"`
}

func toCachedSelection(sel Selection) cachedSelection {
	cs := cachedSelection{
		QueryTerms:        sel.QueryTerms,
		FilesConsidered:   sel.FilesConsidered,
		CandidateFiles:    sel.CandidateFiles,
		CandidateTokens:   sel.CandidateTokens,
		SelectedTokens:    sel.SelectedTokens,
		ProjectTokens:     sel.ProjectTokens,
		InjectionFindings: sel.InjectionFindings,
		RedactedChunks:    sel.RedactedChunks,
	}
	for _, f := range sel.Files {
		cf := cachedFile{
			Path:       f.Path,
			Score:      f.Score,
			Reasons:    f.Reasons,
			Mode:       f.Mode,
			FileHash:   f.FileHash,
			Tokens:     f.Tokens,
			FullTokens: f.FullTokens,
		}
		for _, ch := range f.Chunks {
			cf.Chunks = append(cf.Chunks, cachedChunk{
				Path:      ch.Path,
				StartLine: ch.StartLine,
				EndLine:   ch.EndLine,
				Kind:      ch.Kind,
				Content:   ch.Content,
				Hash:      ch.Hash,
				Tokens:    ch.Tokens,
				Redacted:  ch.Redacted,
			})
		}
		cs.Files = append(cs.Files, cf)
	}
	return cs
}

func (cs cachedSelection) toSelection() Selection {
	sel := Selection{
		QueryTerms:        cs.QueryTerms,
		FilesConsidered:   cs.FilesConsidered,
		CandidateFiles:    cs.CandidateFiles,
		CandidateTokens:   cs.CandidateTokens,
		SelectedTokens:    cs.SelectedTokens,
		ProjectTokens:     cs.ProjectTokens,
		InjectionFindings: cs.InjectionFindings,
		RedactedChunks:    cs.RedactedChunks,
	}
	for _, cf := range cs.Files {
		sf := SelectedFile{
			Path:       cf.Path,
			Score:      cf.Score,
			Reasons:    cf.Reasons,
			Mode:       cf.Mode,
			FileHash:   cf.FileHash,
			Tokens:     cf.Tokens,
			FullTokens: cf.FullTokens,
		}
		for _, ch := range cf.Chunks {
			sf.Chunks = append(sf.Chunks, Chunk{
				Path:      ch.Path,
				StartLine: ch.StartLine,
				EndLine:   ch.EndLine,
				Kind:      ch.Kind,
				Content:   ch.Content,
				Hash:      ch.Hash,
				Tokens:    ch.Tokens,
				Redacted:  ch.Redacted,
			})
		}
		sel.Files = append(sel.Files, sf)
	}
	return sel
}

func normalizeQuery(q Query) Query {
	if q.BudgetTokens <= 0 {
		q.BudgetTokens = 12000
	}
	if q.MaxFiles <= 0 {
		q.MaxFiles = 12
	}
	if q.FullFileMaxTokens <= 0 {
		q.FullFileMaxTokens = 2500
	}
	if len(q.FocusPaths) > 0 {
		norm := make([]string, len(q.FocusPaths))
		for i, p := range q.FocusPaths {
			norm[i] = filepath.ToSlash(p)
		}
		sort.Strings(norm)
		q.FocusPaths = norm
	}
	return q
}

func retrievalKeySpec(idx *index.Index, q Query, deps map[string]string) (cache.KeySpec, error) {
	nq := normalizeQuery(q)
	cfgHash, err := cache.HashJSON(struct {
		Task              string   `json:"task"`
		BudgetTokens      int      `json:"budget_tokens"`
		MaxFiles          int      `json:"max_files"`
		FullFileMaxTokens int      `json:"full_file_max_tokens"`
		FocusPaths        []string `json:"focus_paths,omitempty"`
		DetectInjection   bool     `json:"detect_injection"`
	}{
		Task:              nq.Task,
		BudgetTokens:      nq.BudgetTokens,
		MaxFiles:          nq.MaxFiles,
		FullFileMaxTokens: nq.FullFileMaxTokens,
		FocusPaths:        nq.FocusPaths,
		DetectInjection:   nq.DetectInjection,
	})
	if err != nil {
		return cache.KeySpec{}, err
	}
	return cache.KeySpec{
		ArtifactType:     cache.ArtifactRetrieval,
		SchemaVersion:    1,
		GeneratorVersion: GeneratorVersion,
		InputHash:        idx.Fingerprint(),
		ConfigHash:       cfgHash,
		Dependencies:     deps,
	}, nil
}

// RetrieveCached executes Retrieve using c when enabled.
// Cached selections are reused ONLY when:
//   - the project index fingerprint matches,
//   - all query parameters match, and
//   - every selected file still exists on disk with its exact recorded SHA-256 hash.
//
// It returns (selection, true) on a verified local cache hit, and
// (selection, false) otherwise.
func RetrieveCached(idx *index.Index, q Query, c *cache.Cache) (Selection, bool) {
	if c == nil || !c.Enabled() || idx == nil {
		return Retrieve(idx, q), false
	}
	lookupSpec, err := retrievalKeySpec(idx, q, nil)
	if err != nil {
		return Retrieve(idx, q), false
	}
	key, err := cache.ComputeKey(lookupSpec)
	if err != nil {
		return Retrieve(idx, q), false
	}

	currentHashes := idx.FileHashes()
	var cs cachedSelection
	hit, _, err := c.GetValidated(key, cache.ArtifactRetrieval, &cs, func(meta cache.Metadata) bool {
		if !cache.ValidateDepsAgainstHashes(meta.Dependencies, currentHashes) {
			return false
		}
		// Verify selected files on disk so a file edited after indexing never
		// returns stale content.
		if idx.Root != "" && !cache.ValidateDepsOnDisk(idx.Root, meta.Dependencies) {
			return false
		}
		return true
	})
	if err == nil && hit {
		return cs.toSelection(), true
	}

	sel := Retrieve(idx, q)
	var recomputedBytes int64
	deps := make(map[string]string, len(sel.Files))
	for _, f := range sel.Files {
		if f.FileHash != "" {
			deps[f.Path] = f.FileHash
		}
		for _, ch := range f.Chunks {
			recomputedBytes += int64(len(ch.Content))
		}
	}
	c.RecordRecomputed(recomputedBytes)

	_, _ = c.Put(lookupSpec, toCachedSelection(sel), cache.PutOptions{
		TrackedDependencies: deps,
	})
	return sel, false
}
