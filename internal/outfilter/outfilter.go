// Package outfilter reduces noisy command output (build logs, test runs) to
// the lines that matter, without losing actionable diagnostics. The complete
// output is always stored separately by the caller so nothing is
// irrecoverable.
package outfilter

import (
	"fmt"
	"regexp"
	"strings"

	"github.com/RidTheWann/ROrchestrator/internal/tokens"
)

// Result is filtered output with accounting.
type Result struct {
	Text             string `json:"-"`
	OriginalLines    int    `json:"original_lines"`
	KeptLines        int    `json:"kept_lines"`
	OriginalTokens   int    `json:"original_tokens_est"`
	KeptTokens       int    `json:"kept_tokens_est"`
	DuplicatesMerged int    `json:"duplicates_merged"`
}

// Options tune filtering.
type Options struct {
	MaxLines     int // default 200
	ContextLines int // lines kept around important lines (default 2)
	// Disabled keeps every line (ANSI codes are still stripped). Used when
	// optimization.output_filtering is off.
	Disabled bool
}

var (
	ansiRe      = regexp.MustCompile(`\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07]*\x07`)
	importantRe = regexp.MustCompile(`(?i)(\berror\b|\berrors\b|\bfail(ed|ure|s)?\b|\bpanic\b|\bexception\b|traceback|\bassert|\bexpected\b|\bgot\b|\bwarning\b|undefined|cannot|not found|no such|denied|segmentation|fatal|\bE\d{3,4}\b|\bTS\d{4}\b|^\s*at\s+\S+\s*\(|\.(go|py|ts|tsx|js|rs|java|rb|c|cpp|cs|kt):\d+)`)
	noiseRe     = regexp.MustCompile(`(?i)^(=== (RUN|PAUSE|CONT)\s|--- PASS:|PASS$|ok\s+\S+\s+[\d.]+s|\s*(Downloading|Downloaded|Fetching|Resolving|Installing|Compiling|Checking|Updating|Building|Collecting|Requirement already satisfied)\b|\s*\[?=*>?\s*\]?\s*\d{1,3}%|npm (WARN|notice) (deprecated|config)|\s*\.+\s*$|\s*✓\s)`)
	passCountRe = regexp.MustCompile(`^(ok\s+\S+\s+[\d.]+s|--- PASS:)`)
)

// Filter returns the important parts of command output.
func Filter(output string, opts Options) Result {
	if opts.MaxLines <= 0 {
		opts.MaxLines = 200
	}
	if opts.ContextLines < 0 {
		opts.ContextLines = 0
	} else if opts.ContextLines == 0 {
		opts.ContextLines = 2
	}
	clean := ansiRe.ReplaceAllString(output, "")
	// Windows tools (and some PTYs) emit CRLF line endings. Normalize them
	// first so the bare-"\r" progress handling below does not mistake every
	// line terminator for a progress overwrite and wipe the whole line.
	clean = strings.ReplaceAll(clean, "\r\n", "\n")
	raw := strings.Split(strings.TrimRight(clean, "\n"), "\n")
	res := Result{OriginalLines: len(raw), OriginalTokens: tokens.Estimate(output)}
	if opts.Disabled {
		res.Text = strings.TrimRight(clean, "\n")
		res.KeptLines, res.KeptTokens = len(raw), tokens.Estimate(res.Text)
		return res
	}
	// Carriage-return progress updates: keep only the final state of a line.
	lines := make([]string, 0, len(raw))
	for _, l := range raw {
		// A trailing "\r" (e.g. "100%\r\r\n") ends the final state; it does
		// not start a new, empty one.
		l = strings.TrimRight(l, "\r")
		if i := strings.LastIndex(l, "\r"); i >= 0 {
			l = l[i+1:]
		}
		lines = append(lines, strings.TrimRight(l, " \t"))
	}
	// Short output is kept verbatim (minus escape codes): filtering it would
	// save little and risk dropping context.
	if len(lines) <= 40 {
		res.Text = strings.Join(lines, "\n")
		res.KeptLines = len(lines)
		res.KeptTokens = tokens.Estimate(res.Text)
		return res
	}
	keep := make([]bool, len(lines))
	passes := 0
	for i, l := range lines {
		if noiseRe.MatchString(l) {
			if passCountRe.MatchString(l) {
				passes++
			}
			continue
		}
		if importantRe.MatchString(l) {
			for j := maxInt(0, i-opts.ContextLines); j <= minInt(len(lines)-1, i+opts.ContextLines); j++ {
				if !noiseRe.MatchString(lines[j]) {
					keep[j] = true
				}
			}
		}
	}
	// Always keep the last few non-noise lines (summaries live there).
	tailKept := 0
	for i := len(lines) - 1; i >= 0 && tailKept < 5; i-- {
		if strings.TrimSpace(lines[i]) != "" && !noiseRe.MatchString(lines[i]) {
			keep[i] = true
			tailKept++
		}
	}
	var out []string
	seen := map[string]int{}
	gap := false
	prev := ""
	repeat := 0
	flushRepeat := func() {
		if repeat > 0 {
			out = append(out, fmt.Sprintf("  (previous line repeated %d more times)", repeat))
			res.DuplicatesMerged += repeat
			repeat = 0
		}
	}
	for i, l := range lines {
		if !keep[i] {
			gap = true
			continue
		}
		if l == prev && l != "" {
			repeat++
			continue
		}
		flushRepeat()
		key := strings.TrimSpace(l)
		if importantRe.MatchString(l) && seen[key] > 0 && len(key) > 20 {
			seen[key]++
			res.DuplicatesMerged++
			continue
		}
		seen[key]++
		if gap && len(out) > 0 {
			out = append(out, "  …")
		}
		gap = false
		out = append(out, l)
		prev = l
	}
	flushRepeat()
	if passes > 0 {
		out = append(out, fmt.Sprintf("[%d passing test/package lines omitted]", passes))
	}
	if len(out) > opts.MaxLines {
		head := opts.MaxLines * 2 / 3
		tail := opts.MaxLines - head
		omitted := len(out) - head - tail
		out = append(append(append([]string{}, out[:head]...), fmt.Sprintf("  … %d more lines omitted (full output saved) …", omitted)), out[len(out)-tail:]...)
	}
	res.Text = strings.Join(out, "\n")
	res.KeptLines = len(out)
	res.KeptTokens = tokens.Estimate(res.Text)
	return res
}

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
