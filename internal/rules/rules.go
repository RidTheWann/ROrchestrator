// Package rules discovers and loads unified project instruction files
// (RO.md, AGENTS.md, CLAUDE.md, .rorch/rules.md) so both Claude Code and
// Antigravity share the same deterministic project conventions inside the
// stable prompt prefix.
package rules

import (
	"crypto/sha256"
	"encoding/hex"
	"io"
	"os"
	"path/filepath"
	"strings"
	"unicode/utf8"

	"github.com/RidTheWann/ROrchestrator/internal/contextpack"
	"github.com/RidTheWann/ROrchestrator/internal/security"
)

const (
	maxRuleFileBytes  = 16 << 10 // 16 KiB per file
	maxTotalRuleBytes = 32 << 10 // 32 KiB total
)

// CandidateFiles lists project instruction files checked in deterministic order.
var CandidateFiles = []string{
	"RO.md",
	"AGENTS.md",
	"CLAUDE.md",
	".rorch/rules.md",
}

// RuleFile represents one loaded project instruction file.
type RuleFile struct {
	Path      string                      `json:"path"`
	Content   string                      `json:"-"`
	Bytes     int                         `json:"bytes"`
	SHA256    string                      `json:"sha256"`
	Truncated bool                        `json:"truncated,omitempty"`
	Redacted  bool                        `json:"redacted,omitempty"`
	Findings  []security.InjectionFinding `json:"injection_findings,omitempty"`
}

// Load discovers and reads project instruction files from root in deterministic
// order, redacting inline secrets and scanning for prompt injection.
//
// A candidate is read only when it resolves (following symlinks, including
// the root itself, e.g. /var -> /private/var on macOS) to a regular file
// inside the resolved root that is not a secret file: a symlink such as
// RO.md -> .env is refused, and a dangling symlink is skipped. At most the
// per-file limit plus one byte is read, so a huge file cannot exhaust memory.
func Load(root string) []RuleFile {
	if root == "" {
		return nil
	}
	rootAbs, err := filepath.Abs(root)
	if err != nil {
		return nil
	}
	rootReal, err := filepath.EvalSymlinks(rootAbs)
	if err != nil {
		return nil
	}
	var out []RuleFile
	total := 0
	for _, rel := range CandidateFiles {
		if total >= maxTotalRuleBytes {
			break
		}
		limit := maxRuleFileBytes
		if rem := maxTotalRuleBytes - total; rem < limit {
			limit = rem
		}
		raw, truncated, ok := readRuleFile(rootReal, rel, limit)
		if !ok {
			continue
		}
		text := strings.TrimSpace(string(raw))
		if text == "" {
			continue
		}
		redactedText := security.Redact(text)
		wasRedacted := redactedText != text
		findings := security.DetectInjection(rel, redactedText)
		sum := sha256.Sum256([]byte(redactedText))
		rf := RuleFile{
			Path:      rel,
			Content:   redactedText,
			Bytes:     len(redactedText),
			SHA256:    hex.EncodeToString(sum[:]),
			Truncated: truncated,
			Redacted:  wasRedacted,
			Findings:  findings,
		}
		out = append(out, rf)
		total += len(redactedText)
	}
	return out
}

// readRuleFile reads at most limit bytes of the candidate rel under the
// symlink-resolved rootReal. ok is false when the file is missing, empty, a
// dangling symlink, not a regular file, outside the root, or a secret file.
// A truncated result never ends in the middle of a UTF-8 sequence.
func readRuleFile(rootReal, rel string, limit int) (data []byte, truncated, ok bool) {
	if limit <= 0 {
		return nil, false, false
	}
	full := filepath.Join(rootReal, filepath.FromSlash(rel))
	resolved, err := filepath.EvalSymlinks(full)
	if err != nil {
		return nil, false, false // missing or dangling symlink
	}
	relResolved, err := filepath.Rel(rootReal, resolved)
	if err != nil || relResolved == "." || relResolved == ".." || filepath.IsAbs(relResolved) ||
		strings.HasPrefix(relResolved, ".."+string(filepath.Separator)) {
		return nil, false, false // escapes the repository root
	}
	if security.IsSecretPath(filepath.ToSlash(relResolved)) {
		return nil, false, false // e.g. RO.md -> .env
	}
	info, err := os.Stat(resolved)
	if err != nil || !info.Mode().IsRegular() || info.Size() == 0 {
		return nil, false, false // directories, FIFOs and devices are never read
	}
	f, err := os.Open(resolved)
	if err != nil {
		return nil, false, false
	}
	defer f.Close()
	data, err = io.ReadAll(io.LimitReader(f, int64(limit)+1))
	if err != nil {
		return nil, false, false
	}
	if len(data) > limit {
		cut := limit
		for cut > 0 && !utf8.RuneStart(data[cut]) {
			cut--
		}
		data, truncated = data[:cut], true
	}
	return data, truncated, true
}

// ToConventions converts loaded rule files into stable contextpack conventions.
func ToConventions(files []RuleFile) []contextpack.MemoryItem {
	if len(files) == 0 {
		return nil
	}
	items := make([]contextpack.MemoryItem, 0, len(files))
	for _, f := range files {
		items = append(items, contextpack.MemoryItem{
			ID:     "rule:" + f.Path,
			Text:   f.Content,
			Source: f.Path,
			// A rule file with prompt-injection findings is fenced as
			// untrusted data and its findings reach the security notice.
			Untrusted: len(f.Findings) > 0,
			Findings:  append([]security.InjectionFinding(nil), f.Findings...),
		})
	}
	return items
}
