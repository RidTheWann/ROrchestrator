package orchestrator

import (
	"context"
	"errors"
	"fmt"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/router"
	"github.com/RidTheWann/ROrchestrator/internal/session"
	"github.com/RidTheWann/ROrchestrator/internal/store"
)

// ReviewOptions configure `rorch review`.
type ReviewOptions struct {
	Agent     string
	CrossMode bool   // pick a provider different from the last implementer
	Base      string // diff base (default HEAD)
	Paths     []string
}

// Review reviews current project changes read-only.
func (e *Engine) Review(ctx context.Context, opts ReviewOptions) (*RunReport, error) {
	start := time.Now()
	rep := &RunReport{RunID: store.NewID("run"), Task: "review current changes", WorkDir: e.Root}
	defer func() { rep.Duration = time.Since(start) }()
	if e.Git == nil {
		return rep, errors.New("review requires a git repository")
	}
	statuses := e.DetectProviders(ctx, true)
	if err := ctx.Err(); err != nil {
		rep.Status = StatusCanceled
		rep.FailureCategory = FailureCanceled
		return rep, err
	}
	avail := e.routerAvailability(statuses, router.TypeReview)
	last := ""
	if opts.CrossMode {
		last = e.lastImplementer()
	}
	revDec, err := router.SelectReviewer(router.ReviewerInput{
		Primary:                   last,
		Explicit:                  opts.Agent,
		RequireDifferent:          opts.CrossMode,
		AllowSameProviderFallback: !opts.CrossMode,
		Providers:                 avail,
		Config:                    e.Cfg,
	})
	if err != nil {
		return rep, err
	}
	reviewer := revDec.Reviewer
	if opts.CrossMode && last != "" {
		e.Out.Info(fmt.Sprintf("last changes were made with %s; reviewing with %s", last, reviewer))
	}
	rep.Decision = router.Decision{
		Classification: router.Classification{Type: router.TypeReview, Complexity: router.Medium, Risk: router.Low, Profile: router.ProfileNormal},
		Role:           "review",
		Permission:     "read-only",
		Primary:        reviewer,
		Review:         true,
		Reviewer:       reviewer,
		BudgetTokens:   e.Cfg.Context.BudgetTokens,
		Reasons:        []string{revDec.Reason},
		ProviderReport: revDec.Report,
	}
	rep.LogDir = e.RunLogDir(rep.RunID)
	if revDec.Report != nil {
		e.Out.Stage("Provider Router", revDec.Report.OneLine())
	}
	e.Out.Stage("Review", "read-only review by "+reviewer)
	text, err := e.review(ctx, rep, reviewer, "Review the current uncommitted changes in this repository for bugs, security problems, missing tests and maintainability issues.",
		opts.Paths, opts.Base, e.Root, e.Git, e.Cfg.Context.BudgetTokens,
		supportRouting{opts: RunOptions{Task: rep.Task}, statuses: statuses, class: rep.Decision.Classification, files: len(opts.Paths)})
	rep.ReviewProvider = reviewer
	if err != nil {
		rep.Status = StatusProviderError
		return rep, err
	}
	rep.ReviewText, rep.Result, rep.Status = text, text, StatusSuccess
	return rep, nil
}

// lastImplementer returns the provider of the most recent implementing turn.
func (e *Engine) lastImplementer() string {
	all, err := session.Open(e.Root).List()
	if err != nil {
		return ""
	}
	for _, s := range all {
		for i := len(s.Turns) - 1; i >= 0; i-- {
			if s.Turns[i].Role == "implement" || s.Turns[i].Role == "fix" {
				return s.Provider
			}
		}
	}
	return ""
}

func (e *Engine) fingerprint() string { return session.Fingerprint(e.Root, e.Remote) }

func newSession(providerName, root, fp, branch, workDir string) *session.Session {
	return session.New(providerName, root, fp, branch, workDir)
}
