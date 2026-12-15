package orchestrator

import (
	"context"
	"errors"
	"fmt"
	"strings"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/contextpack"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/retrieval"
	"github.com/RidTheWann/ROrchestrator/internal/router"
	"github.com/RidTheWann/ROrchestrator/internal/session"
	"github.com/RidTheWann/ROrchestrator/internal/store"
)

// PlanOptions configure a read-only architectural planning pass with optional
// cross-provider critique before any files are modified.
type PlanOptions struct {
	Task           string
	Agent          string
	Critique       bool // have a second signed-in provider critique the plan read-only
	ModelOverrides map[string]string
}

// PlanReport holds the generated implementation plan and optional independent critique.
type PlanReport struct {
	RunID          string              `json:"run_id"`
	Task           string              `json:"task"`
	Planner        string              `json:"planner"`
	Plan           string              `json:"plan"`
	Critic         string              `json:"critic,omitempty"`
	Critique       string              `json:"critique,omitempty"`
	CombinedPrompt string              `json:"combined_prompt"`
	Selection      retrieval.Selection `json:"selection"`
	Reported       provider.Usage      `json:"reported_usage"`
	Warnings       []string            `json:"warnings,omitempty"`
	Duration       time.Duration       `json:"duration"`
}

// Plan creates a structured, read-only implementation plan and optionally asks
// a second provider to critique it for blind spots before any code is edited.
func (e *Engine) Plan(ctx context.Context, opts PlanOptions) (*PlanReport, error) {
	start := time.Now()
	rep := &PlanReport{RunID: store.NewID("plan"), Task: opts.Task}
	defer func() { rep.Duration = time.Since(start) }()

	if strings.TrimSpace(opts.Task) == "" {
		return rep, errors.New("task description is empty")
	}

	e.Out.Stage("Index", "updating project index")
	idx, _, err := e.LoadIndex(ctx)
	if err != nil {
		return rep, err
	}

	e.Out.Stage("Providers", "detecting native CLIs")
	statuses := e.DetectProviders(ctx, true)
	if err := ctx.Err(); err != nil {
		return rep, err
	}
	avail := e.routerAvailability(statuses, router.TypeArchitecture)

	e.Out.Stage("Context", "retrieving relevant context")
	q := e.query(opts.Task, e.Cfg.Context.BudgetTokens, e.Cfg.Context.MaxFiles, nil)
	sel := e.retrieve(idx, q)
	rep.Selection = sel

	decision, err := router.Route(router.Input{
		Task:           opts.Task,
		Agent:          opts.Agent,
		CandidateFiles: sel.CandidateFiles,
		Providers:      avail,
		Config:         e.Cfg,
		Requirements:   router.TaskRequirements{Permission: provider.PermReadOnly},
	})
	if err != nil {
		return rep, err
	}
	planner := decision.Primary
	rep.Planner = planner
	if decision.ProviderReport != nil {
		e.Out.Stage("Provider Router", decision.ProviderReport.OneLine())
	}

	conventions, dynMemory := e.memorySectionsFor(opts.Task)
	summary := e.projectSummary(idx)

	planTask := fmt.Sprintf(
		"Create a concrete, concise implementation plan for this task WITHOUT modifying any files:\n\n%s\n\n"+
			"Include:\n1. Files to modify or create (exact paths)\n2. Step-by-step technical approach\n3. Edge cases, failure modes, and security considerations\n4. Exact verification commands / tests to run",
		opts.Task,
	)

	planPack := contextpack.Build(contextpack.Input{
		Task:           planTask,
		Role:           contextpack.RoleAnswer,
		Constraints:    baseConstraints(contextpack.RoleAnswer),
		Selection:      sel,
		ProjectSummary: summary,
		Conventions:    conventions,
		Memory:         dynMemory,
		Dedup:          e.Cfg.Optimization.Deduplication,
		Compress:       e.Cfg.Optimization.Compression,
	})

	runRep := &RunReport{RunID: rep.RunID, Task: opts.Task, WorkDir: e.Root, LogDir: e.RunLogDir(rep.RunID)}
	sess := session.New(planner, e.Root, e.fingerprint(), e.Branch, e.Root)
	e.Out.Stage("Plan", fmt.Sprintf("drafting read-only plan with %s", planner))
	planRouting := supportRouting{opts: RunOptions{Task: opts.Task, ModelOverrides: opts.ModelOverrides}, statuses: statuses,
		class: decision.Classification, files: sel.CandidateFiles}
	inv := e.invoke(ctx, runRep, e.routeSupport(ctx, planRouting, planner).apply(invokeArgs{
		provider:   planner,
		role:       contextpack.RoleAnswer,
		taskType:   router.TypeArchitecture,
		permission: provider.PermReadOnly,
		model:      opts.ModelOverrides[planner],
		pack:       planPack,
		sel:        sel,
		sess:       sess,
		workDir:    e.Root,
		timeout:    e.Cfg.Execution.ReviewTimeout.Duration,
		step:       1,
	}))
	if inv.Status != "ok" {
		return rep, fmt.Errorf("%s plan failed: %w", planner, inv.Err())
	}
	if inv.Result != nil {
		rep.Plan = strings.TrimSpace(inv.Result.Text)
	}

	// Optional second-provider critique of the plan.
	if opts.Critique {
		critDec, critErr := router.SelectReviewer(router.ReviewerInput{
			Primary:                   planner,
			RequireDifferent:          true,
			AllowSameProviderFallback: false,
			Providers:                 avail,
			Config:                    e.Cfg,
		})
		if critErr != nil {
			w := fmt.Sprintf("cross-provider plan critique skipped: %s", critErr)
			rep.Warnings = append(rep.Warnings, w)
			e.Out.Warn(w)
		} else {
			critic := critDec.Reviewer
			rep.Critic = critic
			critTask := fmt.Sprintf(
				"Critique the proposed implementation plan below for task %q WITHOUT modifying any files. "+
					"Identify bugs, missing edge cases, race conditions, security risks, or simpler alternatives. "+
					"Be concise and actionable.",
				opts.Task,
			)
			critPack := contextpack.Build(contextpack.Input{
				Task:           critTask,
				Role:           contextpack.RoleReview,
				Constraints:    baseConstraints(contextpack.RoleReview),
				Selection:      sel,
				ProjectSummary: summary,
				Conventions:    conventions,
				Attachments:    []contextpack.Attachment{{Label: "Proposed plan by " + planner, Content: rep.Plan}},
				Dedup:          e.Cfg.Optimization.Deduplication,
				Compress:       e.Cfg.Optimization.Compression,
			})
			criticSess := session.New(critic, e.Root, e.fingerprint(), e.Branch, e.Root)
			e.Out.Stage("Critique", fmt.Sprintf("reviewing plan with %s (read-only)", critic))
			critRouting := planRouting
			critRouting.class = reviewClass(decision.Classification)
			cinv := e.invoke(ctx, runRep, e.routeSupport(ctx, critRouting, critic).apply(invokeArgs{
				provider:   critic,
				role:       contextpack.RoleReview,
				permission: provider.PermReadOnly,
				model:      opts.ModelOverrides[critic],
				pack:       critPack,
				sel:        sel,
				sess:       criticSess,
				workDir:    e.Root,
				timeout:    e.Cfg.Execution.ReviewTimeout.Duration,
				step:       2,
			}))
			if cinv.Status == "ok" && cinv.Result != nil {
				rep.Critique = strings.TrimSpace(cinv.Result.Text)
			} else if cinv.Status != "ok" {
				w := fmt.Sprintf("plan critique by %s failed: %s", critic, cinv.Error)
				rep.Warnings = append(rep.Warnings, w)
				e.Out.Warn(w)
			}
		}
	}

	rep.Reported = runRep.Reported
	rep.CombinedPrompt = buildApprovedPlanPrompt(opts.Task, rep.Plan, rep.Critique)
	return rep, nil
}

func buildApprovedPlanPrompt(task, plan, critique string) string {
	var b strings.Builder
	b.WriteString(task)
	if plan != "" {
		b.WriteString("\n\nApproved implementation plan:\n")
		b.WriteString(plan)
	}
	if critique != "" {
		b.WriteString("\n\nAddress these independent critique points while implementing:\n")
		b.WriteString(critique)
	}
	return b.String()
}
