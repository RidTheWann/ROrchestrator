// Package rules discovers and loads unified project instruction files
// (RO.md, AGENTS.md, CLAUDE.md, .rorch/rules.md) so both Claude Code and
// Antigravity share the same deterministic project conventions inside the
// stable prompt prefix.
package rules

import (
	"crypto/sha256"
	"encoding/hex"
	"os"
	"path/filepath"
	"strings"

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
func Load(root string) []RuleFile {
	if root == "" {
		return nil
	}
	rootAbs, err := filepath.Abs(root)
	if err != nil {
		return nil
	}
	var out []RuleFile
	total := 0
	for _, rel := range CandidateFiles {
		if total >= maxTotalRuleBytes {
			break
		}
		full := filepath.Join(rootAbs, filepath.FromSlash(rel))
		// Prevent symlink escapes outside the repository root.
		if resolved, err := filepath.EvalSymlinks(full); err == nil {
			if resolved != rootAbs && !strings.HasPrefix(resolved, rootAbs+string(filepath.Separator)) {
				continue
			}
		}
		info, err := os.Stat(full)
		if err != nil || info.IsDir() || info.Size() == 0 {
			continue
		}
		raw, err := os.ReadFile(full)
		if err != nil {
			continue
		}
		truncated := false
		limit := maxRuleFileBytes
		if rem := maxTotalRuleBytes - total; rem < limit {
			limit = rem
		}
		if len(raw) > limit {
			raw = raw[:limit]
			truncated = true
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
		})
	}
	return items
}
