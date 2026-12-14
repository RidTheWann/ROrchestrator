package outfilter

import (
	"github.com/RidTheWann/ROrchestrator/internal/cache"
	"github.com/RidTheWann/ROrchestrator/internal/security"
)

// GeneratorVersion identifies the deterministic output filtering rules.
const GeneratorVersion = "2"

type cachedResult struct {
	Text             string `json:"text"`
	OriginalLines    int    `json:"original_lines"`
	KeptLines        int    `json:"kept_lines"`
	OriginalTokens   int    `json:"original_tokens_est"`
	KeptTokens       int    `json:"kept_tokens_est"`
	DuplicatesMerged int    `json:"duplicates_merged"`
}

// FilterCached runs Filter with optional local artifact caching for
// deterministic terminal output filtering. Side-effectful commands themselves
// are never cached; only the pure transformation of an already-captured output
// string is cached, and outputs containing unredacted secrets are skipped.
func FilterCached(output string, opts Options, c *cache.Cache) (Result, bool) {
	if c == nil || !c.Enabled() {
		return Filter(output, opts), false
	}
	// Normalize options to avoid duplicate cache keys for equivalent defaults.
	norm := opts
	if norm.MaxLines <= 0 {
		norm.MaxLines = 200
	}
	if norm.ContextLines < 0 {
		norm.ContextLines = 0
	} else if norm.ContextLines == 0 {
		norm.ContextLines = 2
	}
	cfgHash, err := cache.HashJSON(norm)
	if err != nil {
		return Filter(output, opts), false
	}
	spec := cache.KeySpec{
		ArtifactType:     cache.ArtifactOutputFilter,
		SchemaVersion:    1,
		GeneratorVersion: GeneratorVersion,
		InputHash:        cache.HashString(output),
		ConfigHash:       cfgHash,
	}
	key, err := cache.ComputeKey(spec)
	if err != nil {
		return Filter(output, opts), false
	}
	var cr cachedResult
	if hit, _, err := c.Get(key, cache.ArtifactOutputFilter, &cr); err == nil && hit {
		return Result{
			Text:             cr.Text,
			OriginalLines:    cr.OriginalLines,
			KeptLines:        cr.KeptLines,
			OriginalTokens:   cr.OriginalTokens,
			KeptTokens:       cr.KeptTokens,
			DuplicatesMerged: cr.DuplicatesMerged,
		}, true
	}

	res := Filter(output, opts)
	c.RecordRecomputed(int64(len(output)))
	if !security.ContainsSecret(res.Text) {
		_, _ = c.Put(spec, cachedResult{
			Text:             res.Text,
			OriginalLines:    res.OriginalLines,
			KeptLines:        res.KeptLines,
			OriginalTokens:   res.OriginalTokens,
			KeptTokens:       res.KeptTokens,
			DuplicatesMerged: res.DuplicatesMerged,
		}, cache.PutOptions{})
	}
	return res, false
}
