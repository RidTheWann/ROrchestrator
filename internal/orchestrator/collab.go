package orchestrator

import (
	"context"
	"fmt"
	"regexp"
	"strings"

	"github.com/RidTheWann/ROrchestrator/internal/contextpack"
	"github.com/RidTheWann/ROrchestrator/internal/gitx"
	"github.com/RidTheWann/ROrchestrator/internal/index"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/retrieval"
	"github.com/RidTheWann/ROrchestrator/internal/router"
	"github.com/RidTheWann/ROrchestrator/internal/session"
)

// Collaboration: when the router pairs two providers on a change
// (router.collaboration), the partner drafts a plan before the primary
// implements it, reviews the result, and the primary fixes what the review
// found, once.

// Collaboration is how a second provider took part in a run.
type Collaboration struct {
	Partner string `json:"partner"`
	// Planned is set when the partner's plan was given to the primary.
	Planned bool `json:"planned"`
	// Verdict is the partner review's verdict: approve | changes | "" (none
	// given, or no review ran).
	Verdict string `json:"verdict,omitempty"`
	// Fixed is set when the primary addressed the review.
	Fixed bool `json:"fixed,omitempty"`
}

// Line is a one-line account of the collaboration for summaries.
func (c *Collaboration) Line(primary string) string {
	if c == nil {
		return ""
	}
	var parts []string
	if c.Planned {
		parts = append(parts, c.Partner+" planned")
	}
	parts = append(parts, primary+" implemented")
	switch c.Verdict {
	case "approve":
		parts = append(parts, c.Partner+" reviewed: approved")
	case "changes":
		parts = append(parts, c.Partner+" reviewed: changes requested")
	}
	if c.Fixed {
		parts = append(parts, primary+" fixed them")
	}
	return strings.Join(parts, " → ")
}

// verdictInstruction ends a collaboration review with a verdict line.
const verdictInstruction = "End your review with exactly one line: `VERDICT: APPROVE` when nothing needs to change, or `VERDICT: CHANGES` when something must be fixed before this is done."

var verdictRe = regexp.MustCompile(`(?im)^[\s>*_` + "`" + `]*verdict\s*:\s*\**\s*(approve|approved|changes|changes requested|request changes)\b`)

// reviewVerdict returns the verdict of a review: "approve", "changes", or
// "" when the review gave none (then nothing is fixed: a guess could spend
// a provider call on findings that do not exist).
func reviewVerdict(text string) string {
	m := verdictRe.FindAllStringSubmatch(text, -1)
	if len(m) == 0 {
		return ""
	}
	if strings.HasPrefix(strings.ToLower(m[len(m)-1][1]), "approve") {
		return "approve"
	}
	return "changes"
}

// partnerPlan asks the partner, read-only and in a fresh session, for a
// short implementation plan. It returns "" (with a warning) when none came.
func (e *Engine) partnerPlan(ctx context.Context, rep *RunReport, d router.Decision, sel retrieval.Selection, idx *index.Index, workDir string, g *gitx.Git, sr supportRouting) string {
	e.Out.Stage("Collaborate", d.Partner+" drafts a plan for "+d.Primary)
	task := "Another agent (" + d.Primary + ") will implement the task below. Write a short implementation plan for it: " +
		"the files to change, the steps in order, and the risks and edge cases to handle. " +
		"Do not modify files and do not write the full code. You run read-only: shell commands are denied, " +
		"so do not run any; read and search files with your file tools and the context given here.\nTask: " + rep.Task
	pack := contextpack.Build(contextpack.Input{Task: task, Role: contextpack.RoleAnswer, Constraints: baseConstraints(contextpack.RoleAnswer),
		Selection: sel, ProjectSummary: e.projectSummary(idx), Dedup: e.Cfg.Optimization.Deduplication, Compress: e.Cfg.Optimization.Compression})
	var snap *gitx.Snapshot
	if g != nil {
		snap, _ = g.TakeSnapshot(ctx)
	}
	sess := newSession(d.Partner, e.Root, e.fingerprint(), e.Branch, workDir)
	inv := e.invoke(ctx, rep, e.routeSupport(ctx, sr, d.Partner).apply(invokeArgs{provider: d.Partner, role: contextpack.RoleAnswer, permission: provider.PermReadOnly,
		pack: pack, sel: sel, sess: sess, workDir: workDir, timeout: e.Cfg.Execution.ReviewTimeout.Duration, step: 0}))
	if snap != nil {
		if ch, err := g.ChangedSince(ctx, snap); err == nil && len(ch) > 0 {
			rep.warn(e, "the planning partner modified files despite read-only mode: "+strings.Join(ch, ", "))
		}
	}
	if inv.Status != "ok" || inv.Result == nil || strings.TrimSpace(inv.Result.Text) == "" {
		if ctx.Err() == nil {
			why := inv.Error
			if inv.Result != nil && len(inv.Result.PermissionDenials) > 0 {
				why = "read-only mode denied " + inv.Result.PermissionDenials[0]
			}
			if why == "" {
				why = "no plan returned"
			}
			rep.warn(e, fmt.Sprintf("collaboration: %s could not draft a plan (%s); %s works without one", d.Partner, why, d.Primary))
		}
		return ""
	}
	return strings.TrimSpace(inv.Result.Text)
}

// collaborativeFix gives the partner's review back to the primary, which
// addresses it once in its own session; the change is then verified again.
func (e *Engine) collaborativeFix(ctx context.Context, rep *RunReport, idx *index.Index, sess *session.Session,
	d router.Decision, workDir string, g *gitx.Git, snap *gitx.Snapshot, opts RunOptions) {
	if rep.Collaboration == nil {
		rep.Collaboration = &Collaboration{Partner: d.Partner}
	}
	rep.Collaboration.Verdict = reviewVerdict(rep.ReviewText)
	if rep.Collaboration.Verdict != "changes" {
		if rep.Collaboration.Verdict == "" {
			e.Out.Info("collaboration: the review gave no verdict, so nothing is changed after it")
		}
		return
	}
	e.Out.Stage("Collaborate", fmt.Sprintf("%s addresses %s's review", d.Primary, d.Partner))
	if _, err := idx.Update(ctx, index.Options{MaxFileBytes: e.Cfg.Context.MaxIndexFileBytes, Exclude: e.Cfg.Context.Exclude, Cache: e.Cache}); err != nil {
		e.Out.Warn("index refresh failed: " + err.Error())
	}
	task := "Another agent (" + d.Partner + ") reviewed the changes you made for the task below. " +
		"Fix the findings that are correct. Leave the code as it is where a finding is wrong, and say why.\nOriginal task: " + rep.Task
	sel := e.retrieve(idx, e.query(task, d.BudgetTokens/2, 6, rep.ChangedFiles))
	pack := contextpack.Build(contextpack.Input{
		Task: task, Role: contextpack.RoleFix, Selection: sel,
		Attachments: []contextpack.Attachment{{Label: "Review by " + d.Partner, Content: rep.ReviewText}},
		PriorChunks: sess.SentChunks, PriorProjectMapHash: sess.ProjectMapHash,
		Dedup: e.Cfg.Optimization.Deduplication, Compress: e.Cfg.Optimization.Compression,
		Resumed: sess.ProviderSessionID != "" && e.Cfg.Optimization.SessionDedup,
	})
	inv := e.invoke(ctx, rep, invokeArgs{provider: d.Primary, role: contextpack.RoleFix, permission: d.Permission,
		pack: pack, sel: sel, sess: sess, resumed: sess.ProviderSessionID != "", workDir: workDir,
		timeout: e.Cfg.Execution.Timeout.Duration, step: len(rep.Invocations) + 1, route: primaryRoute(rep, d.Primary)})
	if inv.Status != "ok" {
		if ctx.Err() == nil {
			rep.warn(e, "collaboration: fixing the review findings failed: "+inv.Error)
		}
		return
	}
	rep.Collaboration.Fixed = true
	if inv.Result != nil {
		rep.Result = inv.Result.Text
	}
	if g != nil && snap != nil {
		if ch, err := g.ChangedSince(ctx, snap); err == nil {
			rep.ChangedFiles = ch
		}
	}
	if e.Cfg.Quality.Enabled && !opts.NoVerify && ctx.Err() == nil {
		e.verifyAndFix(ctx, rep, idx, sess, d, workDir, g, snap)
	}
}
