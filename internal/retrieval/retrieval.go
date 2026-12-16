// Package retrieval selects the smallest set of project context that is
// relevant to a task, deterministically and locally (no embeddings, no
// network). Every selected file carries human-readable reasons so selection
// can be explained (`rorch context explain`).
package retrieval

import (
	"bytes"
	"fmt"
	"math"
	"os"
	"path"
	"path/filepath"
	"regexp"
	"sort"
	"strings"

	"github.com/RidTheWann/ROrchestrator/internal/fsutil"
	"github.com/RidTheWann/ROrchestrator/internal/index"
	"github.com/RidTheWann/ROrchestrator/internal/security"
	"github.com/RidTheWann/ROrchestrator/internal/tokens"
)

// Query describes what to retrieve context for.
type Query struct {
	Task              string
	BudgetTokens      int
	MaxFiles          int
	FullFileMaxTokens int
	// FocusPaths are paths that must be considered (e.g. files changed by an
	// agent, or files named in failing test output).
	FocusPaths []string
	// DetectInjection enables prompt-injection scanning of selected content.
	DetectInjection bool
}

// Chunk is a contiguous piece of a file included in context.
type Chunk struct {
	Path      string `json:"path"`
	StartLine int    `json:"start"`
	EndLine   int    `json:"end"`
	Kind      string `json:"kind"` // full | excerpt | outline
	Content   string `json:"-"`
	Hash      string `json:"hash"`
	Tokens    int    `json:"tokens"`
	Redacted  bool   `json:"redacted,omitempty"`
}

// Mode values for selected files.
const (
	ModeFull      = "full"
	ModeExcerpt   = "excerpt"
	ModeReference = "reference"
)

// SelectedFile is one file chosen for context.
type SelectedFile struct {
	Path       string   `json:"path"`
	Score      float64  `json:"score"`
	Reasons    []string `json:"reasons"`
	Mode       string   `json:"mode"`
	FileHash   string   `json:"file_hash"`
	Chunks     []Chunk  `json:"chunks,omitempty"`
	Tokens     int      `json:"tokens"`      // estimated tokens included
	FullTokens int      `json:"full_tokens"` // estimated tokens of the whole file
}

// Selection is the retrieval result.
type Selection struct {
	Files             []SelectedFile              `json:"files"`
	QueryTerms        []string                    `json:"query_terms"`
	FilesConsidered   int                         `json:"files_considered"`
	CandidateFiles    int                         `json:"candidate_files"`
	CandidateTokens   int                         `json:"candidate_tokens"` // est. tokens if all candidates were sent whole
	SelectedTokens    int                         `json:"selected_tokens"`  // est. tokens actually included
	ProjectTokens     int                         `json:"project_tokens"`   // est. tokens of the whole indexed project
	InjectionFindings []security.InjectionFinding `json:"injection_findings,omitempty"`
	RedactedChunks    int                         `json:"redacted_chunks"`
}

type scored struct {
	f       *index.FileEntry
	score   float64
	reasons []string
}

var pathMentionRe = regexp.MustCompile(`[A-Za-z0-9_\-./]+\.[A-Za-z0-9]{1,6}`)
var rawIdentRe = regexp.MustCompile(`[A-Za-z_][A-Za-z0-9_]{2,}`)

// Retrieve scores all indexed files against the query and selects context
// within the token budget.
func Retrieve(idx *index.Index, q Query) Selection {
	if idx == nil {
		return Selection{}
	}
	if q.BudgetTokens <= 0 {
		q.BudgetTokens = 12000
	}
	if q.MaxFiles <= 0 {
		q.MaxFiles = 12
	}
	if q.FullFileMaxTokens <= 0 {
		q.FullFileMaxTokens = 2500
	}
	qterms := index.Terms(q.Task)
	sel := Selection{FilesConsidered: len(idx.Files), ProjectTokens: idx.Map.TotalTokens}
	for t := range qterms {
		sel.QueryTerms = append(sel.QueryTerms, t)
	}
	sort.Strings(sel.QueryTerms)

	lowerTask := strings.ToLower(q.Task)
	wantsTests := containsAny(lowerTask, "test", "spec", "failing", "fails", "coverage")
	wantsDocs := containsAny(lowerTask, "readme", "docs", "documentation", "document", "changelog")
	mentions := map[string]bool{}
	for _, m := range pathMentionRe.FindAllString(q.Task, -1) {
		mentions[strings.TrimPrefix(strings.ToLower(m), "./")] = true
	}
	idents := map[string]bool{}
	for _, id := range rawIdentRe.FindAllString(q.Task, -1) {
		idents[strings.ToLower(id)] = true
	}
	focus := map[string]bool{}
	for _, p := range q.FocusPaths {
		focus[filepath.ToSlash(p)] = true
	}

	// BM25 statistics over the stored per-file term vectors.
	df := map[string]int{}
	totalLen := 0
	for _, f := range idx.Files {
		for t := range f.Terms {
			df[t]++
		}
		totalLen += termLen(f)
	}
	n := float64(len(idx.Files))
	avgLen := 1.0
	if len(idx.Files) > 0 {
		avgLen = math.Max(1, float64(totalLen)/n)
	}
	const k1, b = 1.2, 0.75

	var all []*scored
	for _, p := range idx.SortedPaths() {
		f := idx.Files[p]
		s := &scored{f: f}
		lp := strings.ToLower(p)
		if mentions[lp] || mentions[path.Base(lp)] && len(path.Base(lp)) > 4 {
			s.score += 100
			s.reasons = append(s.reasons, "named in the task")
		}
		if focus[p] {
			s.score += 60
			s.reasons = append(s.reasons, "changed or implicated in this task")
		}
		var symHits []string
		for _, sym := range f.Symbols {
			name := strings.ToLower(sym.Name)
			short := name
			if i := strings.LastIndex(name, "."); i >= 0 {
				short = name[i+1:]
			}
			if idents[name] || (len(short) > 3 && idents[short]) {
				symHits = append(symHits, sym.Name)
			}
		}
		if len(symHits) > 0 {
			s.score += math.Min(45, 15*float64(len(symHits)))
			s.reasons = append(s.reasons, "defines "+joinMax(symHits, 4))
		}
		var bm float64
		var matched []string
		dl := float64(termLen(f))
		// Iterate the query terms in sorted order: summing floating-point
		// contributions in Go's random map order makes near-tied scores, and
		// therefore the ranking and the reasons shown, vary between runs.
		for _, t := range sel.QueryTerms {
			tf := float64(f.Terms[t])
			if tf == 0 {
				continue
			}
			idf := math.Log(1 + (n-float64(df[t])+0.5)/(float64(df[t])+0.5))
			bm += idf * tf * (k1 + 1) / (tf + k1*(1-b+b*dl/avgLen))
			matched = append(matched, t)
		}
		if bm > 0 {
			s.score += bm * 4
			s.reasons = append(s.reasons, "matches terms: "+joinMax(matched, 6))
		}
		if s.score == 0 {
			continue
		}
		switch {
		case f.Generated:
			s.score *= 0.3
			s.reasons = append(s.reasons, "generated file (down-weighted)")
		case f.IsTest && !wantsTests && !focus[p]:
			s.score *= 0.5
		case f.Lang == "Markdown" && !wantsDocs:
			s.score *= 0.6
		}
		all = append(all, s)
	}
	sort.SliceStable(all, func(i, j int) bool { return all[i].score > all[j].score })
	if len(all) == 0 {
		return sel
	}
	all = expandRelated(idx, all, wantsTests)
	sort.SliceStable(all, func(i, j int) bool {
		if all[i].score != all[j].score {
			return all[i].score > all[j].score
		}
		return all[i].f.Path < all[j].f.Path
	})
	// Relevance cut-off relative to the best match removes long tails of
	// weak keyword hits.
	cut := all[0].score * 0.15
	var cands []*scored
	for _, s := range all {
		if s.score >= cut {
			cands = append(cands, s)
		}
	}
	sel.CandidateFiles = len(cands)
	for _, c := range cands {
		sel.CandidateTokens += c.f.Tokens
	}

	remaining := q.BudgetTokens
	for i, c := range cands {
		if i >= q.MaxFiles*2 {
			break
		}
		sf := SelectedFile{Path: c.f.Path, Score: round(c.score), Reasons: c.reasons, FileHash: c.f.Hash, FullTokens: c.f.Tokens}
		if len(sel.Files) >= q.MaxFiles || remaining < 80 {
			if len(sel.Files) < q.MaxFiles+6 {
				sf.Mode = ModeReference
				sel.Files = append(sel.Files, sf)
			}
			continue
		}
		// The index (.rorch/index.json) is a file in the repository and may
		// have been tampered with: never follow a recorded path outside the
		// project root (absolute, "..", or through a symlink) and never read
		// a secret file into context.
		if security.IsSecretPath(c.f.Path) {
			continue
		}
		full, err := fsutil.SafeJoin(idx.Root, filepath.FromSlash(c.f.Path))
		if err != nil {
			continue
		}
		data, err := os.ReadFile(full)
		if err != nil {
			continue
		}
		chunks := buildChunks(c.f, data, qterms, idents, minInt(q.FullFileMaxTokens, remaining))
		for i := range chunks {
			red := security.Redact(chunks[i].Content)
			if red != chunks[i].Content {
				chunks[i].Content, chunks[i].Redacted = red, true
				sel.RedactedChunks++
			}
			chunks[i].Tokens = tokens.Estimate(chunks[i].Content)
			chunks[i].Hash = index.HashBytes([]byte(chunks[i].Content))
			sf.Tokens += chunks[i].Tokens
			if q.DetectInjection {
				for _, fnd := range security.DetectInjection(c.f.Path, chunks[i].Content) {
					fnd.Line += chunks[i].StartLine - 1
					sel.InjectionFindings = append(sel.InjectionFindings, fnd)
				}
			}
		}
		if len(chunks) == 0 {
			sf.Mode = ModeReference
		} else if chunks[0].Kind == "full" {
			sf.Mode = ModeFull
		} else {
			sf.Mode = ModeExcerpt
		}
		sf.Chunks = chunks
		remaining -= sf.Tokens
		sel.SelectedTokens += sf.Tokens
		sel.Files = append(sel.Files, sf)
	}
	return sel
}

// expandRelated boosts files structurally related to the top matches: Go
// packages imported by them, packages importing them, sibling test files and
// relative JS/TS imports.
func expandRelated(idx *index.Index, all []*scored, wantsTests bool) []*scored {
	byPath := map[string]*scored{}
	for _, s := range all {
		byPath[s.f.Path] = s
	}
	get := func(p string) *scored {
		if s, ok := byPath[p]; ok {
			return s
		}
		f, ok := idx.Files[p]
		if !ok {
			return nil
		}
		s := &scored{f: f}
		byPath[p] = s
		return s
	}
	var added []*scored
	boost := func(target *scored, amount float64, reason string) {
		if target == nil || amount <= 0 {
			return
		}
		if target.score == 0 {
			added = append(added, target)
		}
		target.score += amount
		for _, r := range target.reasons {
			if r == reason {
				return
			}
		}
		target.reasons = append(target.reasons, reason)
	}
	top := all
	if len(top) > 5 {
		top = top[:5]
	}
	mod := idx.Map.GoModule
	pkgFiles := map[string][]string{}
	for _, p := range idx.SortedPaths() {
		f := idx.Files[p]
		if f.Lang == "Go" && !f.IsTest {
			pkgFiles[f.Package] = append(pkgFiles[f.Package], p)
		}
	}
	for _, s := range top {
		base := s.score
		f := s.f
		// Sibling test file.
		for _, tp := range testCandidates(f.Path) {
			if t := get(tp); t != nil && t != s {
				amt := base * 0.2
				if wantsTests {
					amt = base * 0.5
				}
				boost(t, amt, "tests "+f.Path)
			}
		}
		// Go: imported internal packages and reverse dependencies.
		if f.Lang == "Go" && mod != "" {
			for _, imp := range f.Imports {
				if !strings.HasPrefix(imp, mod+"/") {
					continue
				}
				dir := strings.TrimPrefix(imp, mod+"/")
				for _, p := range pkgFiles[dir] {
					if t := get(p); t != nil && t != s && hasSharedSymbols(t.f, f) {
						boost(t, base*0.25, "imported by "+f.Path)
					}
				}
			}
			for _, dir := range sortedKeys(idx.Map.ModuleGraph) {
				deps := idx.Map.ModuleGraph[dir]
				for _, d := range deps {
					if d == f.Package && dir != f.Package {
						for _, p := range pkgFiles[dir] {
							if t := get(p); t != nil && referencesPackage(t.f, mod+"/"+f.Package) {
								boost(t, base*0.12, "depends on "+f.Package)
							}
						}
					}
				}
			}
		}
		// JS/TS relative imports.
		if f.Lang == "TypeScript" || f.Lang == "JavaScript" {
			for _, imp := range f.Imports {
				if !strings.HasPrefix(imp, ".") {
					continue
				}
				for _, cand := range resolveRelative(path.Dir(f.Path), imp) {
					if t := get(cand); t != nil && t != s {
						boost(t, base*0.25, "imported by "+f.Path)
						break
					}
				}
			}
		}
	}
	// Files that had no direct match are appended; the caller re-sorts.
	return append(all, added...)
}

func hasSharedSymbols(dep, user *index.FileEntry) bool {
	// A dependency file is relevant if the importing file mentions one of its
	// exported symbols.
	for _, s := range dep.Symbols {
		if !s.Exported {
			continue
		}
		name := strings.ToLower(s.Name)
		if i := strings.LastIndex(name, "."); i >= 0 {
			name = name[i+1:]
		}
		if user.Terms[name] > 0 || user.Terms[index.Stem(name)] > 0 {
			return true
		}
	}
	return false
}

func referencesPackage(f *index.FileEntry, imp string) bool {
	for _, i := range f.Imports {
		if i == imp {
			return true
		}
	}
	return false
}

func testCandidates(p string) []string {
	ext := path.Ext(p)
	stem := strings.TrimSuffix(p, ext)
	switch ext {
	case ".go":
		return []string{stem + "_test.go"}
	case ".ts", ".tsx", ".js", ".jsx":
		return []string{stem + ".test" + ext, stem + ".spec" + ext}
	case ".py":
		return []string{path.Join(path.Dir(p), "test_"+path.Base(p)), stem + "_test.py", path.Join("tests", "test_"+path.Base(p))}
	case ".rb":
		return []string{stem + "_spec.rb", stem + "_test.rb"}
	}
	return nil
}

func resolveRelative(dir, imp string) []string {
	base := path.Clean(path.Join(dir, imp))
	if path.Ext(base) != "" {
		return []string{base}
	}
	var out []string
	for _, ext := range []string{".ts", ".tsx", ".js", ".jsx", ".mjs", "/index.ts", "/index.tsx", "/index.js"} {
		out = append(out, base+ext)
	}
	return out
}

func termLen(f *index.FileEntry) int {
	n := 0
	for _, c := range f.Terms {
		n += c
	}
	return n
}

// buildChunks returns the whole file when it fits, otherwise an outline plus
// the most relevant line windows.
func buildChunks(f *index.FileEntry, data []byte, qterms map[string]int, idents map[string]bool, maxTokens int) []Chunk {
	if maxTokens <= 0 {
		return nil
	}
	content := string(data)
	lines := strings.Split(strings.TrimRight(content, "\n"), "\n")
	if f.Tokens <= maxTokens {
		return []Chunk{{Path: f.Path, StartLine: 1, EndLine: len(lines), Kind: "full", Content: strings.TrimRight(content, "\n")}}
	}
	var chunks []Chunk
	used := 0
	if len(f.Symbols) > 0 {
		outline := index.Outline(f.Symbols, 60)
		ot := tokens.Estimate(outline)
		if ot < maxTokens/3 {
			chunks = append(chunks, Chunk{Path: f.Path, StartLine: 1, EndLine: len(lines), Kind: "outline", Content: strings.TrimRight(outline, "\n")})
			used += ot
		}
	}
	// Score each line by query-term hits.
	type win struct{ start, end, hits int }
	var hitsAt []int
	var longIdents []string
	for id := range idents {
		if len(id) > 3 {
			longIdents = append(longIdents, id)
		}
	}
	for i, l := range lines {
		lt := index.Terms(l)
		h := 0
		for t := range lt {
			if qterms[t] > 0 {
				h++
			}
		}
		if len(longIdents) > 0 {
			ll := strings.ToLower(l)
			for _, id := range longIdents {
				if strings.Contains(ll, id) {
					h += 2
				}
			}
		}
		if h > 0 {
			hitsAt = append(hitsAt, i)
		}
	}
	const ctxLines = 8
	var wins []win
	for _, i := range hitsAt {
		s, e := maxInt(0, i-ctxLines), minInt(len(lines)-1, i+ctxLines)
		// Extend to the enclosing symbol start when it is close by.
		for _, sym := range f.Symbols {
			if sym.Line-1 <= i && sym.Line-1 >= i-25 && sym.Line-1 < s {
				s = sym.Line - 1
			}
		}
		if len(wins) > 0 && s <= wins[len(wins)-1].end+1 {
			wins[len(wins)-1].end = maxInt(wins[len(wins)-1].end, e)
			wins[len(wins)-1].hits++
			continue
		}
		wins = append(wins, win{s, e, 1})
	}
	sort.SliceStable(wins, func(i, j int) bool { return wins[i].hits > wins[j].hits })
	var picked []win
	for _, w := range wins {
		text := strings.Join(lines[w.start:w.end+1], "\n")
		t := tokens.Estimate(text)
		if used+t > maxTokens {
			// Try a trimmed window around the centre.
			if t > maxTokens/2 {
				continue
			}
			break
		}
		used += t
		picked = append(picked, w)
	}
	sort.Slice(picked, func(i, j int) bool { return picked[i].start < picked[j].start })
	for _, w := range picked {
		chunks = append(chunks, Chunk{Path: f.Path, StartLine: w.start + 1, EndLine: w.end + 1, Kind: "excerpt",
			Content: strings.Join(lines[w.start:w.end+1], "\n")})
	}
	if len(chunks) == 0 {
		// No term hits and no outline: include the head of the file.
		// The estimate restarts at every newline, so the running total of
		// the lines taken so far equals the estimate of their concatenation:
		// keep a running count instead of re-estimating the whole prefix for
		// every line (quadratic in the file size).
		var b bytes.Buffer
		end, used := 0, 0
		for i, l := range lines {
			lt := tokens.Estimate(l)
			if used+lt > maxTokens {
				break
			}
			b.WriteString(l + "\n")
			used += lt + 1 // the line plus its newline
			end = i + 1
		}
		if end > 0 {
			chunks = append(chunks, Chunk{Path: f.Path, StartLine: 1, EndLine: end, Kind: "excerpt", Content: strings.TrimRight(b.String(), "\n")})
		}
	}
	return chunks
}

func sortedKeys(m map[string][]string) []string {
	keys := make([]string, 0, len(m))
	for k := range m {
		keys = append(keys, k)
	}
	sort.Strings(keys)
	return keys
}

func containsAny(s string, subs ...string) bool {
	for _, x := range subs {
		if strings.Contains(s, x) {
			return true
		}
	}
	return false
}

func joinMax(s []string, n int) string {
	if len(s) <= n {
		return strings.Join(s, ", ")
	}
	return strings.Join(s[:n], ", ") + fmt.Sprintf(" (+%d)", len(s)-n)
}

func round(f float64) float64 { return math.Round(f*100) / 100 }

func minInt(a, b int) int {
	if a < b {
		return a
	}
	return b
}

func maxInt(a, b int) int {
	if a > b {
		return a
	}
	return b
}
