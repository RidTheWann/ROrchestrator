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

	"github.com/RidTheWann/ROrchestrator/internal/account"
	"github.com/RidTheWann/ROrchestrator/internal/cache"
	"github.com/RidTheWann/ROrchestrator/internal/config"
	"github.com/RidTheWann/ROrchestrator/internal/contextpack"
	"github.com/RidTheWann/ROrchestrator/internal/fsutil"
	"github.com/RidTheWann/ROrchestrator/internal/gitx"
	"github.com/RidTheWann/ROrchestrator/internal/index"
	"github.com/RidTheWann/ROrchestrator/internal/memory"
	"github.com/RidTheWann/ROrchestrator/internal/metrics"
	"github.com/RidTheWann/ROrchestrator/internal/modelroute"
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
	// Account pins the run to one registered account (--account). The
	// account's provider becomes the routed provider.
	Account string
	// ProviderAccounts maps provider name -> account ID selected in
	// interactive mode (/account use).
	ProviderAccounts map[string]string
	// ProviderSessions maps an execution identity
	// (account.IdentityKey(provider, accountID); just the provider name for
	// the native login) -> ROrchestrator session ID for interactive
	// continuity across turns. A session is only resumed by the identity
	// that created it: never across providers, never across accounts.
	ProviderSessions map[string]string
	// ModelOverrides maps provider name -> model name for interactive /model
	// selection without mutating persisted configuration. An override
	// always wins over automatic model selection.
	ModelOverrides map[string]string
	// EffortOverride forces a reasoning-effort level (--effort, /effort).
	EffortOverride string
	// Routing overrides [router] mode for this run: manual | auto |
	// model-auto | effort-auto.
	Routing string
}

// Invocation records one provider call.
type Invocation struct {
	Provider        string           `json:"provider"`
	AccountID       string           `json:"account_id,omitempty"`
	Role            string           `json:"role"`
	Model           string           `json:"model,omitempty"`
	Effort          string           `json:"effort,omitempty"`
	SessionID       string           `json:"session_id,omitempty"`
	Resumed         bool             `json:"resumed"`
	Status          string           `json:"status"`
	Error           string           `json:"error,omitempty"`
	FailureCategory FailureCategory  `json:"failure_category,omitempty"`
	Result          *provider.Result `json:"result,omitempty"`
	// RanTests is set when the agent ran a command that looks like a test
	// run (see claimWarning).
	RanTests  bool                 `json:"ran_tests,omitempty"`
	Local     metrics.LocalMetrics `json:"local,omitempty"`
	Estimates metrics.Estimates    `json:"estimates"`
	Pack      contextpack.Metrics  `json:"pack"`
	// Duration is the wall time of the provider call.
	Duration time.Duration `json:"duration"`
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
	sentinels := []error{provider.ErrCrashed, provider.ErrAuth, provider.ErrUnavailable, provider.ErrNotInstalled, provider.ErrUnsupported, provider.ErrExecution}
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
	FailoverReason   string               `json:"failover_reason,omitempty"`
	FailureCategory  FailureCategory      `json:"failure_category,omitempty"`
	Account          string               `json:"account,omitempty"`
	AccountReason    string               `json:"account_reason,omitempty"`
	Route            *modelroute.Decision `json:"route,omitempty"`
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
	// Collaboration records how a second provider took part (nil when it
	// did not).
	Collaboration  *Collaboration       `json:"collaboration,omitempty"`
	Selection      retrieval.Selection  `json:"selection"`
	Prompt         string               `json:"prompt,omitempty"`
	Reported       provider.Usage       `json:"reported_usage"`
	Local          metrics.LocalMetrics `json:"local_measured,omitempty"`
	LocalCache     cache.Snapshot       `json:"local_cache,omitempty"`
	Estimated      metrics.Estimates    `json:"estimated"`
	Warnings       []string             `json:"warnings,omitempty"`
	WorkDir        string               `json:"work_dir"`
	WorktreeBranch string               `json:"worktree_branch,omitempty"`
	LogDir         string               `json:"log_dir,omitempty"`
	IndexStats     index.Stats          `json:"index_stats"`
	Duration       time.Duration        `json:"duration"`
	Timings        Timings              `json:"timings"`
}

// Timings splits a run's wall time into phases, so slow steps are visible.
// Index and provider detection run at the same time: ProvidersWait is only
// the time still spent waiting for detection after the index was ready.
type Timings struct {
	Index         time.Duration `json:"index"`
	ProvidersWait time.Duration `json:"providers_wait"`
	// Prepare covers context retrieval, routing and the prompt.
	Prepare time.Duration `json:"prepare"`
	// Agent is the total time of all provider calls (the task, failover,
	// fix attempts and review).
	Agent time.Duration `json:"agent"`
	// Other is the rest: verification commands, change inspection and
	// saving state.
	Other time.Duration `json:"other"`
}

// finish fills Agent and Other from the invocations and the total.
func (t *Timings) finish(total time.Duration, invs []Invocation) {
	t.Agent = 0
	for _, inv := range invs {
		t.Agent += inv.Duration
	}
	t.Other = total - t.Index - t.ProvidersWait - t.Prepare - t.Agent
	if t.Other < 0 {
		t.Other = 0
	}
}

// String renders every phase rounded to 0.1s, for example
// "index 100ms · providers 0s · prepare 100ms · agent 6.2s · other 300ms".
func (t Timings) String() string {
	r := func(d time.Duration) string { return d.Round(100 * time.Millisecond).String() }
	return fmt.Sprintf("index %s · providers %s · prepare %s · agent %s · other %s",
		r(t.Index), r(t.ProvidersWait), r(t.Prepare), r(t.Agent), r(t.Other))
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
	var tPrepare time.Time
	defer func() {
		rep.Duration = time.Since(start)
		if !tPrepare.IsZero() && rep.Timings.Prepare == 0 {
			// Returned before the agent ran (dry run, or an error while
			// preparing): the rest of the run was preparation.
			rep.Timings.Prepare = time.Since(tPrepare)
		}
		rep.Timings.finish(rep.Duration, rep.Invocations)
		if w := claimWarning(rep); w != "" {
			rep.Warnings = append(rep.Warnings, w)
		}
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
	if n, _ := session.Open(e.Root).PruneOlderThan(e.Cfg.Session.RetentionDays); n > 0 {
		e.Out.Info(fmt.Sprintf("removed %d sessions not used for %d days (session.retention_days)", n, e.Cfg.Session.RetentionDays))
	}
	e.recoverSessions()

	if opts.Account != "" {
		if e.Accounts == nil {
			return rep, fmt.Errorf("--account %s: accounts are disabled or unavailable", opts.Account)
		}
		a, err := e.Accounts.Get(opts.Account)
		if err != nil {
			return rep, err
		}
		if opts.Agent != "" && opts.Agent != a.Provider {
			return rep, fmt.Errorf("account %s belongs to %s, but --agent %s was requested", a.ID, a.Provider, opts.Agent)
		}
		opts.Agent = a.Provider
	}

	// Provider detection starts provider CLIs and waits for them, while the
	// index reads the project: neither depends on the other, so they run
	// at the same time.
	detectCtx, cancelDetect := context.WithCancel(ctx)
	defer cancelDetect()
	detected := make(chan []ProviderStatus, 1)
	go func(opts RunOptions) { detected <- e.DetectProvidersFor(detectCtx, true, opts) }(opts)

	e.Out.Stage("Index", "updating project index")
	tIndex := time.Now()
	idx, st, err := e.LoadIndex(ctx)
	rep.Timings.Index = time.Since(tIndex)
	if err != nil {
		cancelDetect() // the result is no longer needed
		<-detected
		return rep, err
	}
	rep.IndexStats = st
	e.Out.Info(fmt.Sprintf("%d files indexed (%d new, %d updated, %d removed, %d reused, %d excluded)", st.Total, st.Added, st.Updated, st.Removed, st.Reused, st.Excluded))
	if st.Reused > 0 || st.CacheHits > 0 {
		e.Out.Stage("Cache", fmt.Sprintf("reusing valid local artifacts (%d reused, %d cache hits)", st.Reused, st.CacheHits))
	}

	e.Out.Stage("Providers", "detecting native CLIs")
	tDetect := time.Now()
	statuses := <-detected
	rep.Timings.ProvidersWait = time.Since(tDetect)
	tPrepare = time.Now()
	if err := ctx.Err(); err != nil {
		rep.Status = StatusCanceled
		rep.FailureCategory = FailureCanceled
		return rep, err
	}

	// If an explicit --session is requested, resolve its owning provider before
	// provider routing so session affinity is enforced deterministically.
	sessionProvider := ""
	if opts.SessionID != "" {
		s, serr := session.Open(e.Root).Get(opts.SessionID)
		if serr != nil {
			return rep, serr
		}
		sessionProvider = s.Provider
	}

	e.Out.Stage("Context", "retrieving relevant context")
	q := e.query(opts.Task, e.Cfg.Context.BudgetTokens, e.Cfg.Context.MaxFiles, nil)
	sel := e.retrieve(idx, q)

	preClass := router.Classify(opts.Task, sel.CandidateFiles)
	avail := e.routerAvailability(statuses, preClass.Type)
	reqs := router.TaskRequirements{
		Permission:    opts.Permission,
		RequireResume: opts.SessionID != "",
	}
	if opts.EffortOverride != "" && opts.Agent == "" {
		// In automatic provider mode with an explicit --effort, prefer/require a
		// provider whose CLI documents --effort whenever at least one usable
		// provider supports it.
		for _, a := range avail {
			if a.Usable() && a.Capabilities != nil && a.Capabilities.Effort {
				reqs.RequireEffortFlag = true
				break
			}
		}
	}

	decision, err := router.Route(router.Input{
		Task:            opts.Task,
		Mode:            opts.Mode,
		Agent:           opts.Agent,
		SessionProvider: sessionProvider,
		CandidateFiles:  sel.CandidateFiles,
		Providers:       avail,
		Config:          e.Cfg,
		Requirements:    reqs,
	})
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
	if provider.IsBypass(decision.Permission) && !opts.ConfirmFull {
		return rep, fmt.Errorf("%w: permission policy %q (%s) lets the agent run any command without approval; re-run with --yes to confirm", ErrNeedsConfirmation, decision.Permission, config.PolicyLabel(decision.Permission))
	}
	if decision.BudgetTokens < q.BudgetTokens || decision.MaxFiles < q.MaxFiles {
		q = e.query(opts.Task, decision.BudgetTokens, decision.MaxFiles, nil)
		sel = e.retrieve(idx, q)
	}
	rep.Selection = sel
	if decision.ProviderReport != nil {
		e.Out.Stage("Provider Router", decision.ProviderReport.OneLine())
		for _, l := range decision.ProviderReport.Summary() {
			e.Out.Info("provider-router: " + l)
		}
	} else {
		e.Out.Stage("Route", fmt.Sprintf("selected %s (%s, %s)", decision.Primary, decision.Role, decision.Permission))
	}
	e.Out.Info(fmt.Sprintf("route: %s / %s complexity / %s risk → %s (%s, %s)", decision.Type, decision.Complexity, decision.Risk, decision.Primary, decision.Role, decision.Permission))
	for _, f := range sel.InjectionFindings {
		rep.warn(e, fmt.Sprintf("possible prompt injection in %s:%d (%q); content is fenced as untrusted data", f.Source, f.Line, f.Match))
	}

	sess, resumed, acct, err := e.resolveSession(opts, decision.Primary)
	if err != nil {
		return rep, err
	}
	rep.Session = sess.ID
	rep.Account = accountID(acct)
	if acct != nil {
		if resumed {
			rep.AccountReason = "session affinity"
		} else if _, why, serr := e.SelectAccount(opts, decision.Primary); serr == nil {
			rep.AccountReason = why
		}
		detail := acct.ID
		if acct.PlanLabel != "" {
			detail += " (" + acct.PlanLabel + ")"
		}
		if rep.AccountReason != "" {
			detail += " — " + rep.AccountReason
		}
		e.Out.Stage("Account", detail)
	}
	route, err := e.routeModel(ctx, opts, decision, decision.Primary, statuses, sess, resumed, acct, sel.CandidateFiles)
	if err != nil {
		return rep, err
	}
	rep.Route = route
	if keepsModel(sess, resumed, route) {
		sess.Model = route.Model
	}
	recordRouting(sess, decision, route)

	// A resumed session keeps working where it worked before: in its own
	// isolated worktree when it had one, rather than a fresh one whose
	// snapshot would miss the agent's edits.
	g := e.Git
	workDir := e.Root
	resumeDir := ""
	if resumed && sess.WorkDir != "" && filepath.Clean(sess.WorkDir) != filepath.Clean(e.Root) && !inArenaSandbox(sess.WorkDir) {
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
	var planAtt []contextpack.Attachment
	if decision.Collaborate && !opts.DryRun {
		rep.Collaboration = &Collaboration{Partner: decision.Partner}
		sr := supportRouting{opts: opts, statuses: statuses, class: decision.Classification, files: sel.CandidateFiles}
		if plan := e.partnerPlan(ctx, rep, decision, sel, idx, workDir, g, sr); plan != "" {
			rep.Collaboration.Planned = true
			planAtt = []contextpack.Attachment{{Label: "Implementation plan drafted by " + decision.Partner +
				" (check it against the code and deviate where the code says otherwise)", Content: plan}}
		}
		if ctx.Err() != nil {
			rep.Status = StatusCanceled
			return rep, ctx.Err()
		}
	}
	conventions, dynMemory := e.memorySectionsFor(opts.Task)
	pack := contextpack.Build(contextpack.Input{
		Task: opts.Task, Role: decision.Role, Constraints: baseConstraints(decision.Role),
		Selection: sel, ProjectSummary: e.projectSummary(idx), Conventions: conventions, Memory: dynMemory,
		Verification: verifyNames, PriorChunks: sess.SentChunks, PriorProjectMapHash: sess.ProjectMapHash,
		Dedup: e.Cfg.Optimization.Deduplication, Compress: e.Cfg.Optimization.Compression,
		Resumed:     resumed && e.Cfg.Optimization.SessionDedup,
		Attachments: append(e.sessionContext(sess, resumed, opts.Task, sel), planAtt...),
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

	rep.Timings.Prepare = time.Since(tPrepare)
	e.Out.Stage("Execute", fmt.Sprintf("%s (%s)", decision.Primary, decision.Role))
	attempted := map[string]bool{decision.Primary: true}
	inv := e.invoke(ctx, rep, invokeArgs{provider: decision.Primary, role: decision.Role, taskType: decision.Type, permission: decision.Permission,
		model: opts.ModelOverrides[decision.Primary], pack: pack, sel: sel, sess: sess, resumed: resumed,
		workDir: workDir, timeout: e.Cfg.Execution.Timeout.Duration, step: 1, acct: acct, acctSet: true, route: route,
		failOnDenial: true})
	rep.ProviderSession = sess.ProviderSessionID
	if inv.Result != nil {
		rep.Result = inv.Result.Text
		e.reportDenials(rep, &inv, decision.Primary, decision.Permission)
	}
	if inv.Status != "ok" {
		if ctx.Err() == nil {
			backup, failCat, failWhy := e.selectFailover(inv, opts, decision, avail, decision.Primary, resumed, attempted)
			if backup != "" {
				safeToFailover := true
				if decision.Role == contextpack.RoleImplement {
					if g == nil || snap == nil {
						safeToFailover = false
						rep.warn(e, fmt.Sprintf("skipping automatic failover to %s: cannot verify workspace is unmodified without a git snapshot", backup))
					} else if changed, cerr := g.ChangedSince(ctx, snap); cerr != nil {
						safeToFailover = false
						rep.warn(e, fmt.Sprintf("skipping automatic failover to %s: could not verify workspace cleanliness (%s)", backup, cerr))
					} else if len(changed) > 0 {
						safeToFailover = false
						rep.warn(e, fmt.Sprintf("skipping automatic failover to %s because %s already modified %d file(s)", backup, decision.Primary, len(changed)))
					}
				} else if g != nil && snap != nil {
					if changed, cerr := g.ChangedSince(ctx, snap); cerr == nil && len(changed) > 0 {
						safeToFailover = false
						rep.warn(e, fmt.Sprintf("skipping automatic failover to %s because %s unexpectedly modified %d file(s)", backup, decision.Primary, len(changed)))
					}
				}
				if safeToFailover {
					primaryName := decision.Primary
					attempted[backup] = true
					// Prepare the switch on a copy: the decision and the
					// report move to the backup only once its session and
					// model are settled, so a backup that cannot be set up
					// leaves the primary's failure (and its rate-limit or
					// crash hint) attributed to the primary.
					next := decision
					next.Reasons = append([]string(nil), decision.Reasons...)
					next.Primary = backup
					backupSess, backupResumed, backupAcct, serr := e.resolveSession(opts, backup)
					var backupRoute *modelroute.Decision
					if serr == nil {
						backupRoute, serr = e.routeModel(ctx, opts, next, backup, statuses, backupSess, backupResumed, backupAcct, sel.CandidateFiles)
					}
					if serr != nil {
						rep.warn(e, fmt.Sprintf("%s failed [%s] (%s); failover to %s not possible: %s", primaryName, failCat, inv.Error, backup, serr.Error()))
					} else {
						e.Out.Stage("Failover", fmt.Sprintf("%s failed (%s) — switching to %s", primaryName, failCat, backup))
						rep.warn(e, fmt.Sprintf("%s failed [%s] (%s); automatically failing over to %s", primaryName, failCat, inv.Error, backup))
						rep.FailoverFrom = primaryName
						rep.FailoverReason = failWhy
						if next.Collaborate && next.Partner == backup {
							// The partner now implements: there is no second
							// provider left to plan and review.
							next.Collaborate = false
							rep.warn(e, "collaboration ends: "+backup+" took over the implementation after "+primaryName+" failed")
						}
						if next.Review && next.Reviewer == backup {
							// The planned reviewer is now the author. The failed
							// provider is not usable, so the review runs in a fresh
							// read-only session of the same provider; say so.
							next.Reasons = append(next.Reasons, "after failover the reviewer is the same provider as the author (fresh read-only session)")
							rep.warn(e, fmt.Sprintf("review after failover uses %s, which also wrote the changes, in a fresh read-only session", backup))
						}
						decision = next
						rep.Decision = decision

						// The provider change is explicit and recorded on the
						// session that continues the run.
						backupSess.ProviderChanges = append(backupSess.ProviderChanges, session.ProviderChange{
							At: time.Now().UTC(), FromSession: sess.ID, ToSession: backupSess.ID, From: sess.Identity(), To: backupSess.Identity(),
							Reason: provider.Truncate("automatic failover: "+failWhy, 200)})
						recordRouting(backupSess, decision, backupRoute)
						sess, resumed, acct = backupSess, backupResumed, backupAcct
						rep.Route = backupRoute
						if keepsModel(sess, resumed, backupRoute) {
							sess.Model = backupRoute.Model
						}
						rep.Session = sess.ID
						rep.Account = accountID(acct)
						backupPack := contextpack.Build(contextpack.Input{
							Task: opts.Task, Role: decision.Role, Constraints: baseConstraints(decision.Role),
							Selection: sel, ProjectSummary: e.projectSummary(idx), Conventions: conventions, Memory: dynMemory,
							Verification: verifyNames, PriorChunks: sess.SentChunks, PriorProjectMapHash: sess.ProjectMapHash,
							Dedup: e.Cfg.Optimization.Deduplication, Compress: e.Cfg.Optimization.Compression,
							Resumed:     resumed && e.Cfg.Optimization.SessionDedup,
							Attachments: append(e.sessionContext(sess, resumed, opts.Task, sel), planAtt...),
						})
						e.Out.Stage("Execute", fmt.Sprintf("%s (%s, failover)", backup, decision.Role))
						inv = e.invoke(ctx, rep, invokeArgs{provider: backup, role: decision.Role, taskType: decision.Type, permission: decision.Permission,
							model: opts.ModelOverrides[backup], pack: backupPack, sel: sel, sess: sess, resumed: resumed,
							workDir: workDir, timeout: e.Cfg.Execution.Timeout.Duration, step: 2, acct: acct, acctSet: true, route: backupRoute,
							failOnDenial: true})
						rep.ProviderSession = sess.ProviderSessionID
						if inv.Result != nil {
							rep.Result = inv.Result.Text
							e.reportDenials(rep, &inv, backup, decision.Permission)
						}
					}
				}
			} else if failWhy != "" && isFailoverEligibleCategory(failCat) && e.Cfg.General.AutoFailover {
				e.Out.Info("failover skipped: " + failWhy)
			}
		}
		if inv.Status != "ok" {
			rep.Status = StatusProviderError
			rep.FailureCategory = inv.FailureCategory
			if ctx.Err() != nil {
				rep.Status = StatusCanceled
				rep.FailureCategory = FailureCanceled
			}
			if inv.FailureCategory == FailureRateLimitOrQuota || inv.FailureCategory == FailureTemporary {
				if hint := e.rateLimitHint(decision.Primary, acct); hint != "" {
					rep.warn(e, hint)
				}
			}
			if inv.FailureCategory == FailureCrash {
				rep.warn(e, crashHint(decision.Primary, avail, crashedProviders(rep.Invocations)...))
			}
			return rep, fmt.Errorf("%s: %w", decision.Primary, inv.Err())
		}
	}

	if decision.Role != contextpack.RoleImplement {
		// Answers are not stored as memory: they go stale as code changes.
		rep.Status = StatusSuccess
		return rep, nil
	}

	// Inspect changes. When git cannot say what changed (no snapshot, or
	// the comparison failed) the run is not reported as "no changes":
	// the agent may well have edited files, so everything is verified.
	changesKnown := false
	if g != nil && snap != nil {
		changed, err := g.ChangedSince(ctx, snap)
		if err != nil {
			rep.warn(e, "could not inspect changes: "+err.Error())
		} else {
			changesKnown = true
			e.recordChanges(rep, sess, changed)
		}
	}
	if g != nil && !changesKnown {
		rep.warn(e, "the files the agent changed are unknown; verifying the whole project")
	}
	if changesKnown && len(rep.ChangedFiles) == 0 {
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

	// Optional independent review of the final changes (of the whole
	// working tree when the changed files are unknown).
	if decision.Review && (len(rep.ChangedFiles) > 0 || (g != nil && !changesKnown)) {
		e.reviewRun(ctx, rep, decision, workDir, g, supportRouting{opts: opts, statuses: statuses, class: reviewClass(decision.Classification), files: len(rep.ChangedFiles)})
		if decision.Collaborate && rep.ReviewText != "" && ctx.Err() == nil {
			e.collaborativeFix(ctx, rep, idx, sess, decision, workDir, g, snap, opts)
		}
	}
	// The outcome is recorded once every fix (verification and review)
	// is done, so it describes the final state of the change.
	if e.Cfg.Analytics.Enabled && rep.Verification != nil && rep.Verification.Ran > 0 {
		_ = metrics.AppendOutcome(e.Root, metrics.Outcome{
			RunID:       rep.RunID,
			Provider:    decision.Primary,
			TaskType:    decision.Type,
			Passed:      rep.Verification.Passed(),
			ChecksRan:   rep.Verification.Ran,
			ChecksFail:  rep.Verification.Failed,
			FixAttempts: rep.FixAttempts,
			DurationMS:  time.Since(start).Milliseconds(),
		})
	}
	e.remember(opts.Task, rep)
	if rep.Status == StatusVerificationFailed {
		rep.FailureCategory = FailureVerification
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
// and summaries (placed in the dynamic task section). Instruction files with
// prompt-injection findings are marked untrusted: contextpack fences them as
// data and lists their findings in the security notice.
func (e *Engine) memorySectionsFor(task string) (conventions, dynamic []contextpack.MemoryItem) {
	if loadedRules := rules.Load(e.Root); len(loadedRules) > 0 {
		e.warnRuleFindings(loadedRules)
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

// resolveSession picks the session and account for this run: explicit
// --session (its own account), the interactive per-identity session map,
// --continue (latest compatible session of the same account), optional
// auto reuse, or a new session for the selected account. A session is never
// resumed by an account other than the one that created it.
func (e *Engine) resolveSession(opts RunOptions, providerName string) (*session.Session, bool, *account.Account, error) {
	st := session.Open(e.Root)
	fp := session.Fingerprint(e.Root, e.Remote)
	cfgModel := e.Cfg.ProviderConfig(providerName).Model
	wantModelFor := func(a *account.Account) string {
		if ov := opts.ModelOverrides[providerName]; ov != "" {
			return ov
		}
		if e.modelAutoFor(opts, providerName) {
			// The model is chosen per task: any model's conversation of
			// this identity may continue (it then keeps its model).
			return ""
		}
		if a != nil && a.Model != "" {
			return a.Model
		}
		return cfgModel
	}
	if opts.SessionID != "" {
		s, err := st.Get(opts.SessionID)
		if err != nil {
			return nil, false, nil, err
		}
		w, err := session.CheckCompatible(s, fp, e.Branch)
		if err != nil {
			return nil, false, nil, err
		}
		if w != "" {
			e.Out.Warn(w)
		}
		if s.Provider != providerName {
			return nil, false, nil, fmt.Errorf("session %s belongs to provider %s, but this run routes to %s (use --agent %s)", s.ID, s.Provider, providerName, s.Provider)
		}
		acct, err := e.accountForSession(s)
		if err != nil {
			return nil, false, nil, err
		}
		if opts.Account != "" && !account.SessionBelongs(s.AccountID, mustAccount(e, opts.Account)) {
			return nil, false, nil, session.CheckAccount(s, matcher(mustAccount(e, opts.Account)), "account "+opts.Account)
		}
		if err := e.checkResumable(s); err != nil {
			return nil, false, nil, err
		}
		if aw := session.CheckAffinity(s, wantModelFor(acct)); aw != "" && resumedNatively(s) {
			e.Out.Warn(aw)
		}
		if s.PendingTransfer() {
			e.Out.Info(fmt.Sprintf("continuing transferred session %s on %s (from %s session %s)", s.ID, s.Identity(), s.Transfer.FromProvider, s.Transfer.FromSession))
		}
		return s, resumedNatively(s), acct, nil
	}
	acct, reason, err := e.SelectAccount(opts, providerName)
	if err != nil {
		return nil, false, nil, err
	}
	if acct != nil && reason != "" && reason != "default account" && reason != "selected explicitly" && reason != "interactive selection" {
		e.Out.Info(fmt.Sprintf("using account %s (%s)", acct.ID, reason))
	}
	wantModel := wantModelFor(acct)
	if !opts.NewSession && opts.ProviderSessions != nil {
		if sid := opts.ProviderSessions[account.IdentityKey(providerName, accountID(acct))]; sid != "" {
			s, err := st.Get(sid)
			if err == nil && s.Provider == providerName && session.CheckAccount(s, matcher(acct), accountLabel(acct, providerName)) == nil {
				if w, cerr := session.CheckCompatible(s, fp, e.Branch); cerr == nil {
					if w != "" {
						e.Out.Warn(w)
					}
					if err := e.checkResumable(s); err != nil {
						return nil, false, nil, err
					}
					if aw := session.CheckAffinity(s, wantModel); aw != "" && resumedNatively(s) {
						e.Out.Warn(aw)
					} else {
						if resumedNatively(s) {
							e.Out.Info(fmt.Sprintf("resuming session %s (%s %s)", s.ID, account.IdentityKey(providerName, accountID(acct)), provider.Truncate(s.ProviderSessionID, 13)))
						}
						return s, resumedNatively(s), acct, nil
					}
				}
			}
		}
	}
	if opts.Continue || (e.Cfg.Session.AutoReuse && !opts.NewSession) {
		s, err := st.FindReusableForAccount(providerName, wantModel, fp, e.Branch, e.Cfg.Session.ReuseWindow.Duration, matcher(acct))
		if err != nil {
			return nil, false, nil, err
		}
		if s != nil {
			if aw := session.CheckAffinity(s, wantModel); aw != "" {
				e.Out.Warn(aw)
			}
			e.Out.Info(fmt.Sprintf("resuming session %s (%s %s)", s.ID, account.IdentityKey(providerName, accountID(acct)), provider.Truncate(s.ProviderSessionID, 13)))
			return s, true, acct, nil
		}
		if opts.Continue {
			e.Out.Warn("no compatible recent session to continue for " + accountLabel(acct, providerName) + "; starting a new one")
		}
	}
	s := session.New(providerName, e.Root, fp, e.Branch, e.Root)
	s.Model = wantModel
	s.AccountID = accountID(acct)
	return s, false, acct, nil
}

func mustAccount(e *Engine, id string) *account.Account {
	if e.Accounts == nil {
		return &account.Account{ID: id}
	}
	a, err := e.Accounts.Get(id)
	if err != nil {
		return &account.Account{ID: id}
	}
	return a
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

// recordChanges sets the run's changed files to changed (the full set
// since the run's snapshot), warns about each sensitive file not reported
// before, and records the files on the session. It runs after the first
// call and again after every fix, so edits made while fixing are checked
// and recorded too.
func (e *Engine) recordChanges(rep *RunReport, sess *session.Session, changed []string) {
	rep.ChangedFiles = changed
	seen := map[string]bool{}
	for _, c := range rep.SensitiveChanges {
		seen[c] = true
	}
	for _, c := range changed {
		if security.SensitiveChangePath(c) && !seen[c] {
			seen[c] = true
			rep.SensitiveChanges = append(rep.SensitiveChanges, c)
			rep.warn(e, "sensitive file changed: "+c)
		}
	}
	if sess == nil {
		return
	}
	sess.State.FilesTouched = mergeUnique(sess.State.FilesTouched, changed)
	_ = session.Open(e.Root).Save(sess)
}

// reportDenials warns about each action the provider denied because a
// headless run cannot ask for approval, and says how to allow it. A call
// that produced nothing because of a denial is a failure, not a success
// (the task was not done): invoke already recorded it as one when called
// with failOnDenial, so every record (session, metrics, model observation)
// sees the final status.
func (e *Engine) reportDenials(rep *RunReport, inv *Invocation, providerName, permission string) {
	denials := inv.Result.PermissionDenials
	if len(denials) == 0 {
		return
	}
	for _, d := range denials {
		rep.warn(e, "provider denied an action that needed approval: "+d)
	}
	if hint := approvalHint(providerName, permission); hint != "" {
		rep.warn(e, hint)
	}
}

// deniedWithoutResult reports whether a call that otherwise succeeded did
// nothing because an action it needed was denied. invoke records such a call
// as failed (session turn, metrics) with errDeniedWithoutResult.
func deniedWithoutResult(res *provider.Result) bool {
	return res != nil && len(res.PermissionDenials) > 0 && strings.TrimSpace(res.Text) == ""
}

func errDeniedWithoutResult(providerName string) error {
	return fmt.Errorf("%w: %s stopped without a result because an action it needed was denied (see the warnings above)", provider.ErrExecution, providerName)
}

// approvalHint says how to let providerName run what a headless run in
// this permission mode cannot approve ("" when nothing would help).
func approvalHint(providerName, permission string) string {
	if provider.IsBypass(permission) || permission == provider.PermReadOnly {
		return ""
	}
	auto := ""
	switch providerName {
	case "antigravity":
		if permission != provider.PermAuto {
			auto = "`/mode auto` (Shift+Tab) lets agy approve safe commands itself where agy's terminal sandbox is available " +
				"(personal accounts; on Windows agy 1.4.4+ and Windows 11 24H2 with the August 2026 update; without it agy falls back to asking); "
		}
		return "agy cannot ask for approval in a headless run, so it denies commands in `" + modeName(permission) + "` mode: " + auto +
			"`/mode bypass` runs agy like Antigravity's Turbo preset (--dangerously-skip-permissions: every command without asking, only your agy deny rules apply); " +
			"or allow specific commands for good under permissions.allow in ~/.gemini/antigravity-cli/settings.json " +
			"(on Windows a rule must match the whole command line: command(regex:Get-ChildItem( .*)?))"
	case "claude":
		if permission != provider.PermAuto {
			auto = "`/mode auto` (Shift+Tab) lets Claude Code approve safe actions itself; "
		}
		return "Claude Code cannot ask for approval in a headless run: " + auto +
			"`/mode bypass` allows everything except [permissions] claude_disallowed_tools; or pre-approve the tool with [permissions] claude_allowed_tools"
	}
	if permission != provider.PermAuto {
		auto = "`/mode auto` lets the CLI approve safe actions itself; "
	}
	return providerName + " cannot ask for approval in a headless run: " + auto + "`/mode bypass` skips its permission checks"
}

func modeName(permission string) string {
	if permission == provider.PermEdit || permission == "" {
		return "manual"
	}
	return permission
}

// primaryRoute is the model decision of the implementing call, reused by
// the calls that continue its conversation (fixes after verification or a
// review) so they keep its model and effort; nil when it was made for
// another provider.
func primaryRoute(rep *RunReport, providerName string) *modelroute.Decision {
	if rep.Route != nil && rep.Route.Provider == providerName {
		return rep.Route
	}
	return nil
}

// keepsModel reports whether route's model becomes the conversation's
// model: the first turn's automatic choice, or a later move up a tier.
func keepsModel(sess *session.Session, resumed bool, route *modelroute.Decision) bool {
	if route == nil || route.Model == "" {
		return false
	}
	return !resumed || (sess.Model != "" && route.ModelSource == "auto")
}

type invokeArgs struct {
	provider   string
	role       string
	taskType   string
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
	// acct is the account to run under when acctSet; otherwise it is
	// derived from the session (or the provider's selected account for a
	// fresh session).
	acct    *account.Account
	acctSet bool
	// failOnDenial records a call that produced no result because an
	// action it needed was denied as failed rather than ok.
	failOnDenial bool
	// route is the model/effort decision of this call (nil: the configured
	// model and no effort, as for review and plan calls).
	route *modelroute.Decision
}

// invoke runs one provider call, streams events, and persists session,
// metrics and logs.
func (e *Engine) invoke(ctx context.Context, rep *RunReport, a invokeArgs) Invocation {
	inv := Invocation{Provider: a.provider, Role: a.role, Resumed: a.resumed, Pack: a.pack.Metrics}
	if !a.acctSet {
		var err error
		if a.sess != nil && (a.sess.AccountID != "" || a.resumed) {
			a.acct, err = e.accountForSession(a.sess)
		} else {
			a.acct, _, err = e.SelectAccount(RunOptions{}, a.provider)
		}
		if err != nil {
			inv.Status, inv.Error, inv.err = "error", security.Redact(err.Error()), err
			inv.FailureCategory, _ = ClassifyFailure(inv, ctx.Err())
			rep.Invocations = append(rep.Invocations, inv)
			return inv
		}
	}
	inv.AccountID = accountID(a.acct)
	if a.sess != nil && a.sess.AccountID == "" && a.acct != nil && !a.resumed {
		a.sess.AccountID = a.acct.ID
	}
	if a.sess != nil && a.resumed && !account.SessionBelongs(a.sess.AccountID, a.acct) {
		err := session.CheckAccount(a.sess, matcher(a.acct), accountLabel(a.acct, a.provider))
		inv.Status, inv.Error, inv.err = "error", err.Error(), err
		inv.FailureCategory, _ = ClassifyFailure(inv, ctx.Err())
		rep.Invocations = append(rep.Invocations, inv)
		return inv
	}
	p, err := e.providerFor(a.provider, a.acct)
	if err != nil {
		inv.Status, inv.Error, inv.err = "error", security.Redact(err.Error()), err
		inv.FailureCategory, _ = ClassifyFailure(inv, ctx.Err())
		rep.Invocations = append(rep.Invocations, inv)
		return inv
	}
	pc := e.Cfg.ProviderConfig(a.provider)
	model := pc.Model
	if a.acct != nil && a.acct.Model != "" {
		model = a.acct.Model
	}
	if a.model != "" {
		model = a.model
	}
	effort := ""
	if a.route != nil {
		model, effort = a.route.Model, a.route.Effort
	}
	inv.Model, inv.Effort = model, effort
	req := provider.TaskRequest{
		Prompt: a.pack.Prompt, WorkDir: a.workDir, Model: model, Effort: effort, Permission: a.permission,
		Timeout: a.timeout, KillGrace: e.Cfg.Execution.KillGrace.Duration, ExtraArgs: pc.ExtraArgs,
		AllowedTools: e.Cfg.Permissions.ClaudeAllowedTools, DisallowedTools: e.Cfg.Permissions.ClaudeDisallowedTools,
	}
	e.allowPersonalTools(a.provider, a.acct, a.workDir, &req)
	e.useBrowser(ctx, p, a.provider, &req)
	e.inheritPersonal(ctx, p, a.provider, a.acct, a.workDir, &req)
	if a.resumed {
		req.SessionID = a.sess.ProviderSessionID
	}
	if rep.LogDir != "" {
		_ = fsutil.AtomicWrite(filepath.Join(rep.LogDir, fmt.Sprintf("prompt-%d-%s.md", a.step, a.role)), []byte(a.pack.Prompt), 0o600)
	}
	start := time.Now()
	var res *provider.Result
	observedModel := model
	sessStore := session.Open(e.Root)
	wasPersisted := a.sess != nil && (a.sess.ProviderSessionID != "" || a.sess.PendingTransfer())
	if a.sess != nil {
		sessStore.BeginExecution(a.sess, rep.RunID, a.role)
	}
	if ir, ok := e.Out.(InvocationReporter); ok {
		ir.Invocation(InvocationInfo{Provider: a.provider, Account: accountID(a.acct), Model: model, Effort: effort, Role: a.role})
	}
	ch, err := p.Execute(ctx, req)
	if err == nil {
		res, err = provider.Collect(ch, func(ev provider.Event) {
			if ev.Type == provider.EventInit && ev.Model != "" && observedModel == "" {
				observedModel = ev.Model
			}
			if ev.Type == provider.EventRateLimit && ev.RateLimit != nil && e.Quota != nil {
				if qerr := e.Quota.RecordRateLimit(a.provider, accountID(a.acct), *ev.RateLimit); qerr != nil {
					e.Out.Warn("could not record quota: " + qerr.Error())
				}
			}
			if ev.Type == provider.EventToolUse && looksLikeTestRun(ev.Tool, ev.Detail) {
				inv.RanTests = true
			}
			e.Out.AgentEvent(a.provider, ev)
		})
	}
	inv.Result = res
	inv.Duration = time.Since(start)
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

	// A call that did nothing because an action it needed was denied is a
	// failure: decide that here, before the session, the metrics and the
	// model observation record the outcome.
	deniedOnly := err == nil && a.failOnDenial && deniedWithoutResult(res)
	if deniedOnly {
		err = errDeniedWithoutResult(a.provider)
	}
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
	if deniedOnly {
		inv.FailureCategory = FailureTaskExecution
	} else if status != "ok" {
		inv.FailureCategory, _ = ClassifyFailure(inv, ctx.Err())
		if inv.FailureCategory == FailureAuth {
			// A remembered sign-in is no longer trusted.
			e.auth.forget(a.provider, a.acct)
		}
	}
	if a.sess != nil {
		session.FinishExecution(a.sess, status)
		if status == "error" && a.resumed && !deniedOnly {
			detail := inv.Error
			if res != nil {
				detail += " " + res.StderrTail + " " + res.Text
			}
			e.markNativeMissing(a.sess, detail)
		}
	}
	if e.Models != nil && (status == "ok" || (status == "error" && res != nil)) {
		// A local execution observation: the CLI accepted and ran this
		// model for this identity (or failed with it). A denied action is
		// not a failure of the model: the CLI ran it.
		e.Models.Registry().Observe(account.IdentityKey(a.provider, accountID(a.acct)), a.provider, observedModel, status == "ok" || deniedOnly)
	}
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
	// failed first call does not leave an unusable session behind. A
	// session that was already stored records how its execution ended.
	if a.sess.ProviderSessionID == "" && wasPersisted {
		if err := sessStore.Save(a.sess); err != nil {
			e.Out.Warn("could not save session: " + err.Error())
		}
	}
	if a.sess.ProviderSessionID != "" {
		if status == "ok" {
			if a.sess.Transfer != nil && !a.sess.Transfer.Delivered {
				a.sess.Transfer.Delivered = true
			}
			if a.sess.Status == session.StatusNativeMissing {
				a.sess.Status = session.StatusActive
			}
		}
		a.sess.ContextVersion++
		if status == "ok" {
			// Only a call that completed is known to have delivered its
			// context. After a failure (rate limit, timeout, crash,
			// cancel) the provider may never have received the prompt,
			// so the next turn must not treat those chunks as already
			// sent.
			a.sess.MergeSent(a.pack.SentChunks)
			if a.pack.ProjectMapHash != "" {
				a.sess.ProjectMapHash = a.pack.ProjectMapHash
			}
			if a.pack.PrefixHash != "" {
				a.sess.PrefixHash = a.pack.PrefixHash
			}
		}
		if observedModel != "" && a.sess.Model == "" {
			a.sess.Model = observedModel
		}
		if effort != "" {
			a.sess.Effort = effort
		}
		if a.sess.State.Task == "" {
			a.sess.State.Task = provider.Truncate(rep.Task, 500)
		}
		if res != nil {
			a.sess.State.LastResult = provider.Truncate(security.Redact(res.Text), 1000)
		}
		a.sess.WorkDir = a.workDir
		a.sess.AddTurn(session.Turn{At: time.Now().UTC(), RunID: rep.RunID, Role: a.role, Task: rep.Task, Status: status, Model: model, Effort: effort})
		if err := sessStore.Save(a.sess); err != nil {
			e.Out.Warn("could not save session: " + err.Error())
		}
		_, _ = sessStore.Prune(e.Cfg.Session.MaxSessions)
	}
	if e.Cfg.Analytics.Enabled {
		r := metrics.Record{
			RunID: rep.RunID, SessionID: a.sess.ID, Provider: a.provider, AccountID: accountID(a.acct),
			Model: observedModel, Effort: effort, Role: a.role, TaskType: a.taskType, Status: status,
			ErrorCategory: string(inv.FailureCategory), Resumed: a.resumed, DurationMS: time.Since(start).Milliseconds(),
			Local: local, Estimated: inv.Estimates, FilesSelected: countMode(a.sel, false),
			FilesReferenced: a.pack.Metrics.FilesReferenced, ChunksDeduped: a.pack.Metrics.ChunksDeduped,
		}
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
