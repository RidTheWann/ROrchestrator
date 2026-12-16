package workspace

import (
	"bytes"
	"fmt"
	"os"
	"path/filepath"
	"strings"

	"github.com/RidTheWann/ROrchestrator/internal/security"
)

const (
	// maxDiffBytes is the largest file whose content is diffed; larger
	// files are summarized (as git's untracked-file diff does).
	maxDiffBytes = 200 << 10
	// maxEdits bounds the Myers search; a file changed more than this is
	// shown as replaced.
	maxEdits    = 2000
	diffContext = 3
)

// Side is one version of a file for Diff.
type Side struct {
	Root string // directory holding the file
	// Missing marks a file that does not exist on this side.
	Missing bool
	// Unavailable marks content that cannot be shown (Note says why).
	Unavailable bool
	Note        string
}

// Diff renders a git-style unified diff of rel between old and new. Secret
// files are never shown, symbolic link targets are not included, and binary
// or large files are summarized.
func Diff(rel string, old, new Side) string {
	var b strings.Builder
	fmt.Fprintf(&b, "diff --git a/%s b/%s\n", rel, rel)
	if security.IsSecretPath(rel) {
		b.WriteString("[secret file diff omitted]\n")
		return b.String()
	}
	if old.Unavailable {
		fmt.Fprintf(&b, "(%s; content not compared)\n", old.Note)
		return b.String()
	}
	oldData, oldKind := read(old, rel)
	newData, newKind := read(new, rel)
	switch {
	case oldKind == kindMissing && newKind == kindMissing:
		return ""
	case oldKind == kindLink || newKind == kindLink:
		b.WriteString("symbolic link changed (target not included)\n")
		return b.String()
	case oldKind == kindLarge || newKind == kindLarge:
		b.WriteString("file too large to include\n")
		return b.String()
	case oldKind == kindBinary || newKind == kindBinary:
		fmt.Fprintf(&b, "Binary files %s and %s differ\n", label("a", rel, oldKind), label("b", rel, newKind))
		return b.String()
	}
	switch {
	case oldKind == kindMissing:
		b.WriteString("new file\n")
	case newKind == kindMissing:
		b.WriteString("deleted file\n")
	}
	fmt.Fprintf(&b, "--- %s\n+++ %s\n", label("a", rel, oldKind), label("b", rel, newKind))
	b.WriteString(Unified(lines(oldData), lines(newData)))
	return b.String()
}

type kind int

const (
	kindText kind = iota
	kindMissing
	kindLink
	kindBinary
	kindLarge
)

func read(s Side, rel string) ([]byte, kind) {
	if s.Missing || s.Unavailable {
		return nil, kindMissing
	}
	full := filepath.Join(s.Root, filepath.FromSlash(rel))
	info, err := os.Lstat(full)
	if err != nil {
		return nil, kindMissing
	}
	if info.Mode()&os.ModeSymlink != 0 {
		return nil, kindLink
	}
	if !info.Mode().IsRegular() {
		return nil, kindMissing
	}
	if info.Size() > maxDiffBytes {
		return nil, kindLarge
	}
	data, err := os.ReadFile(full)
	if err != nil {
		return nil, kindMissing
	}
	if bytes.IndexByte(data, 0) >= 0 {
		return nil, kindBinary
	}
	return data, kindText
}

func label(prefix, rel string, k kind) string {
	if k == kindMissing {
		return "/dev/null"
	}
	return prefix + "/" + rel
}

func lines(data []byte) []string {
	if len(data) == 0 {
		return nil
	}
	return strings.Split(strings.TrimSuffix(string(data), "\n"), "\n")
}

// edit is one step of an edit script: ' ' keep, '-' delete a[A], '+' insert
// b[B].
type edit struct {
	op   byte
	a, b int
}

// Unified returns the hunks (with three lines of context) that turn a into b.
func Unified(a, b []string) string {
	edits, ok := diffEdits(a, b, maxEdits)
	if !ok {
		edits = edits[:0]
		for i := range a {
			edits = append(edits, edit{'-', i, 0})
		}
		for j := range b {
			edits = append(edits, edit{'+', 0, j})
		}
	}
	type pos struct{ a, b int }
	at := make([]pos, len(edits))
	ai, bi := 0, 0
	for i, e := range edits {
		at[i] = pos{ai, bi}
		switch e.op {
		case ' ':
			ai++
			bi++
		case '-':
			ai++
		case '+':
			bi++
		}
	}
	var out strings.Builder
	i := 0
	for i < len(edits) {
		for i < len(edits) && edits[i].op == ' ' {
			i++
		}
		if i == len(edits) {
			break
		}
		start := i - diffContext
		if start < 0 {
			start = 0
		}
		end := i
		for end < len(edits) {
			if edits[end].op != ' ' {
				end++
				continue
			}
			// Extend over a run of kept lines only if another change
			// follows within 2*context lines.
			run := end
			for run < len(edits) && edits[run].op == ' ' {
				run++
			}
			if run < len(edits) && run-end <= 2*diffContext {
				end = run
				continue
			}
			end += diffContext
			if end > len(edits) {
				end = len(edits)
			}
			break
		}
		oldN, newN := 0, 0
		var body strings.Builder
		for _, e := range edits[start:end] {
			switch e.op {
			case ' ':
				oldN++
				newN++
				body.WriteString(" " + a[e.a] + "\n")
			case '-':
				oldN++
				body.WriteString("-" + a[e.a] + "\n")
			case '+':
				newN++
				body.WriteString("+" + b[e.b] + "\n")
			}
		}
		oldStart, newStart := at[start].a+1, at[start].b+1
		if oldN == 0 {
			oldStart--
		}
		if newN == 0 {
			newStart--
		}
		fmt.Fprintf(&out, "@@ -%s +%s @@\n", rng(oldStart, oldN), rng(newStart, newN))
		out.WriteString(body.String())
		i = end
	}
	return out.String()
}

func rng(start, n int) string {
	if n == 1 {
		return fmt.Sprint(start)
	}
	return fmt.Sprintf("%d,%d", start, n)
}

// diffEdits is myers with the common leading lines trimmed first, so the
// O(ND) search, its trace and its snakes cover only the rest. Its result is
// identical to myers(a, b, limit): Myers' first snake consumes exactly the
// common prefix, and every later step is the same with coordinates shifted.
// The common suffix is deliberately not trimmed: when a change is ambiguous
// (for example a repeated line), trimming it makes Myers align the edit
// differently, which would change the rendered hunks.
func diffEdits(a, b []string, limit int) ([]edit, bool) {
	pre := 0
	for pre < len(a) && pre < len(b) && a[pre] == b[pre] {
		pre++
	}
	if pre == 0 {
		return myers(a, b, limit)
	}
	rest, ok := myers(a[pre:], b[pre:], limit)
	if !ok {
		return nil, false
	}
	edits := make([]edit, 0, pre+len(rest))
	for i := 0; i < pre; i++ {
		edits = append(edits, edit{' ', i, i})
	}
	for _, e := range rest {
		edits = append(edits, edit{e.op, e.a + pre, e.b + pre})
	}
	return edits, true
}

// myers computes a shortest edit script with Myers' O(ND) algorithm. It
// gives up (ok = false) when more than limit edits are needed.
func myers(a, b []string, limit int) (edits []edit, ok bool) {
	n, m := len(a), len(b)
	off := limit + 1
	v := make([]int, 2*limit+3)
	var trace [][]int
	for d := 0; d <= limit; d++ {
		w := d + 1
		snap := make([]int, 2*w+1)
		copy(snap, v[off-w:off+w+1])
		trace = append(trace, snap)
		for k := -d; k <= d; k += 2 {
			var x int
			if k == -d || (k != d && v[off+k-1] < v[off+k+1]) {
				x = v[off+k+1]
			} else {
				x = v[off+k-1] + 1
			}
			y := x - k
			for x < n && y < m && a[x] == b[y] {
				x++
				y++
			}
			v[off+k] = x
			if x >= n && y >= m {
				return backtrack(trace, a, b), true
			}
		}
	}
	return nil, false
}

func backtrack(trace [][]int, a, b []string) []edit {
	var out []edit
	x, y := len(a), len(b)
	for d := len(trace) - 1; d >= 0; d-- {
		snap, w := trace[d], d+1
		get := func(k int) int { return snap[w+k] }
		k := x - y
		var pk int
		if k == -d || (k != d && get(k-1) < get(k+1)) {
			pk = k + 1
		} else {
			pk = k - 1
		}
		px := get(pk)
		py := px - pk
		for x > px && y > py {
			out = append(out, edit{' ', x - 1, y - 1})
			x--
			y--
		}
		if d > 0 {
			if x == px {
				out = append(out, edit{'+', x, y - 1})
				y--
			} else {
				out = append(out, edit{'-', x - 1, y})
				x--
			}
		}
	}
	for i, j := 0, len(out)-1; i < j; i, j = i+1, j-1 {
		out[i], out[j] = out[j], out[i]
	}
	return out
}
