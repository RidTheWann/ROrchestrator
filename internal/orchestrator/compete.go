package orchestrator

import (
	"context"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"sync"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/contextpack"
	"github.com/RidTheWann/ROrchestrator/internal/gitx"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/quality"
	"github.com/RidTheWann/ROrchestrator/internal/retrieval"
	"github.com/RidTheWann/ROrchestrator/internal/router"
	"github.com/RidTheWann/ROrchestrator/internal/security"
	"github.com/RidTheWann/ROrchestrator/internal/session"
	"github.com/RidTheWann/ROrchestrator/internal/store"
)

// CompeteOptions configure a parallel multi-provider Arena run where multiple
// providers solve the same task concurrently in isolated git worktrees and are
// scored objectively by the repository's own verification suite.
type CompeteOptions struct {
	Task           string
	Providers      []string // optional subset; defaults to all usable providers
	NoVerify       bool
	KeepWorktrees  bool   // retain worktrees after returning so callers can inspect or apply
	Apply          string // "" | "best" | "claude" | "antigravity"
	ModelOverrides map[string]string
}

// CompeteCandidate holds one competitor's isolated execution and verification results.
type CompeteCandidate struct {
	Provider         string          `json:"provider"`
	Status           string          `json:"status"`
	Score            int             `json:"score"`
	ScoreNotes       []string        `json:"score_notes,omitempty"`
	ChangedFiles     []string        `json:"changed_files,omitempty"`
	SensitiveChanges []string        `json:"sensitive_changes,omitempty"`
	DiffLines        int             `json:"diff_lines"`
	Diff             string          `json:"diff,omitempty"`
	Verification     *quality.Report `json:"verification,omitempty"`
	Reported         provider.Usage  `json:"reported_usage"`
	Duration         time.Duration   `json:"duration"`
	WorkDir          string          `json:"work_dir,omitempty"`
	Branch           string          `json:"branch,omitempty"`
	Summary          string          `json:"summary,omitempty"`
	Error            string          `json:"error,omitempty"`
}

// CompeteReport summarizes a head-to-head dual-agent Arena run.
type CompeteReport struct {
	ArenaID      string             `json:"arena_id"`
	Task         string             `json:"task"`
	Candidates   []CompeteCandidate `json:"candidates"`
	Winner       string             `json:"winner,omitempty"`
	WinnerReason string             `json:"winner_reason,omitempty"`
	Applied      string             `json:"applied,omitempty"`
	Duration     time.Duration      `json:"duration"`

	// base is the project's state when the arena started; applying checks
	// it so a late apply cannot overwrite work done since.
	base *gitx.Snapshot
}

// ErrArenaStale is returned when files a candidate would change were edited
// in the project after the arena started.
var ErrArenaStale = errors.New("project changed since the arena started")

// AutoApplicable reports whether a candidate may be applied without being
// named explicitly: it changed files and none of its checks failed.
func AutoApplicable(c CompeteCandidate) bool {
	return len(c.ChangedFiles) > 0 && (c.Status == StatusSuccess || c.Status == StatusUnverified)
}

// ArenaConflicts lists the files cand would change that were edited in the
// project after the arena started (or since it was last checked).
func (e *Engine) ArenaConflicts(ctx context.Context, rep *CompeteReport, cand CompeteCandidate) ([]string, error) {
	if rep == nil || rep.base == nil || e.Git == nil {
		return nil, nil
	}
	changed, err := e.Git.ChangedSince(ctx, rep.base)
	if err != nil {
		return nil, err
	}
	touched := map[string]bool{}
	for _, p := range changed {
		touched[p] = true
	}
	var out []string
	for _, p := range cand.ChangedFiles {
		if touched[p] {
			out = append(out, p)
		}
	}
	return out, nil
}

// ApplyArenaCandidate applies cand after checking that none of its files were
// edited in the project since the arena started.
func (e *Engine) ApplyArenaCandidate(ctx context.Context, rep *CompeteReport, cand CompeteCandidate) error {
	conflicts, err := e.ArenaConflicts(ctx, rep, cand)
	if err != nil {
		return err
	}
	if len(conflicts) > 0 {
		return fmt.Errorf("%w: %s edited since; run the arena again", ErrArenaStale, strings.Join(conflicts, ", "))
	}
	return e.ApplyCompeteCandidate(ctx, cand)
}

// Compete executes the same task concurrently across all usable providers
// (typically Claude Code and Antigravity) in separate isolated git worktrees,
// verifies each solution with the project's build/lint/test suite, and ranks
// them objectively.
func (e *Engine) Compete(ctx context.Context, opts CompeteOptions) (*CompeteReport, error) {
	start := time.Now()
	rep := &CompeteReport{ArenaID: store.NewID("arena"), Task: opts.Task}
	defer func() { rep.Duration = time.Since(start) }()

	if strings.TrimSpace(opts.Task) == "" {
		return rep, errors.New("task description is empty")
	}
	if e.Git == nil {
		return rep, errors.New("compete mode requires a git repository")
	}
	if e.Git.Head(ctx) == "" {
		return rep, errors.New("compete mode requires at least one commit")
	}
	st, err := e.Git.Status(ctx)
	if err != nil {
		return rep, err
	}
	for _, c := range st {
		if strings.HasPrefix(c.Path, ".rorch/") || security.IsSecretPath(c.Path) {
			continue
		}
		return rep, errors.New("compete mode requires a clean working tree (commit or stash changes first) so both agents start from identical code")
	}
	if rep.base, err = e.Git.TakeSnapshot(ctx); err != nil {
		return rep, err
	}

	e.Out.Stage("Arena", "detecting providers and building shared context")
	statuses := e.DetectProviders(ctx, true)
	if err := ctx.Err(); err != nil {
		return rep, err
	}
	usableMap := map[string]bool{}
	var usable []string
	for _, s := range statuses {
		if s.Availability().Usable() {
			usableMap[s.Name] = true
			usable = append(usable, s.Name)
		}
	}
	targets := usable
	if len(opts.Providers) > 0 {
		targets = nil
		for _, p := range opts.Providers {
			if usableMap[p] {
				targets = append(targets, p)
			}
		}
	}
	if len(targets) < 2 {
		return rep, fmt.Errorf("%w: compete mode needs at least 2 installed and signed-in providers (found %d: %v); run `RO doctor`",
			router.ErrNoProvider, len(targets), targets)
	}
	sort.Strings(targets)

	idx, _, err := e.LoadIndex(ctx)
	if err != nil {
		return rep, err
	}
	q := e.query(opts.Task, e.Cfg.Context.BudgetTokens, e.Cfg.Context.MaxFiles, nil)
	sel := e.retrieve(idx, q)
	conventions, dynMemory := e.memorySectionsFor(opts.Task)
	summary := e.projectSummary(idx)

	var verifyNames []string
	if e.Cfg.Quality.Enabled && !opts.NoVerify {
		for _, c := range quality.Detect(e.Root, e.Cfg.Quality, nil) {
			if c.SkipReason == "" {
				verifyNames = append(verifyNames, c.Name)
			}
		}
	}

	// Create isolated worktrees serially to avoid .git/worktrees lock contention.
	type slot struct {
		provider string
		workDir  string
		branch   string
		git      *gitx.Git
	}
	slots := make([]slot, 0, len(targets))
	cleanupSlots := func() {
		for _, s := range slots {
			_ = e.Git.ForceRemoveWorktree(context.Background(), s.workDir)
			_ = e.Git.DeleteBranch(context.Background(), s.branch)
		}
	}
	for _, prov := range targets {
		dir := filepath.Join(store.Dir(e.Root), "worktrees", rep.ArenaID+"-"+prov)
		branch := "rorch/" + rep.ArenaID + "-" + prov
		if err := e.Git.AddWorktree(ctx, dir, branch); err != nil {
			cleanupSlots()
			return rep, fmt.Errorf("create arena worktree for %s: %w", prov, err)
		}
		g, err := gitx.Open(ctx, dir)
		if err != nil {
			_ = e.Git.ForceRemoveWorktree(context.Background(), dir)
			_ = e.Git.DeleteBranch(context.Background(), branch)
			cleanupSlots()
			return rep, err
		}
		slots = append(slots, slot{provider: prov, workDir: dir, branch: branch, git: g})
	}

	e.Out.Stage("Compete", fmt.Sprintf("running %s in parallel isolated worktrees", strings.Join(targets, " vs ")))

	results := make([]CompeteCandidate, len(slots))
	var outMu sync.Mutex
	var wg sync.WaitGroup
	for i, s := range slots {
		wg.Add(1)
		go func(i int, s slot) {
			defer wg.Done()
			results[i] = e.runCompetitor(ctx, rep.ArenaID, s.provider, s.workDir, s.branch, s.git, opts, sel, summary, conventions, dynMemory, verifyNames, &outMu)
		}(i, s)
	}
	wg.Wait()

	if ctx.Err() != nil {
		// Canceled or interrupted: report what ran, apply nothing.
		rep.Candidates = results
		if !opts.KeepWorktrees {
			e.CleanupCompete(context.Background(), rep)
		}
		return rep, ctx.Err()
	}

	// Rank candidates deterministically: higher score, fewer failed checks,
	// fewer sensitive file edits, faster completion.
	sort.SliceStable(results, func(i, j int) bool {
		a, b := results[i], results[j]
		if a.Score != b.Score {
			return a.Score > b.Score
		}
		af, bf := candidateFailedChecks(a), candidateFailedChecks(b)
		if af != bf {
			return af < bf
		}
		if len(a.SensitiveChanges) != len(b.SensitiveChanges) {
			return len(a.SensitiveChanges) < len(b.SensitiveChanges)
		}
		return a.Duration < b.Duration
	})
	rep.Candidates = results

	if len(results) > 0 && results[0].Status != StatusProviderError && results[0].Status != StatusCanceled && len(results[0].ChangedFiles) > 0 {
		rep.Winner = results[0].Provider
		rep.WinnerReason = buildWinnerReason(results)
	}

	if opts.Apply != "" {
		if err := e.applyArenaChoice(ctx, rep, opts.Apply); err != nil {
			if !opts.KeepWorktrees {
				e.CleanupCompete(context.Background(), rep)
			}
			return rep, err
		}
	}

	if !opts.KeepWorktrees {
		e.CleanupCompete(context.Background(), rep)
	}
	return rep, nil
}

func (e *Engine) runCompetitor(
	ctx context.Context,
	arenaID, prov, workDir, branch string,
	g *gitx.Git,
	opts CompeteOptions,
	sel retrieval.Selection,
	summary string,
	conventions, dynMemory []contextpack.MemoryItem,
	verifyNames []string,
	outMu *sync.Mutex,
) CompeteCandidate {
	t0 := time.Now()
	cand := CompeteCandidate{
		Provider: prov,
		WorkDir:  workDir,
		Branch:   branch,
	}

	sub := &Engine{
		Root:      e.Root,
		Cfg:       e.Cfg,
		Git:       g,
		Providers: e.Providers,
		Cache:     e.Cache,
		Out:       NopReporter{},
		Branch:    branch,
		Remote:    e.Remote,
		Accounts:  e.Accounts,
		Quota:     e.Quota,
		Models:    e.Models,
	}
	subRep := &RunReport{
		RunID:   arenaID + "-" + prov,
		Task:    opts.Task,
		WorkDir: workDir,
		LogDir:  e.RunLogDir(arenaID + "-" + prov),
	}

	snap, _ := g.TakeSnapshot(ctx)
	pack := contextpack.Build(contextpack.Input{
		Task:           opts.Task,
		Role:           contextpack.RoleImplement,
		Constraints:    baseConstraints(contextpack.RoleImplement),
		Selection:      sel,
		ProjectSummary: summary,
		Conventions:    conventions,
		Memory:         dynMemory,
		Verification:   verifyNames,
		Dedup:          e.Cfg.Optimization.Deduplication,
		Compress:       e.Cfg.Optimization.Compression,
	})
	sess := session.New(prov, e.Root, e.fingerprint(), branch, workDir)
	inv := sub.invoke(ctx, subRep, invokeArgs{
		provider:   prov,
		role:       contextpack.RoleImplement,
		permission: e.Cfg.Permissions.Policy,
		model:      opts.ModelOverrides[prov],
		pack:       pack,
		sel:        sel,
		sess:       sess,
		workDir:    workDir,
		timeout:    e.Cfg.Execution.Timeout.Duration,
		step:       1,
	})
	cand.Reported = subRep.Reported
	if inv.Result != nil {
		cand.Summary = strings.TrimSpace(inv.Result.Text)
	}

	if inv.Status != "ok" {
		cand.Status = StatusProviderError
		if ctx.Err() != nil {
			cand.Status = StatusCanceled
		}
		cand.Error = inv.Error
		cand.Duration = time.Since(t0)
		scoreCandidate(&cand)
		outMu.Lock()
		e.Out.Info(fmt.Sprintf("arena [%s]: %s (%s)", prov, StatusLabel(cand.Status), cand.Duration.Round(100*time.Millisecond)))
		outMu.Unlock()
		return cand
	}

	if snap != nil {
		changed, _ := g.ChangedSince(ctx, snap)
		cand.ChangedFiles = changed
		for _, c := range changed {
			if security.SensitiveChangePath(c) {
				cand.SensitiveChanges = append(cand.SensitiveChanges, c)
			}
		}
	}

	if len(cand.ChangedFiles) == 0 {
		cand.Status = StatusNoChanges
	} else {
		if diff, derr := g.Diff(ctx, "", cand.ChangedFiles); derr == nil {
			cand.Diff = diff
			if strings.TrimSpace(diff) != "" {
				cand.DiffLines = len(strings.Split(strings.TrimRight(diff, "\n"), "\n"))
			}
		}
		if !e.Cfg.Quality.Enabled || opts.NoVerify {
			cand.Status = StatusUnverified
		} else {
			checks := quality.Detect(workDir, e.Cfg.Quality, cand.ChangedFiles)
			qr := quality.Run(ctx, checks, sub.qualityOpts(workDir, nil, subRep.LogDir))
			cand.Verification = &qr
			switch {
			case qr.Ran == 0:
				cand.Status = StatusUnverified
			case qr.Passed():
				cand.Status = StatusSuccess
			default:
				cand.Status = StatusVerificationFailed
			}
		}
	}

	cand.Duration = time.Since(t0)
	scoreCandidate(&cand)

	outMu.Lock()
	e.Out.Info(fmt.Sprintf("arena [%s]: %s · score %d · %d file(s) · %s",
		prov, StatusLabel(cand.Status), cand.Score, len(cand.ChangedFiles), cand.Duration.Round(100*time.Millisecond)))
	outMu.Unlock()
	return cand
}

func scoreCandidate(c *CompeteCandidate) {
	score := 0
	var notes []string
	switch c.Status {
	case StatusSuccess:
		score += 100
		notes = append(notes, "all verification checks passed (+100)")
	case StatusUnverified:
		score += 50
		notes = append(notes, "edits produced, no checks available (+50)")
	case StatusVerificationFailed:
		score += 10
		failed := candidateFailedChecks(*c)
		pen := failed * 15
		score -= pen
		notes = append(notes, fmt.Sprintf("verification failed: %d check(s) (-%d)", failed, pen))
	case StatusNoChanges:
		score += 5
		notes = append(notes, "no file changes (+5)")
	default:
		score -= 100
		notes = append(notes, "execution error (-100)")
	}
	if len(c.SensitiveChanges) > 0 {
		pen := len(c.SensitiveChanges) * 10
		score -= pen
		notes = append(notes, fmt.Sprintf("%d sensitive file change(s) (-%d)", len(c.SensitiveChanges), pen))
	}
	if c.DiffLines > 0 && c.DiffLines <= 400 && (c.Status == StatusSuccess || c.Status == StatusUnverified) {
		score += 5
		notes = append(notes, "concise diff (+5)")
	}
	c.Score = score
	c.ScoreNotes = notes
}

func candidateFailedChecks(c CompeteCandidate) int {
	if c.Verification == nil {
		return 0
	}
	return c.Verification.Failed
}

func buildWinnerReason(ranked []CompeteCandidate) string {
	if len(ranked) == 0 {
		return ""
	}
	top := ranked[0]
	if len(ranked) == 1 {
		return fmt.Sprintf("%s (%s, score %d)", top.Provider, StatusLabel(top.Status), top.Score)
	}
	second := ranked[1]
	if top.Score > second.Score {
		return fmt.Sprintf("%s scored %d vs %s %d (%s vs %s)",
			top.Provider, top.Score, second.Provider, second.Score, top.Status, second.Status)
	}
	return fmt.Sprintf("%s tied on score (%d) and won tie-break (faster / cleaner)", top.Provider, top.Score)
}

// applyArenaChoice applies the candidate named by choice ("best" or a
// provider). "best" only applies a winner whose checks did not fail; a
// candidate named explicitly is applied whatever its status.
func (e *Engine) applyArenaChoice(ctx context.Context, rep *CompeteReport, choice string) error {
	want := choice
	if want == "best" {
		want = rep.Winner
		if want == "" {
			return nil
		}
	}
	for _, c := range rep.Candidates {
		if c.Provider != want {
			continue
		}
		if choice == "best" && !AutoApplicable(c) {
			return fmt.Errorf("%w: winner %s did not pass its checks, nothing applied (apply it anyway with --apply %s)",
				ErrVerificationFailed, c.Provider, c.Provider)
		}
		if err := e.ApplyArenaCandidate(ctx, rep, c); err != nil {
			return fmt.Errorf("apply %s solution: %w", want, err)
		}
		rep.Applied = want
		return nil
	}
	return fmt.Errorf("candidate %q not found in arena results", want)
}

// ApplyCompeteCandidate copies the winning competitor's changed files from its
// isolated worktree into the main project root safely (rejecting secret paths
// and path traversal).
func (e *Engine) ApplyCompeteCandidate(ctx context.Context, cand CompeteCandidate) error {
	if cand.WorkDir == "" {
		return errors.New("candidate worktree is no longer available")
	}
	if len(cand.ChangedFiles) == 0 {
		return fmt.Errorf("%s made no file changes to apply", cand.Provider)
	}
	rootAbs, err := filepath.Abs(e.Root)
	if err != nil {
		return err
	}
	workAbs, err := filepath.Abs(cand.WorkDir)
	if err != nil {
		return err
	}
	for _, relPath := range cand.ChangedFiles {
		if security.IsSecretPath(relPath) {
			continue
		}
		src := filepath.Join(workAbs, filepath.FromSlash(relPath))
		dst := filepath.Join(rootAbs, filepath.FromSlash(relPath))
		cleanSrc, err := filepath.Abs(src)
		if err != nil || !strings.HasPrefix(cleanSrc, workAbs+string(filepath.Separator)) {
			return fmt.Errorf("refusing path outside worktree: %q", relPath)
		}
		cleanDst, err := filepath.Abs(dst)
		if err != nil || !strings.HasPrefix(cleanDst, rootAbs+string(filepath.Separator)) {
			return fmt.Errorf("refusing path outside project root: %q", relPath)
		}
		// Lstat both sides: a symlink in the worktree is copied as a link,
		// never followed, and a link in the project is replaced, not written
		// through.
		info, err := os.Lstat(cleanSrc)
		if os.IsNotExist(err) {
			_ = os.Remove(cleanDst)
			continue
		}
		if err != nil || info.IsDir() {
			continue
		}
		if err := os.MkdirAll(filepath.Dir(cleanDst), 0o755); err != nil {
			return err
		}
		if di, err := os.Lstat(cleanDst); err == nil && di.Mode()&os.ModeSymlink != 0 {
			if err := os.Remove(cleanDst); err != nil {
				return err
			}
		}
		if info.Mode()&os.ModeSymlink != 0 {
			target, err := os.Readlink(cleanSrc)
			if err != nil {
				return err
			}
			_ = os.Remove(cleanDst)
			if err := os.Symlink(target, cleanDst); err != nil {
				return err
			}
			continue
		}
		if !info.Mode().IsRegular() {
			continue
		}
		data, err := os.ReadFile(cleanSrc)
		if err != nil {
			return err
		}
		if err := os.WriteFile(cleanDst, data, info.Mode().Perm()); err != nil {
			return err
		}
	}
	return nil
}

// CleanupCompete removes all ephemeral worktrees and rorch/* branches created
// for an Arena run.
func (e *Engine) CleanupCompete(ctx context.Context, rep *CompeteReport) {
	if e.Git == nil || rep == nil {
		return
	}
	for i := range rep.Candidates {
		if rep.Candidates[i].WorkDir != "" {
			_ = e.Git.ForceRemoveWorktree(ctx, rep.Candidates[i].WorkDir)
			rep.Candidates[i].WorkDir = ""
		}
		if rep.Candidates[i].Branch != "" {
			_ = e.Git.DeleteBranch(ctx, rep.Candidates[i].Branch)
			rep.Candidates[i].Branch = ""
		}
	}
}
