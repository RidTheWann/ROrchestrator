package orchestrator

import (
	"context"
	"errors"
	"fmt"
	"sort"
	"strings"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/account"
	"github.com/RidTheWann/ROrchestrator/internal/checkpoint"
	"github.com/RidTheWann/ROrchestrator/internal/contextpack"
	"github.com/RidTheWann/ROrchestrator/internal/modelroute"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/quality"
	"github.com/RidTheWann/ROrchestrator/internal/retrieval"
	"github.com/RidTheWann/ROrchestrator/internal/router"
	"github.com/RidTheWann/ROrchestrator/internal/session"
)

// interruptedAfter is how long an execution on another machine is trusted
// to still be running.
func (e *Engine) interruptedAfter() time.Duration {
	return e.Cfg.Session.InterruptedAfterOr(e.Cfg.Execution.Timeout.Duration)
}

// recoverSessions marks executions that never finished as interrupted and
// reports them once.
func (e *Engine) recoverSessions() {
	for _, s := range session.Open(e.Root).RecoverInterrupted(e.interruptedAfter()) {
		msg := fmt.Sprintf("session %s: the execution started %s never finished (interrupted)", s.ID, s.LastExecution.StartedAt.Local().Format("Jan 02 15:04"))
		if s.LastCheckpoint != "" {
			msg += "; checkpoint " + s.LastCheckpoint + " is available"
		}
		e.Out.Warn(msg)
	}
}

// checkResumable refuses sessions in use by another live process and
// explains interrupted ones. It prepares sessions whose native session is
// gone so they continue through a context package.
func (e *Engine) checkResumable(s *session.Session) error {
	if s.RunningElsewhere(e.interruptedAfter()) {
		return fmt.Errorf("session %s is running in another ROrchestrator process (started %s); wait for it to finish",
			s.ID, s.LastExecution.StartedAt.Local().Format("15:04:05"))
	}
	switch s.Status {
	case session.StatusInterrupted:
		msg := fmt.Sprintf("session %s: its last execution was interrupted; review the workspace before continuing", s.ID)
		if s.LastCheckpoint != "" {
			msg += " (checkpoint " + s.LastCheckpoint + " was taken before it)"
		}
		e.Out.Warn(msg)
	case session.StatusNativeMissing:
		e.Out.Warn(fmt.Sprintf("session %s: the %s CLI no longer has its native conversation; continuing in a new native session with a session context package", s.ID, s.Provider))
		s.ProviderSessionID = ""
		s.SentChunks, s.ProjectMapHash, s.PrefixHash = map[string]string{}, "", ""
	}
	return nil
}

// resumedNatively reports whether s continues an existing native session.
func resumedNatively(s *session.Session) bool {
	return s != nil && s.ProviderSessionID != ""
}

// needsSessionContext reports whether a new native session must receive
// the Layer 2 session context package.
func needsSessionContext(s *session.Session, resumed bool) bool {
	return s != nil && !resumed && (s.PendingTransfer() || s.Status == session.StatusNativeMissing)
}

// sessionContext returns the Layer 2 session context package as a
// contextpack attachment, or nil when none is needed.
func (e *Engine) sessionContext(s *session.Session, resumed bool, task string, sel retrieval.Selection) []contextpack.Attachment {
	if !needsSessionContext(s, resumed) {
		return nil
	}
	var files []string
	for _, f := range sel.Files {
		files = append(files, f.Path)
	}
	b := session.BuildBrief(s, session.BriefOptions{Task: task, BudgetTokens: e.Cfg.Session.TransferBudgetTokens, IncludedFiles: files})
	detail := fmt.Sprintf("%d items, ~%d tokens", b.Items, b.Tokens)
	if b.Dropped > 0 {
		detail += fmt.Sprintf(", %d omitted for budget", b.Dropped)
	}
	e.Out.Stage("Session", "sending session context package ("+detail+")")
	return []contextpack.Attachment{{Label: "Session context from ROrchestrator (continuing earlier work)", Content: b.Text}}
}

// recordRouting stores the classification and routing of the run on the
// session (metadata only, never prompt content).
func recordRouting(s *session.Session, d router.Decision, route *modelroute.Decision) {
	if s == nil {
		return
	}
	tc := &session.TaskClass{Type: d.Type, Complexity: d.Complexity}
	r := &session.Routing{}
	if d.ProviderReport != nil {
		r.ProviderReason = provider.Truncate(d.ProviderReport.OneLine(), 200)
	}
	if route != nil {
		tc.Category = route.Class.TaskCategory
		if route.Class.Complexity != "" {
			tc.Complexity = route.Class.Complexity
		}
		r.ModelSource, r.EffortSource, r.Mode = route.ModelSource, route.EffortSource, route.Mode
	}
	s.TaskClass, s.Routing = tc, r
}

// recordVerification stores the verification outcome on the session and
// keeps the failing checks as outstanding errors.
func recordVerification(s *session.Session, ver *quality.Report) {
	if s == nil || ver == nil || ver.Ran == 0 {
		return
	}
	v := &session.Verification{At: time.Now().UTC(), Ran: ver.Ran, Failed: ver.Failed, Passed: ver.Failed == 0}
	for _, c := range ver.FailedChecks() {
		v.Failing = append(v.Failing, c.String())
	}
	s.State.Verification = v
	s.State.OutstandingErrors = nil
	for _, f := range v.Failing {
		s.State.OutstandingErrors = append(s.State.OutstandingErrors, provider.Truncate("verification failed: "+f, 200))
	}
}

// markNativeMissing records that the native CLI no longer has the session
// being resumed, so the next resume continues with a context package.
func (e *Engine) markNativeMissing(s *session.Session, errText string) bool {
	if s == nil || !provider.IsSessionNotFound(errText) {
		return false
	}
	s.Status = session.StatusNativeMissing
	if _, err := session.Open(e.Root).Update(s.ID, func(x *session.Session) error {
		x.Status = session.StatusNativeMissing
		return nil
	}); err != nil && !errors.Is(err, session.ErrNotFound) {
		e.Out.Warn("could not update session: " + err.Error())
	}
	e.Out.Warn(fmt.Sprintf("the %s CLI no longer has the native session of %s; resume it again to continue in a new native session with a session context package, or transfer it (RO sessions transfer %s --to <provider>)", s.Provider, s.ID, s.ID))
	return true
}

// TransferOptions configure a cross-provider context transfer.
type TransferOptions struct {
	// SessionID is the source session.
	SessionID string
	// To is the target provider.
	To string
	// Account optionally pins the target account (must belong to To).
	Account string
	Reason  string
}

// TransferSession creates a session for another provider (or account) that
// continues the source session through a context package. Native session
// identity is never transferred. The source records the change; both are
// saved. The returned session is resumed by its ID.
func (e *Engine) TransferSession(o TransferOptions) (*session.Session, error) {
	st := session.Open(e.Root)
	src, err := st.Get(o.SessionID)
	if err != nil {
		return nil, err
	}
	if _, ok := e.Providers[o.To]; !ok {
		return nil, fmt.Errorf("unknown provider %q (registered: %s)", o.To, strings.Join(sortedProviderNames(e.Providers), ", "))
	}
	if src.Fingerprint != session.Fingerprint(e.Root, e.Remote) {
		return nil, fmt.Errorf("session %s belongs to a different project context (%s)", src.ID, src.ProjectRoot)
	}
	if src.RunningElsewhere(e.interruptedAfter()) {
		return nil, fmt.Errorf("session %s is running in another ROrchestrator process", src.ID)
	}
	opts := RunOptions{Account: o.Account}
	if o.Account != "" {
		if e.Accounts == nil {
			return nil, fmt.Errorf("--account %s: accounts are disabled or unavailable", o.Account)
		}
		a, err := e.Accounts.Get(o.Account)
		if err != nil {
			return nil, err
		}
		if a.Provider != o.To {
			return nil, fmt.Errorf("account %s belongs to %s, not %s", a.ID, a.Provider, o.To)
		}
	}
	acct, _, err := e.SelectAccount(opts, o.To)
	if err != nil {
		return nil, err
	}
	if o.To == src.Provider && accountID(acct) == src.AccountID && src.Status != session.StatusNativeMissing {
		return nil, fmt.Errorf("session %s already runs on %s; choose another provider or account", src.ID, account.IdentityKey(o.To, accountID(acct)))
	}
	reason := strings.TrimSpace(o.Reason)
	if reason == "" {
		reason = "explicit transfer"
	}
	dst := session.NewTransfer(src, o.To, accountID(acct), reason)
	if err := st.Save(dst); err != nil {
		return nil, err
	}
	if _, err := st.Update(src.ID, func(x *session.Session) error {
		session.RecordTransfer(x, dst, reason)
		return nil
	}); err != nil {
		return dst, fmt.Errorf("transfer session saved, but the source could not record it: %w", err)
	}
	return dst, nil
}

func sortedProviderNames(m map[string]provider.Provider) []string {
	out := make([]string, 0, len(m))
	for k := range m {
		out = append(out, k)
	}
	sort.Strings(out)
	return out
}

// CheckpointRef describes s for a checkpoint taken during it.
func CheckpointRef(s *session.Session) *checkpoint.SessionRef {
	if s == nil {
		return nil
	}
	ref := &checkpoint.SessionRef{SessionID: s.ID, Provider: s.Provider, AccountID: s.AccountID, Model: s.Model, Effort: s.Effort,
		Task: provider.Truncate(s.State.Task, 200)}
	files := s.State.FilesTouched
	if len(files) > 50 {
		files = files[:50]
	}
	ref.ChangedFiles = append([]string(nil), files...)
	if e := s.LastExecution; e != nil {
		ref.RunID, ref.Interrupted = e.RunID, e.Interrupted || s.Status == session.StatusInterrupted
	}
	if v := s.State.Verification; v != nil {
		ref.Verification = "failed"
		if v.Passed {
			ref.Verification = "passed"
		}
	}
	return ref
}

// CreateCheckpoint takes a workspace checkpoint linked to sess (nil: the
// project's latest session, if any) and records it on that session.
func (e *Engine) CreateCheckpoint(ctx context.Context, name string, sess *session.Session) (*checkpoint.Checkpoint, error) {
	st := session.Open(e.Root)
	if sess == nil {
		sess, _ = st.Current(session.Fingerprint(e.Root, e.Remote))
	}
	cp, err := checkpoint.Open(e.Root).CreateWith(ctx, e.Git, name, CheckpointRef(sess))
	if err != nil {
		return nil, err
	}
	if sess != nil {
		if _, uerr := st.Update(sess.ID, func(x *session.Session) error { x.LastCheckpoint = cp.ID; return nil }); uerr != nil {
			e.Out.Warn("checkpoint saved, but the session could not record it: " + uerr.Error())
		}
	}
	return cp, nil
}
