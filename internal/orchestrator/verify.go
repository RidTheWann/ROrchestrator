package orchestrator

import (
	"context"
	"fmt"
	"path/filepath"
	"strconv"
	"strings"
	"unicode/utf8"

	"github.com/RidTheWann/ROrchestrator/internal/contextpack"
	"github.com/RidTheWann/ROrchestrator/internal/gitx"
	"github.com/RidTheWann/ROrchestrator/internal/index"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/quality"
	"github.com/RidTheWann/ROrchestrator/internal/router"
	"github.com/RidTheWann/ROrchestrator/internal/security"
	"github.com/RidTheWann/ROrchestrator/internal/session"
)

// StatusLabel is the word shown to people for a run status. Like any coding
// CLI, a task that finished with nothing to check reads as "DONE"; only work
// whose checks ran and passed reads as "SUCCESS". The machine-readable status
// (--json, exit codes, arena scores) is unchanged: such runs stay "unverified".
func StatusLabel(status string) string {
	switch status {
	case StatusSuccess:
		return "SUCCESS"
	case StatusUnverified:
		return "DONE"
	case StatusVerificationFailed:
		return "FAILED"
	case StatusNoChanges:
		return "NO CHANGES"
	case StatusProviderError:
		return "ERROR"
	case StatusCanceled:
		return "CANCELED"
	}
	return strings.ToUpper(status)
}

// Notes explaining why finished work was not checked. They are plain
// statements, not warnings: having no checks is normal for many projects.
const (
	noteNoChecks        = "not checked (no tests or linters found for these files)"
	noteVerifyDisabled  = "not checked (verification disabled)"
	noteNotCheckedShort = "not checked"
)

// skippedNote summarizes why every check was skipped, e.g. a linter that the
// project configures but that is not installed on this machine.
func skippedNote(r quality.Report) string {
	seen := map[string]bool{}
	var reasons []string
	for _, res := range r.Results {
		if res.Status == "skipped" && res.Detail != "" && !seen[res.Detail] {
			seen[res.Detail] = true
			reasons = append(reasons, res.Detail)
		}
	}
	if len(reasons) == 0 {
		return noteNotCheckedShort
	}
	return noteNotCheckedShort + " (" + strings.Join(reasons, "; ") + ")"
}

// VerificationLine renders a run's verification outcome for summaries: the
// plain note when nothing was checked, otherwise the check counts.
func VerificationLine(rep *RunReport) string {
	if rep.Status == StatusUnverified && rep.VerifyNote != "" {
		return rep.VerifyNote
	}
	if v := rep.Verification; v != nil {
		return fmt.Sprintf("%d ran, %d failed, %d skipped", v.Ran, v.Failed, v.Skipped)
	}
	return rep.VerifyNote
}

func (e *Engine) qualityOpts(workDir string, idx *index.Index, logDir string) quality.RunOptions {
	return quality.RunOptions{Dir: workDir, Timeout: e.Cfg.Quality.CommandTimeout.Duration, LogDir: logDir,
		Policy: security.CommandPolicy{AllowShell: e.Cfg.Security.AllowShellCommands}, KnownFiles: knownFiles(idx),
		NoFilter: !e.Cfg.Optimization.OutputFiltering, Cache: e.Cache}
}

// verifyAndFix runs targeted checks for the changed files; on failure it
// resumes the same provider session with only the focused failure context,
// then re-runs just the failed checks, and finally the full targeted set once
// to catch regressions introduced by the fix.
func (e *Engine) verifyAndFix(ctx context.Context, rep *RunReport, idx *index.Index, sess *session.Session,
	d router.Decision, workDir string, g *gitx.Git, snap *gitx.Snapshot) {
	changed := rep.ChangedFiles
	if g == nil {
		changed = nil // unknown: verify everything
	}
	checks := quality.Detect(workDir, e.Cfg.Quality, changed)
	if len(checks) == 0 {
		// Shown once, in the summary: no need to interrupt the run for it.
		rep.Status, rep.VerifyNote = StatusUnverified, noteNoChecks
		return
	}
	e.Out.Stage("Verify", fmt.Sprintf("%d checks", len(checks)))
	ver := quality.Run(ctx, checks, e.qualityOpts(workDir, idx, rep.LogDir))
	e.reportChecks(ver)
	for attempt := 1; attempt <= e.Cfg.Quality.MaxFixAttempts && ver.Failed > 0 && ctx.Err() == nil; attempt++ {
		rep.FixAttempts = attempt
		e.Out.Stage("Fix", fmt.Sprintf("attempt %d/%d: sending focused failure context to %s", attempt, e.Cfg.Quality.MaxFixAttempts, d.Primary))
		idx = e.workIndex(ctx, idx, workDir)
		focus := mergeUnique(ver.FailingPaths, rep.ChangedFiles)
		fixTask := "The changes you made for the task below fail verification. Fix the failures.\nOriginal task: " + rep.Task
		q := e.query(fixTask+"\n"+strings.Join(ver.FailingPaths, " "), d.BudgetTokens/2, 6, focus)
		sel := e.retrieve(idx, q)
		pack := contextpack.Build(contextpack.Input{
			Task: fixTask, Role: contextpack.RoleFix, Selection: sel,
			Attachments: []contextpack.Attachment{{Label: "Failing checks", Content: ver.FailureContext()}},
			PriorChunks: sess.SentChunks, PriorProjectMapHash: sess.ProjectMapHash,
			Dedup: e.Cfg.Optimization.Deduplication, Compress: e.Cfg.Optimization.Compression,
			Resumed: sess.ProviderSessionID != "" && e.Cfg.Optimization.SessionDedup,
		})
		inv := e.invoke(ctx, rep, invokeArgs{provider: d.Primary, role: contextpack.RoleFix, permission: d.Permission,
			pack: pack, sel: sel, sess: sess, resumed: sess.ProviderSessionID != "", workDir: workDir,
			timeout: e.Cfg.Execution.Timeout.Duration, step: attempt + 1, filtered: ver.FilteredTokensSaved(), route: primaryRoute(rep, d.Primary)})
		if inv.Status != "ok" {
			rep.warn(e, "fix attempt failed: "+inv.Error)
			break
		}
		if inv.Result != nil {
			rep.Result = inv.Result.Text
		}
		if g != nil && snap != nil {
			if ch, err := g.ChangedSince(ctx, snap); err == nil {
				e.recordChanges(rep, sess, ch)
			}
		}
		// Re-run only what failed first.
		e.Out.Stage("Verify", "re-running failed checks")
		retry := quality.Run(ctx, ver.FailedChecks(), e.qualityOpts(workDir, idx, rep.LogDir))
		e.reportChecks(retry)
		if retry.Failed > 0 {
			ver = mergeReports(ver, retry)
			continue
		}
		// Then the full targeted set for the (possibly larger) change set.
		e.Out.Stage("Verify", "full targeted re-check after fix")
		changed = rep.ChangedFiles
		if g == nil {
			changed = nil
		}
		ver = quality.Run(ctx, quality.Detect(workDir, e.Cfg.Quality, changed), e.qualityOpts(workDir, idx, rep.LogDir))
		e.reportChecks(ver)
	}
	rep.Verification = &ver
	recordVerification(sess, &ver)
	if sess != nil && sess.ProviderSessionID != "" {
		if err := session.Open(e.Root).Save(sess); err != nil {
			e.Out.Warn("could not save session: " + err.Error())
		}
	}
	switch {
	case ver.Failed > 0:
		rep.Status = StatusVerificationFailed
	case ver.Ran == 0:
		rep.Status, rep.VerifyNote = StatusUnverified, skippedNote(ver)
	default:
		rep.Status = StatusSuccess
	}
}

// workIndex refreshes the index of the files the agent works on and
// returns it. In worktree isolation the agent edits workDir, not the project
// root the index was loaded from, so the index is re-rooted there: a private
// copy, refreshed from workDir, that leaves the project's own index as it
// is. Later calls with the returned index refresh it in place.
func (e *Engine) workIndex(ctx context.Context, idx *index.Index, workDir string) *index.Index {
	if idx == nil {
		return nil
	}
	if workDir != "" && filepath.Clean(workDir) != filepath.Clean(idx.Root) {
		idx = indexAt(idx, workDir)
	}
	if _, err := idx.Update(ctx, index.Options{MaxFileBytes: e.Cfg.Context.MaxIndexFileBytes, Exclude: e.Cfg.Context.Exclude, Cache: e.Cache}); err != nil {
		e.Out.Warn("index refresh failed: " + err.Error())
	}
	return idx
}

// indexAt copies idx for another root holding (mostly) the same files. Its
// entries are copies, marked so that the next update reads every file again:
// their stat data describe files in the original root.
func indexAt(idx *index.Index, root string) *index.Index {
	cp := *idx
	cp.Root = root
	cp.Files = make(map[string]*index.FileEntry, len(idx.Files))
	for p, f := range idx.Files {
		if f == nil {
			continue
		}
		fe := *f
		fe.IndexedAt = 0
		cp.Files[p] = &fe
	}
	cp.Excluded = index.Excluded{}
	return &cp
}

// mergeReports replaces results of re-run checks in base.
func mergeReports(base, retry quality.Report) quality.Report {
	byCmd := map[string]quality.Result{}
	for _, r := range retry.Results {
		byCmd[r.Check.String()] = r
	}
	out := quality.Report{FailingPaths: retry.FailingPaths}
	for _, r := range base.Results {
		if nr, ok := byCmd[r.Check.String()]; ok {
			r = nr
		}
		out.Results = append(out.Results, r)
		switch r.Status {
		case "skipped":
			out.Skipped++
		case "failed", "error":
			out.Ran++
			out.Failed++
		default:
			out.Ran++
		}
	}
	return out
}

func (e *Engine) reportChecks(r quality.Report) {
	for _, res := range r.Results {
		msg := fmt.Sprintf("%-7s %s: %s", res.Status, res.Check.Kind, res.Check.String())
		if res.Detail != "" {
			msg += " (" + res.Detail + ")"
		}
		if res.Status == "failed" || res.Status == "error" {
			e.Out.Warn(msg)
		} else {
			e.Out.Info(msg)
		}
	}
}

// reviewRun performs the independent read-only review after a run.
func (e *Engine) reviewRun(ctx context.Context, rep *RunReport, d router.Decision, workDir string, g *gitx.Git, sr supportRouting) {
	if g == nil {
		rep.warn(e, "review skipped: not a git repository")
		return
	}
	e.Out.Stage("Review", "independent read-only review by "+d.Reviewer)
	task := "Independently review the changes made for this task: " + rep.Task
	if d.Collaborate {
		task += "\n" + verdictInstruction
	}
	text, err := e.review(ctx, rep, d.Reviewer, task, rep.ChangedFiles, "", workDir, g, d.BudgetTokens, sr)
	rep.ReviewProvider = d.Reviewer
	if err != nil {
		rep.warn(e, "review failed: "+err.Error())
		return
	}
	rep.ReviewText = text
}

// review builds a diff-based review prompt and runs it read-only in a fresh
// provider session. It warns if the reviewer modified files anyway.
func (e *Engine) review(ctx context.Context, rep *RunReport, reviewer, task string, paths []string, base, workDir string, g *gitx.Git, budget int, sr supportRouting) (string, error) {
	diff, err := g.Diff(ctx, base, paths)
	if err != nil {
		return "", err
	}
	if strings.TrimSpace(diff) == "" {
		return "", fmt.Errorf("no changes to review")
	}
	idx, _, err := e.LoadIndex(ctx)
	if err != nil {
		return "", err
	}
	if workDir != "" && filepath.Clean(workDir) != filepath.Clean(e.Root) {
		// The changes live in an isolated worktree: read the code there.
		idx = e.workIndex(ctx, idx, workDir)
	}
	diffText, omitted := capDiff(diff, budget)
	if len(omitted) > 0 {
		rep.warn(e, fmt.Sprintf("diff exceeds the review budget; %d files listed for the reviewer to read directly", len(omitted)))
	}
	focus := changedPathsFromDiff(diff)
	sel := e.retrieve(idx, e.query(task+" "+strings.Join(focus, " "), budget/3, 4, focus))
	atts := []contextpack.Attachment{{Label: "Changes under review (git diff)", Content: diffText}}
	if len(omitted) > 0 {
		atts = append(atts, contextpack.Attachment{Label: "Changed files not shown in the diff (read them directly)", Content: strings.Join(omitted, "\n")})
	}
	pack := contextpack.Build(contextpack.Input{Task: task, Role: contextpack.RoleReview, Constraints: baseConstraints(contextpack.RoleReview),
		Selection: sel, Attachments: atts, Dedup: e.Cfg.Optimization.Deduplication, Compress: e.Cfg.Optimization.Compression})
	snap, _ := g.TakeSnapshot(ctx)
	fp := e.fingerprint()
	sess := newSession(reviewer, e.Root, fp, e.Branch, workDir)
	inv := e.invoke(ctx, rep, e.routeSupport(ctx, sr, reviewer).apply(invokeArgs{provider: reviewer, role: contextpack.RoleReview, permission: provider.PermReadOnly,
		pack: pack, sel: sel, sess: sess, workDir: workDir, timeout: e.Cfg.Execution.ReviewTimeout.Duration, step: len(rep.Invocations) + 1}))
	if snap != nil {
		if ch, err := g.ChangedSince(ctx, snap); err == nil && len(ch) > 0 {
			rep.warn(e, "the reviewer modified files despite read-only mode: "+strings.Join(ch, ", "))
		}
	}
	if inv.Status != "ok" {
		return "", inv.Err()
	}
	if inv.Result == nil {
		return "", fmt.Errorf("reviewer returned no result")
	}
	return inv.Result.Text, nil
}

// capDiff keeps whole per-file sections until the estimated budget is used.
func capDiff(diff string, budget int) (string, []string) {
	sections := splitDiff(diff)
	var b strings.Builder
	var omitted []string
	used := 0
	for _, s := range sections {
		t := len(s.text) / 3 // conservative token estimate for diffs
		if used+t > budget && used > 0 {
			omitted = append(omitted, s.path)
			continue
		}
		if t > budget {
			// A single huge file diff: keep its head and say so, cut on a
			// character boundary.
			cut := budget * 3
			if cut < 0 {
				cut = 0
			}
			for cut > 0 && cut < len(s.text) && !utf8.RuneStart(s.text[cut]) {
				cut--
			}
			s.text = s.text[:cut] + "\n[diff truncated: read " + s.path + " directly for the rest]\n"
			t = budget
		}
		used += t
		b.WriteString(s.text)
	}
	return b.String(), omitted
}

type diffSection struct{ path, text string }

// splitDiff splits a git diff into per-file sections. Sections are slices of
// diff (no copying), so this is linear in the size of the diff.
func splitDiff(diff string) []diffSection {
	var out []diffSection
	start, off := 0, 0
	path := ""
	open, header := false, false
	for off < len(diff) {
		end := strings.IndexByte(diff[off:], '\n')
		if end < 0 {
			end = len(diff)
		} else {
			end += off + 1
		}
		line := diff[off:end]
		if strings.HasPrefix(line, "diff --git ") {
			if open || off > start {
				out = append(out, diffSection{path: path, text: diff[start:off]})
			}
			start, path, open, header = off, diffHeaderPath(strings.TrimRight(line, "\r\n")), true, true
		} else if header && strings.HasPrefix(line, "@@") {
			header = false
		} else if header && (strings.HasPrefix(line, "+++ b/") || strings.HasPrefix(line, "+++ \"b/")) {
			// The new name, unambiguous even when it contains spaces
			// (only in the file header: a hunk line may look the same).
			if p := unquoteDiffPath(strings.TrimRight(line[len("+++ "):], "\r\n")); p != "" {
				path = strings.TrimPrefix(p, "b/")
			}
		}
		off = end
	}
	if open || off > start {
		out = append(out, diffSection{path: path, text: diff[start:]})
	}
	return out
}

// diffHeaderPath returns the new path of a "diff --git a/<old> b/<new>"
// header. Names with spaces are not quoted by git, so for an unrenamed file
// the header is split where both halves name the same path.
func diffHeaderPath(line string) string {
	rest := strings.TrimPrefix(line, "diff --git ")
	if strings.HasPrefix(rest, "\"") {
		// Quoted names (special characters): "a/..." "b/...".
		if i := closingQuote(rest); i > 0 {
			second := strings.TrimSpace(rest[i+1:])
			if p := unquoteDiffPath(second); p != "" {
				return strings.TrimPrefix(p, "b/")
			}
		}
		return ""
	}
	if strings.HasPrefix(rest, "a/") && (len(rest)-len("a/ b/"))%2 == 0 {
		n := (len(rest) - len("a/ b/")) / 2
		if rest[2+n:2+n+3] == " b/" && rest[2:2+n] == rest[len(rest)-n:] {
			return rest[len(rest)-n:]
		}
	}
	if i := strings.LastIndex(rest, " b/"); i >= 0 {
		return unquoteDiffPath(rest[i+3:])
	}
	if f := strings.Fields(rest); len(f) >= 2 {
		return strings.TrimPrefix(f[len(f)-1], "b/")
	}
	return ""
}

// closingQuote returns the index of the quote that ends the C-style quoted
// string at the start of s, or -1.
func closingQuote(s string) int {
	for i := 1; i < len(s); i++ {
		switch s[i] {
		case '\\':
			i++
		case '"':
			return i
		}
	}
	return -1
}

// unquoteDiffPath undoes git's C-style quoting of a path ("a/caf\303\251").
func unquoteDiffPath(p string) string {
	if len(p) >= 2 && p[0] == '"' && p[len(p)-1] == '"' {
		if u, err := strconv.Unquote(p); err == nil {
			return u
		}
		return p[1 : len(p)-1]
	}
	return p
}

func changedPathsFromDiff(diff string) []string {
	var out []string
	for _, s := range splitDiff(diff) {
		if s.path != "" {
			out = append(out, s.path)
		}
	}
	return out
}
