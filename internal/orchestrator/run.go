package orchestrator

import (
	"context"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/cache"
	"github.com/RidTheWann/ROrchestrator/internal/contextpack"
	"github.com/RidTheWann/ROrchestrator/internal/fsutil"
	"github.com/RidTheWann/ROrchestrator/internal/gitx"
	"github.com/RidTheWann/ROrchestrator/internal/index"
	"github.com/RidTheWann/ROrchestrator/internal/memory"
	"github.com/RidTheWann/ROrchestrator/internal/metrics"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/quality"
	"github.com/RidTheWann/ROrchestrator/internal/retrieval"
	"github.com/RidTheWann/ROrchestrator/internal/router"
	"github.com/RidTheWann/ROrchestrator/internal/rules"
	"github.com/RidTheWann/ROrchestrator/internal/security"
	"github.com/RidTheWann/ROrchestrator/internal/session"
	"github.com/RidTheWann/ROrchestrator/internal/store"
)

// Run statuses.
const (
	StatusSuccess            = "success"
	StatusVerificationFailed = "verification_failed"
	StatusUnverified         = "unverified"
	StatusNoChanges          = "no_changes"
	StatusProviderError      = "provider_error"
	StatusDryRun             = "dry_run"
	StatusCanceled           = "canceled"
)

// Sentinel errors mapped to exit codes by the CLI.
var (
	ErrVerificationFailed = errors.New("verification failed")
	ErrNeedsConfirmation  = errors.New("confirmation required")
)

// RunOptions configure a task run.
type RunOptions struct {
	Task        string
	Agent       string
	Mode        string
	DryRun      bool
	NoVerify    bool
	NoReview    bool
	Continue    bool
	SessionID   string
	NewSession  bool
	Permission  string
	Isolate     bool
	ConfirmFull bool
	// ProviderSessions maps provider name -> ROrchestrator session ID for
	// interactive continuity across turns (each provider keeps its own native
	// session; incompatible sessions are never resumed across providers).
	ProviderSessions map[string]string
	// ModelOverrides maps provider name -> model name for interactive /model
	// selection without mutating persisted configuration.
	ModelOverrides map[string]string
}

// Invocation records one provider call.
type Invocation struct {
	Provider  string               `json:"provider"`
	Role      string               `json:"role"`
	SessionID string               `json:"session_id,omitempty"`
	Resumed   bool                 `json:"resumed"`
	Status    string               `json:"status"`
	Error     string               `json:"error,omitempty"`
	Result    *provider.Result     `json:"result,omitempty"`
	Local     metrics.LocalMetrics `json:"local,omitempty"`
	Estimates metrics.Estimates    `json:"estimates"`
	Pack      contextpack.Metrics  `json:"pack"`
	// err keeps the provider's sentinel error (ErrAuth, ErrUnavailable, ...)
	// so callers can map it to an exit code; Error is its redacted text.
	err error
}

// Err returns the invocation's failure as an error that still matches the
// provider sentinel errors with errors.Is, or nil on success.
func (inv Invocation) Err() error {
	if inv.Status == "ok" {
		return nil
	}
	sentinels := []error{provider.ErrAuth, provider.ErrUnavailable, provider.ErrNotInstalled, provider.ErrUnsupported, provider.ErrExecution}
	for _, s := range sentinels {
		if inv.err != nil && errors.Is(inv.err, s) {
			return fmt.Errorf("%w: %s", s, strings.TrimPrefix(inv.Error, s.Error()+": "))
		}
	}
	return fmt.Errorf("%w: %s", provider.ErrExecution, inv.Error)
}

// RunReport is the outcome of a run.
type RunReport struct {
	RunID            string               `json:"run_id"`
	Status           string               `json:"status"`
	Task             string               `json:"task"`
	Decision         router.Decision      `json:"decision"`
	FailoverFrom     string               `json:"failover_from,omitempty"`
	Session          string               `json:"session,omitempty"`
	ProviderSession  string               `json:"provider_session,omitempty"`
	Invocations      []Invocation         `json:"invocations"`
	Result           string               `json:"result,omitempty"`
	ChangedFiles     []string             `json:"changed_files,omitempty"`
	SensitiveChanges []string             `json:"sensitive_changes,omitempty"`
	Verification     *quality.Report      `json:"verification,omitempty"`
	VerifyNote       string               `json:"verify_note,omitempty"`
	FixAttempts      int                  `json:"fix_attempts"`
	ReviewProvider   string               `json:"review_provider,omitempty"`
	ReviewText       string               `json:"review,omitempty"`
	Selection        retrieval.Selection  `json:"selection"`
	Prompt           string               `json:"prompt,omitempty"`
	Reported         provider.Usage       `json:"reported_usage"`
	Local            metrics.LocalMetrics `json:"local_measured,omitempty"`
	LocalCache       cache.Snapshot       `json:"local_cache,omitempty"`
	Estimated        metrics.Estimates    `json:"estimated"`
	Warnings         []string             `json:"warnings,omitempty"`
	WorkDir          string               `json:"work_dir"`
	WorktreeBranch   string               `json:"worktree_branch,omitempty"`
	LogDir           string               `json:"log_dir,omitempty"`
	IndexStats       index.Stats          `json:"index_stats"`
	Duration         time.Duration        `json:"duration"`
}

func (r *RunReport) warn(e *Engine, msg string) {
	r.Warnings = append(r.Warnings, msg)
	e.Out.Warn(msg)
}

// baseConstraints are guardrails stated to every implementing agent. They
// complement (never replace) the provider's own permission enforcement.
func baseConstraints(role string) []string {
	c := []string{
		"Work only inside the project directory; do not modify files outside it.",
		"Never read, print or copy secrets (.env files, keys, tokens, credentials).",
		"Do not run destructive or remote-changing commands (git push, git reset --hard, rm -rf, publishing, deployments).",
	}
	if role != contextpack.RoleImplement && role != contextpack.RoleFix {
		c = append(c, "Do not modify any files.")
	}
	return c
}

// Run executes a task end to end.
func (e *Engine) Run(ctx context.Context, opts RunOptions) (*RunReport, error) {
	start := time.Now()
	rep := &RunReport{RunID: store.NewID("run"), Task: opts.Task, WorkDir: e.Root}
	defer func() {
		rep.Duration = time.Since(start)
		if e.Cache != nil {
			rep.LocalCache = e.Cache.SessionStats()
			_ = e.Cache.FlushStats()
		}
	}()
	if strings.TrimSpace(opts.Task) == "" {
		return rep, errors.New("task description is empty")
	}
	if n, _ := store.PruneRuns(e.Root, e.Cfg.Storage.RetentionDays); n > 0 {
		e.Out.Info(fmt.Sprintf("pruned %d run log directories older than %d days", n, e.Cfg.Storage.RetentionDays))
	}

	e.Out.Stage("Index", "updating project index")
	idx, st, err := e.LoadIndex(ctx)
	if err != nil {
		return rep, err
	}
	rep.IndexStats = st
	e.Out.Info(fmt.Sprintf("%d files indexed (%d new, %d updated, %d removed, %d reused, %d excluded)", st.Total, st.Added, st.Updated, st.Removed, st.Reused, st.Excluded))
	if st.Reused > 0 || st.CacheHits > 0 {
		e.Out.Stage("Cache", fmt.Sprintf("reusing valid local artifacts (%d reused, %d cache hits)", st.Reused, st.CacheHits))
	}

	e.Out.Stage("Providers", "detecting native CLIs")
	statuses := e.DetectProviders(ctx, true)
	var avail []router.Availability
	for _, s := range statuses {
		avail = append(avail, s.Availability())
	}

	e.Out.Stage("Context", "retrieving relevant context")
	q := e.query(opts.Task, e.Cfg.Context.BudgetTokens, e.Cfg.Context.MaxFiles, nil)
	sel := e.retrieve(idx, q)

	decision, err := router.Route(router.Input{Task: opts.Task, Mode: opts.Mode, Agent: opts.Agent,
		CandidateFiles: sel.CandidateFiles, Providers: avail, Config: e.Cfg})
	rep.Decision = decision
	if err != nil {
		return rep, err
	}
	if opts.Permission != "" && decision.Role == contextpack.RoleImplement {
		decision.Permission = opts.Permission
		rep.Decision = decision
	}
	if opts.NoReview {
		rep.Decision.Review, decision.Review = false, false
	}
	if decision.Permission == provider.PermFull && !opts.ConfirmFull {
		return rep, fmt.Errorf("%w: permission policy \"full\" lets the agent run any command without approval; re-run with --yes to confirm", ErrNeedsConfirmation)
	}
	if decision.BudgetTokens < q.BudgetTokens || decision.MaxFiles < q.MaxFiles {
		q = e.query(opts.Task, decision.BudgetTokens, decision.MaxFiles, nil)
		sel = e.retrieve(idx, q)
	}
	rep.Selection = sel
	e.Out.Stage("Route", fmt.Sprintf("selected %s (%s, %s)", decision.Primary, decision.Role, decision.Permission))
	e.Out.Info(fmt.Sprintf("route: %s / %s complexity / %s risk → %s (%s, %s)", decision.Type, decision.Complexity, decision.Risk, decision.Primary, decision.Role, decision.Permission))
	for _, f := range sel.InjectionFindings {
		rep.warn(e, fmt.Sprintf("possible prompt injection in %s:%d (%q); content is fenced as untrusted data", f.Source, f.Line, f.Match))
	}

	sess, resumed, err := e.resolveSession(opts, decision.Primary)
	if err != nil {
		return rep, err
	}
	rep.Session = sess.ID

	// A resumed session keeps working where it worked before: in its own
	// isolated worktree when it had one, rather than a fresh one whose
	// snapshot would miss the agent's edits.
	g := e.Git
	workDir := e.Root
	resumeDir := ""
	if resumed && sess.WorkDir != "" && filepath.Clean(sess.WorkDir) != filepath.Clean(e.Root) {
		if fi, err := os.Stat(sess.WorkDir); err == nil && fi.IsDir() {
			resumeDir = sess.WorkDir
		}
	}
	switch {
	case resumeDir != "":
		workDir = resumeDir
		if !opts.DryRun {
			rg, err := gitx.Open(ctx, resumeDir)
			if err != nil {
				return rep, fmt.Errorf("open session worktree %s: %w", rel(e.Root, resumeDir), err)
			}
			g = rg
			rep.WorktreeBranch = rg.Branch(ctx)
			e.Out.Info(fmt.Sprintf("resuming in isolated worktree %s on branch %s", rel(e.Root, resumeDir), rep.WorktreeBranch))
		}
	case (opts.Isolate || e.Cfg.Execution.Isolation == "worktree") && decision.Role == contextpack.RoleImplement && !opts.DryRun:
		// Isolation in a dedicated git worktree.
		wd, branch, wg, err := e.isolate(ctx, rep.RunID)
		if err != nil {
			return rep, err
		}
		workDir, g, rep.WorktreeBranch = wd, wg, branch
		e.Out.Info(fmt.Sprintf("isolated worktree %s on branch %s", rel(e.Root, wd), branch))
	}
	rep.WorkDir = workDir

	var verifyNames []string
	if decision.Role == contextpack.RoleImplement && e.Cfg.Quality.Enabled && !opts.NoVerify {
		for _, c := range quality.Detect(workDir, e.Cfg.Quality, nil) {
			if c.SkipReason == "" {
				verifyNames = append(verifyNames, c.Name)
			}
		}
	}
	conventions, dynMemory := e.memorySectionsFor(opts.Task)
	pack := contextpack.Build(contextpack.Input{
		Task: opts.Task, Role: decision.Role, Constraints: baseConstraints(decision.Role),
		Selection: sel, ProjectSummary: e.projectSummary(idx), Conventions: conventions, Memory: dynMemory,
		Verification: verifyNames, PriorChunks: sess.SentChunks, PriorProjectMapHash: sess.ProjectMapHash,
		Dedup: e.Cfg.Optimization.Deduplication, Compress: e.Cfg.Optimization.Compression,
		Resumed: resumed && e.Cfg.Optimization.SessionDedup,
	})
	if opts.DryRun {
		rep.Prompt = pack.Prompt
		rep.Status = StatusDryRun
		rep.Estimated = estimates(sel, pack.Metrics, 0)
		if e.Cache != nil {
			cs := e.Cache.SessionStats()
			rep.Local = metrics.LocalMetrics{
				LocalCacheHits:            cs.Hits,
				LocalCacheMisses:          cs.Misses,
				BytesReused:               cs.BytesReused + rep.IndexStats.BytesReused,
				BytesRecomputed:           cs.BytesRecomputed,
				FilesRead:                 rep.IndexStats.FilesRead,
				FilesParsed:               rep.IndexStats.FilesParsed,
				ContextRetrievedChunks:    pack.Metrics.ChunksIncluded,
				ContextDeduplicatedChunks: pack.Metrics.ChunksDeduped,
				StablePrefixBytes:         pack.Metrics.StablePrefixBytes,
			}
		}
		return rep, nil
	}
	rep.LogDir = e.RunLogDir(rep.RunID)

	var snap *gitx.Snapshot
	if g != nil {
		if snap, err = g.TakeSnapshot(ctx); err != nil {
			rep.warn(e, "could not snapshot git state: "+err.Error())
		}
	} else if decision.Role == contextpack.RoleImplement {
		rep.warn(e, "not a git repository: changes cannot be tracked or verified precisely")
	}

	e.Out.Stage("Execute", fmt.Sprintf("%s (%s)", decision.Primary, decision.Role))
	inv := e.invoke(ctx, rep, invokeArgs{provider: decision.Primary, role: decision.Role, permission: decision.Permission,
		model: opts.ModelOverrides[decision.Primary], pack: pack, sel: sel, sess: sess, resumed: resumed,
		workDir: workDir, timeout: e.Cfg.Execution.Timeout.Duration, step: 1})
	rep.ProviderSession = sess.ProviderSessionID
	if inv.Result != nil {
		rep.Result = inv.Result.Text
		for _, d := range inv.Result.PermissionDenials {
			rep.warn(e, "provider denied an action that needed approval: "+d)
		}
	}
	if inv.Status != "ok" {
		if ctx.Err() == nil {
			if backup := e.pickFailoverProvider(inv, opts, avail, decision.Primary); backup != "" {
				dirty := false
				if g != nil && snap != nil {
					if changed, cerr := g.ChangedSince(ctx, snap); cerr == nil && len(changed) > 0 {
						dirty = true
						rep.warn(e, fmt.Sprintf("skipping automatic failover to %s because %s already modified %d file(s)", backup, decision.Primary, len(changed)))
					}
				}
				if !dirty {
					primaryName := decision.Primary
					e.Out.Stage("Failover", fmt.Sprintf("%s unavailable — switching to %s", primaryName, backup))
					rep.warn(e, fmt.Sprintf("%s failed (%s); automatically failing over to %s", primaryName, inv.Error, backup))
					rep.FailoverFrom = primaryName
					decision.Primary = backup
					if decision.Review && decision.Reviewer == backup {
						// The planned reviewer is now the author. The failed
						// provider is not usable, so the review runs in a fresh
						// read-only session of the same provider; say so.
						decision.Reasons = append(decision.Reasons, "after failover the reviewer is the same provider as the author (fresh read-only session)")
						rep.warn(e, fmt.Sprintf("review after failover uses %s, which also wrote the changes, in a fresh read-only session", backup))
					}
					rep.Decision = decision

					backupSess, backupResumed, serr := e.resolveSession(opts, backup)
					if serr == nil {
						sess, resumed = backupSess, backupResumed
						rep.Session = sess.ID
						backupPack := contextpack.Build(contextpack.Input{
							Task: opts.Task, Role: decision.Role, Constraints: baseConstraints(decision.Role),
							Selection: sel, ProjectSummary: e.projectSummary(idx), Conventions: conventions, Memory: dynMemory,
							Verification: verifyNames, PriorChunks: sess.SentChunks, PriorProjectMapHash: sess.ProjectMapHash,
							Dedup: e.Cfg.Optimization.Deduplication, Compress: e.Cfg.Optimization.Compression,
							Resumed: resumed && e.Cfg.Optimization.SessionDedup,
						})
						e.Out.Stage("Execute", fmt.Sprintf("%s (%s, failover)", backup, decision.Role))
						inv = e.invoke(ctx, rep, invokeArgs{provider: backup, role: decision.Role, permission: decision.Permission,
							model: opts.ModelOverrides[backup], pack: backupPack, sel: sel, sess: sess, resumed: resumed,
							workDir: workDir, timeout: e.Cfg.Execution.Timeout.Duration, step: 2})
						rep.ProviderSession = sess.ProviderSessionID
						if inv.Result != nil {
							rep.Result = inv.Result.Text
							for _, d := range inv.Result.PermissionDenials {
								rep.warn(e, "provider denied an action that needed approval: "+d)
							}
						}
					}
				}
			}
		}
		if inv.Status != "ok" {
			rep.Status = StatusProviderError
			if ctx.Err() != nil {
				rep.Status = StatusCanceled
			}
			return rep, fmt.Errorf("%s: %w", decision.Primary, inv.Err())
		}
	}

	if decision.Role != contextpack.RoleImplement {
		// Answers are not stored as memory: they go stale as code changes.
		rep.Status = StatusSuccess
		return rep, nil
	}

	// Inspect changes.
	if g != nil && snap != nil {
		changed, err := g.ChangedSince(ctx, snap)
		if err != nil {
			rep.warn(e, "could not inspect changes: "+err.Error())
		}
		rep.ChangedFiles = changed
		for _, c := range changed {
			if security.SensitiveChangePath(c) {
				rep.SensitiveChanges = append(rep.SensitiveChanges, c)
				rep.warn(e, "sensitive file changed: "+c)
			}
		}
		sess.State.FilesTouched = mergeUnique(sess.State.FilesTouched, changed)
		_ = session.Open(e.Root).Save(sess)
	}
	if g != nil && len(rep.ChangedFiles) == 0 {
		rep.Status = StatusNoChanges
		e.Out.Info("the agent made no file changes")
		return rep, nil
	}

	// Verification with targeted recovery.
	if !e.Cfg.Quality.Enabled || opts.NoVerify {
		rep.Status, rep.VerifyNote = StatusUnverified, noteVerifyDisabled
	} else {
		e.verifyAndFix(ctx, rep, idx, sess, decision, workDir, g, snap)
	}

	// Optional independent review of the final changes.
	if decision.Review && len(rep.ChangedFiles) > 0 {
		e.reviewRun(ctx, rep, decision, workDir, g)
	}
	e.remember(opts.Task, rep)
	if rep.Status == StatusVerificationFailed {
		return rep, ErrVerificationFailed
	}
	return rep, nil
}

func (e *Engine) query(task string, budget, maxFiles int, focus []string) retrieval.Query {
	return retrieval.Query{Task: task, BudgetTokens: budget, MaxFiles: maxFiles,
		FullFileMaxTokens: e.Cfg.Context.FullFileMaxTokens, FocusPaths: focus, DetectInjection: e.Cfg.Security.DetectInjection}
}

func (e *Engine) retrieve(idx *index.Index, q retrieval.Query) retrieval.Selection {
	if !e.Cfg.Optimization.SmartRetrieval {
		// Without smart retrieval the agent explores the repository itself.
		return retrieval.Selection{FilesConsidered: len(idx.Files), ProjectTokens: idx.Map.TotalTokens}
	}
	sel, _ := retrieval.RetrieveCached(idx, q, e.Cache)
	return sel
}

func (e *Engine) projectSummary(idx *index.Index) string {
	if !e.Cfg.Context.IncludeProjectMap {
		return ""
	}
	return idx.Map.Summary(12)
}

// memorySectionsFor separates stable project-wide architecture decisions and
// unified instruction files (RO.md, AGENTS.md, CLAUDE.md, .rorch/rules.md —
// placed in the deterministic prompt prefix) from dynamic task-relevant notes
// and summaries (placed in the dynamic task section).
func (e *Engine) memorySectionsFor(task string) (conventions, dynamic []contextpack.MemoryItem) {
	if loadedRules := rules.Load(e.Root); len(loadedRules) > 0 {
		conventions = append(conventions, rules.ToConventions(loadedRules)...)
	}
	if !e.Cfg.Context.IncludeMemory {
		return conventions, nil
	}
	m, err := memory.Load(e.Root)
	if err != nil {
		return conventions, nil
	}
	convSeen := map[string]bool{}
	decisions := 0
	for _, it := range m.Items {
		if it.Kind != memory.KindDecision {
			continue
		}
		conventions = append(conventions, contextpack.MemoryItem{ID: it.ID, Text: it.Text, Source: it.Source, Summary: it.Summary})
		convSeen[it.ID] = true
		decisions++
		if decisions >= 12 {
			break
		}
	}
	for _, it := range m.Relevant(task, 5) {
		if convSeen[it.ID] {
			continue
		}
		dynamic = append(dynamic, contextpack.MemoryItem{ID: it.ID, Text: it.Text, Source: it.Source, Summary: it.Summary})
	}
	return conventions, dynamic
}

func (e *Engine) remember(task string, rep *RunReport) {
	// Only implementation runs that changed files leave a summary, and the
	// summary states facts ROrchestrator observed itself (changed files and
	// its own verification result) rather than the agent's narrative, which
	// can be wrong or stale (e.g. "I could not run the tests").
	if len(rep.ChangedFiles) == 0 || (rep.Status != StatusSuccess && rep.Status != StatusUnverified) {
		return
	}
	m, err := memory.Load(e.Root)
	if err != nil {
		return
	}
	files := rep.ChangedFiles
	more := ""
	if len(files) > 8 {
		files, more = files[:8], fmt.Sprintf(" (+%d more)", len(rep.ChangedFiles)-8)
	}
	verified := "not verified"
	if rep.VerifyNote != "" {
		verified = "not verified: " + rep.VerifyNote
	}
	if rep.Status == StatusSuccess && rep.Verification != nil {
		var names []string
		for _, r := range rep.Verification.Results {
			if r.Status == "passed" {
				names = append(names, r.Check.Name)
			}
		}
		verified = "verified by ROrchestrator (" + strings.Join(names, ", ") + " passed)"
	}
	text := fmt.Sprintf("Task %q: changed %s%s; %s.", provider.Truncate(task, 120), strings.Join(files, ", "), more, verified)
	m.Add(memory.KindSummary, text, rep.RunID, true)
	_ = m.Save()
}

// resolveSession picks the session for this run: explicit --session,
// interactive per-provider session map, --continue (latest compatible),
// optional auto reuse, or a new session.
func (e *Engine) resolveSession(opts RunOptions, providerName string) (*session.Session, bool, error) {
	st := session.Open(e.Root)
	fp := session.Fingerprint(e.Root, e.Remote)
	wantModel := e.Cfg.ProviderConfig(providerName).Model
	if ov := opts.ModelOverrides[providerName]; ov != "" {
		wantModel = ov
	}
	if opts.SessionID != "" {
		s, err := st.Get(opts.SessionID)
		if err != nil {
			return nil, false, err
		}
		w, err := session.CheckCompatible(s, fp, e.Branch)
		if err != nil {
			return nil, false, err
		}
		if w != "" {
			e.Out.Warn(w)
		}
		if aw := session.CheckAffinity(s, wantModel); aw != "" {
			e.Out.Warn(aw)
		}
		if s.Provider != providerName {
			return nil, false, fmt.Errorf("session %s belongs to provider %s, but this run routes to %s (use --agent %s)", s.ID, s.Provider, providerName, s.Provider)
		}
		return s, true, nil
	}
	if !opts.NewSession && opts.ProviderSessions != nil {
		if sid := opts.ProviderSessions[providerName]; sid != "" {
			s, err := st.Get(sid)
			if err == nil && s.Provider == providerName {
				if w, cerr := session.CheckCompatible(s, fp, e.Branch); cerr == nil {
					if w != "" {
						e.Out.Warn(w)
					}
					if aw := session.CheckAffinity(s, wantModel); aw != "" {
						e.Out.Warn(aw)
					} else {
						e.Out.Info(fmt.Sprintf("resuming session %s (%s %s)", s.ID, providerName, provider.Truncate(s.ProviderSessionID, 13)))
						return s, true, nil
					}
				}
			}
		}
	}
	if opts.Continue || (e.Cfg.Session.AutoReuse && !opts.NewSession) {
		s, err := st.FindReusableForModel(providerName, wantModel, fp, e.Branch, e.Cfg.Session.ReuseWindow.Duration)
		if err != nil {
			return nil, false, err
		}
		if s != nil {
			if aw := session.CheckAffinity(s, wantModel); aw != "" {
				e.Out.Warn(aw)
			}
			e.Out.Info(fmt.Sprintf("resuming session %s (%s %s)", s.ID, providerName, provider.Truncate(s.ProviderSessionID, 13)))
			return s, true, nil
		}
		if opts.Continue {
			e.Out.Warn("no compatible recent session to continue; starting a new one")
		}
	}
	s := session.New(providerName, e.Root, fp, e.Branch, e.Root)
	s.Model = wantModel
	return s, false, nil
}

func (e *Engine) isolate(ctx context.Context, runID string) (string, string, *gitx.Git, error) {
	if e.Git == nil {
		return "", "", nil, errors.New("worktree isolation requires a git repository")
	}
	st, err := e.Git.Status(ctx)
	if err != nil {
		return "", "", nil, err
	}
	for _, c := range st {
		if !strings.HasPrefix(c.Path, ".rorch/") {
			return "", "", nil, errors.New("worktree isolation requires a clean working tree (commit or stash your changes first) so the agent sees the same code that was indexed")
		}
	}
	dir := filepath.Join(store.Dir(e.Root), "worktrees", runID)
	branch := "rorch/" + runID
	if err := e.Git.AddWorktree(ctx, dir, branch); err != nil {
		return "", "", nil, err
	}
	g, err := gitx.Open(ctx, dir)
	if err != nil {
		return "", "", nil, err
	}
	return dir, branch, g, nil
}

type invokeArgs struct {
	provider   string
	role       string
	permission string
	model      string
	pack       contextpack.Output
	sel        retrieval.Selection
	sess       *session.Session
	resumed    bool
	workDir    string
	timeout    time.Duration
	step       int
	filtered   int
}

// invoke runs one provider call, streams events, and persists session,
// metrics and logs.
func (e *Engine) invoke(ctx context.Context, rep *RunReport, a invokeArgs) Invocation {
	inv := Invocation{Provider: a.provider, Role: a.role, Resumed: a.resumed, Pack: a.pack.Metrics}
	p, ok := e.Providers[a.provider]
	if !ok {
		inv.Status, inv.Error = "error", "unknown provider "+a.provider
		rep.Invocations = append(rep.Invocations, inv)
		return inv
	}
	pc := e.Cfg.ProviderConfig(a.provider)
	model := pc.Model
	if a.model != "" {
		model = a.model
	}
	req := provider.TaskRequest{
		Prompt: a.pack.Prompt, WorkDir: a.workDir, Model: model, Permission: a.permission,
		Timeout: a.timeout, KillGrace: e.Cfg.Execution.KillGrace.Duration, ExtraArgs: pc.ExtraArgs,
		AllowedTools: e.Cfg.Permissions.ClaudeAllowedTools, DisallowedTools: e.Cfg.Permissions.ClaudeDisallowedTools,
	}
	if a.resumed {
		req.SessionID = a.sess.ProviderSessionID
	}
	if rep.LogDir != "" {
		_ = fsutil.AtomicWrite(filepath.Join(rep.LogDir, fmt.Sprintf("prompt-%d-%s.md", a.step, a.role)), []byte(a.pack.Prompt), 0o600)
	}
	start := time.Now()
	var res *provider.Result
	observedModel := model
	ch, err := p.Execute(ctx, req)
	if err == nil {
		res, err = provider.Collect(ch, func(ev provider.Event) {
			if ev.Type == provider.EventInit && ev.Model != "" && observedModel == "" {
				observedModel = ev.Model
			}
			e.Out.AgentEvent(a.provider, ev)
		})
	}
	inv.Result = res
	inv.Estimates = estimates(a.sel, a.pack.Metrics, a.filtered)

	prefixMatched := a.sess != nil && a.sess.PrefixHash != "" && a.pack.PrefixHash != "" && a.sess.PrefixHash == a.pack.PrefixHash
	local := metrics.LocalMetrics{
		ContextRetrievedChunks:    a.pack.Metrics.ChunksIncluded,
		ContextDeduplicatedChunks: a.pack.Metrics.ChunksDeduped,
		StablePrefixBytes:         a.pack.Metrics.StablePrefixBytes,
		StablePrefixMatched:       prefixMatched,
	}
	if a.resumed {
		local.SessionReused = 1
	}
	// Attribute local cache and index activity to the first step of the run.
	if a.step == 1 {
		local.FilesRead = rep.IndexStats.FilesRead
		local.FilesParsed = rep.IndexStats.FilesParsed
		if e.Cache != nil {
			cs := e.Cache.SessionStats()
			local.LocalCacheHits = cs.Hits
			local.LocalCacheMisses = cs.Misses
			local.BytesReused = cs.BytesReused
			local.BytesRecomputed = cs.BytesRecomputed
		}
	}
	inv.Local = local
	rep.Local.Add(local)

	status := "ok"
	if err != nil {
		status = "error"
		if ctx.Err() != nil {
			status = "canceled"
		}
		inv.Error = security.Redact(err.Error())
		inv.err = err
	}
	inv.Status = status
	if res != nil {
		inv.SessionID = res.SessionID
		rep.Reported.Add(res.Usage)
		if res.SessionID != "" {
			a.sess.ProviderSessionID = res.SessionID
		}
		if rep.LogDir != "" {
			_ = fsutil.AtomicWrite(filepath.Join(rep.LogDir, fmt.Sprintf("result-%d-%s.md", a.step, a.role)), []byte(security.Redact(res.Text)), 0o600)
		}
	}
	addEstimates(&rep.Estimated, inv.Estimates)
	// Persist the session only when the provider session is known, so a
	// failed first call does not leave an unusable session behind.
	if a.sess.ProviderSessionID != "" {
		a.sess.MergeSent(a.pack.SentChunks)
		if a.pack.ProjectMapHash != "" {
			a.sess.ProjectMapHash = a.pack.ProjectMapHash
		}
		if a.pack.PrefixHash != "" {
			a.sess.PrefixHash = a.pack.PrefixHash
		}
		if observedModel != "" && a.sess.Model == "" {
			a.sess.Model = observedModel
		}
		if a.sess.State.Task == "" {
			a.sess.State.Task = provider.Truncate(rep.Task, 500)
		}
		if res != nil {
			a.sess.State.LastResult = provider.Truncate(security.Redact(res.Text), 1000)
		}
		a.sess.WorkDir = a.workDir
		a.sess.AddTurn(session.Turn{At: time.Now().UTC(), RunID: rep.RunID, Role: a.role, Task: rep.Task, Status: status})
		st := session.Open(e.Root)
		if err := st.Save(a.sess); err != nil {
			e.Out.Warn("could not save session: " + err.Error())
		}
		_, _ = st.Prune(e.Cfg.Session.MaxSessions)
	}
	if e.Cfg.Analytics.Enabled {
		r := metrics.Record{RunID: rep.RunID, SessionID: a.sess.ID, Provider: a.provider, Role: a.role, Status: status,
			Resumed: a.resumed, DurationMS: time.Since(start).Milliseconds(), Local: local, Estimated: inv.Estimates,
			FilesSelected: countMode(a.sel, false), FilesReferenced: a.pack.Metrics.FilesReferenced, ChunksDeduped: a.pack.Metrics.ChunksDeduped}
		if res != nil {
			r.Reported = res.Usage
		}
		if err := metrics.Append(e.Root, r); err != nil {
			e.Out.Warn("could not record metrics: " + err.Error())
		}
	}
	rep.Invocations = append(rep.Invocations, inv)
	return inv
}

func estimates(sel retrieval.Selection, m contextpack.Metrics, filtered int) metrics.Estimates {
	return metrics.Estimates{
		PromptTokens: m.PromptTokens, ContextTokens: m.ContextTokens, CandidateTokens: sel.CandidateTokens,
		ProjectTokens: sel.ProjectTokens, DedupRemovedTokens: m.DedupRemovedTokens,
		CompressionSavedTokens: m.CompressionSavedTokens, OutputFilteredTokens: filtered,
		StablePrefixTokens: m.StablePrefixTokens,
	}
}

func addEstimates(dst *metrics.Estimates, s metrics.Estimates) {
	dst.PromptTokens += s.PromptTokens
	dst.ContextTokens += s.ContextTokens
	dst.CandidateTokens += s.CandidateTokens
	dst.ProjectTokens = s.ProjectTokens
	dst.DedupRemovedTokens += s.DedupRemovedTokens
	dst.CompressionSavedTokens += s.CompressionSavedTokens
	dst.OutputFilteredTokens += s.OutputFilteredTokens
	dst.StablePrefixTokens += s.StablePrefixTokens
}

func countMode(sel retrieval.Selection, refs bool) int {
	n := 0
	for _, f := range sel.Files {
		if (f.Mode == retrieval.ModeReference) == refs {
			n++
		}
	}
	return n
}

func mergeUnique(a, b []string) []string {
	m := map[string]bool{}
	for _, x := range a {
		m[x] = true
	}
	for _, x := range b {
		m[x] = true
	}
	out := make([]string, 0, len(m))
	for k := range m {
		out = append(out, k)
	}
	sort.Strings(out)
	if len(out) > 200 {
		out = out[:200]
	}
	return out
}

// knownFiles maps indexed paths for failure attribution.
func knownFiles(idx *index.Index) map[string]bool {
	if idx == nil {
		return nil
	}
	m := make(map[string]bool, len(idx.Files))
	for p := range idx.Files {
		m[p] = true
	}
	return m
}

// pickFailoverProvider selects an alternate usable provider when the primary
// fails due to temporary unavailability, rate limits, or quota exhaustion.
// Never overrides an explicitly pinned provider (--agent or non-auto mode).
func (e *Engine) pickFailoverProvider(inv Invocation, opts RunOptions, avail []router.Availability, primary string) string {
	if !e.Cfg.General.AutoFailover || opts.Agent != "" {
		return ""
	}
	mode := opts.Mode
	if mode == "" {
		mode = e.Cfg.General.RoutingMode
	}
	switch mode {
	case "", "auto", "cross-review", "cross-agent":
	default:
		return ""
	}
	if !isRetryableAvailabilityError(inv) {
		return ""
	}
	for _, a := range avail {
		if a.Name != primary && a.Usable() {
			return a.Name
		}
	}
	return ""
}

func isRetryableAvailabilityError(inv Invocation) bool {
	if inv.err != nil && errors.Is(inv.err, provider.ErrUnavailable) {
		return true
	}
	low := strings.ToLower(inv.Error)
	for _, kw := range []string{
		"rate limit", "rate_limit", "too many requests", "429",
		"overloaded", "529", "service unavailable", "503",
		"quota exceeded", "capacity", "temporarily unavailable",
	} {
		if strings.Contains(low, kw) {
			return true
		}
	}
	return false
}
