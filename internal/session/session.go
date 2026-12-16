// Package session persists ROrchestrator sessions. A session binds a
// provider session/conversation ID to one project context and records what
// context has already been sent, so resumed turns can send only deltas.
//
// Since v0.9.5 a session also carries Session Intelligence metadata: a
// lifecycle status, a title, lineage (parent session and cross-provider
// transfers), task classification, decisions, pending work, verification
// results, the last execution (to detect interrupted runs) and the last
// checkpoint. Records are written atomically with a checksum and guarded by
// a per-session lock file so concurrent ROrchestrator processes cannot
// interleave updates. No credentials are ever stored.
package session

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"io/fs"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/fsutil"
	"github.com/RidTheWann/ROrchestrator/internal/store"
)

const (
	schemaName = "rorch.session"
	// schemaVersion 4 adds Session Intelligence metadata (status, title,
	// lineage, task class, decisions, pending work, verification, last
	// execution, checkpoint, context version) and a checksum. Version 3
	// added AccountID. Versions 2 and 3 are read and migrated in memory;
	// their empty AccountID means the provider's native global login, which
	// is the only identity that existed before accounts. A record is
	// rewritten as v4 only when it is next saved.
	schemaVersion = 4

	lockWait  = 3 * time.Second
	lockStale = 30 * time.Second
)

// Status is a session's lifecycle state.
type Status string

// Session states.
const (
	// StatusActive: usable; no execution in progress.
	StatusActive Status = "active"
	// StatusRunning: an execution started and has not finished.
	StatusRunning Status = "running"
	// StatusInterrupted: an execution started and never finished (crash,
	// kill, power loss). The workspace may hold partial changes.
	StatusInterrupted Status = "interrupted"
	// StatusNativeMissing: the native CLI no longer knows the provider
	// session; continue with a context transfer.
	StatusNativeMissing Status = "native_missing"
	// StatusArchived: kept, hidden from lists and never auto-resumed.
	StatusArchived Status = "archived"
)

// Turn is one invocation within a session.
type Turn struct {
	At     time.Time `json:"at"`
	RunID  string    `json:"run_id"`
	Role   string    `json:"role"`
	Task   string    `json:"task"`
	Status string    `json:"status"`
	Model  string    `json:"model,omitempty"`
	Effort string    `json:"effort,omitempty"`
}

// State is the structured, compact task state carried across turns.
type State struct {
	Task              string   `json:"task"`
	FilesTouched      []string `json:"files_touched,omitempty"`
	OutstandingErrors []string `json:"outstanding_errors,omitempty"`
	LastResult        string   `json:"last_result,omitempty"` // provider's own summary, truncated
	// Decisions are explicit decisions recorded for this session.
	Decisions []string `json:"decisions,omitempty"`
	// PendingWork lists work recorded as still to do.
	PendingWork []string `json:"pending_work,omitempty"`
	// Verification is the latest verification outcome.
	Verification *Verification `json:"verification,omitempty"`
}

// Verification summarizes the latest verification run.
type Verification struct {
	At      time.Time `json:"at"`
	Ran     int       `json:"ran"`
	Failed  int       `json:"failed"`
	Passed  bool      `json:"passed"`
	Failing []string  `json:"failing,omitempty"`
}

// TaskClass is the classification of the session's task.
type TaskClass struct {
	Category   string `json:"category,omitempty"`
	Type       string `json:"type,omitempty"`
	Complexity string `json:"complexity,omitempty"`
}

// Routing records how the latest turn was routed (no prompt content).
type Routing struct {
	ProviderReason string `json:"provider_reason,omitempty"`
	ModelSource    string `json:"model_source,omitempty"`
	EffortSource   string `json:"effort_source,omitempty"`
	Mode           string `json:"mode,omitempty"`
}

// Execution is the latest execution started on the session.
type Execution struct {
	RunID      string    `json:"run_id"`
	Role       string    `json:"role,omitempty"`
	StartedAt  time.Time `json:"started_at"`
	FinishedAt time.Time `json:"finished_at,omitempty"`
	Status     string    `json:"status,omitempty"`
	// Interrupted is set when the execution was found never to have
	// finished.
	Interrupted bool `json:"interrupted,omitempty"`
	// PID and Host identify the process running the execution, to detect a
	// crashed process. Host is a short hash, not the machine name.
	PID  int    `json:"pid,omitempty"`
	Host string `json:"host,omitempty"`
}

func hostID() string {
	h, _ := os.Hostname()
	sum := sha256.Sum256([]byte("rorch-host\x00" + h))
	return hex.EncodeToString(sum[:6])
}

// RunningElsewhere reports whether sess has an execution in progress in a
// live process other than this one (staleAfter bounds how long an
// execution on another machine is trusted to be alive).
func (sess *Session) RunningElsewhere(staleAfter time.Duration) bool {
	e := sess.LastExecution
	if sess.Status != StatusRunning || e == nil || !e.FinishedAt.IsZero() {
		return false
	}
	if e.Host == hostID() {
		return e.PID != os.Getpid() && processAlive(e.PID)
	}
	return time.Since(e.StartedAt) < staleAfter
}

// ProviderChange records an explicit change of provider or account.
type ProviderChange struct {
	At          time.Time `json:"at"`
	FromSession string    `json:"from_session"`
	ToSession   string    `json:"to_session"`
	From        string    `json:"from"` // provider/account identity
	To          string    `json:"to"`
	Reason      string    `json:"reason,omitempty"`
}

// Transfer marks a session created from another session's context. Native
// provider sessions are never transferred: the new session starts a fresh
// native session that receives a context package once.
type Transfer struct {
	FromSession  string    `json:"from_session"`
	FromProvider string    `json:"from_provider"`
	FromAccount  string    `json:"from_account,omitempty"`
	FromModel    string    `json:"from_model,omitempty"`
	At           time.Time `json:"at"`
	// Progress summarizes the source session's last turns.
	Progress []string `json:"progress,omitempty"`
	// Delivered is set once the context package was sent.
	Delivered bool `json:"delivered,omitempty"`
}

// Session is a persisted ROrchestrator session.
type Session struct {
	ID                string `json:"id"`
	Provider          string `json:"provider"`
	AccountID         string `json:"account_id,omitempty"`
	ProviderSessionID string `json:"provider_session_id"`
	Model             string `json:"model,omitempty"`
	// Effort is the reasoning effort of the latest turn ("" = none sent).
	Effort         string            `json:"effort,omitempty"`
	ProjectRoot    string            `json:"project_root"`
	Fingerprint    string            `json:"fingerprint"`
	Branch         string            `json:"branch,omitempty"`
	WorkDir        string            `json:"work_dir"`
	CreatedAt      time.Time         `json:"created_at"`
	UpdatedAt      time.Time         `json:"updated_at"`
	Turns          []Turn            `json:"turns"`
	SentChunks     map[string]string `json:"sent_chunks"`
	ProjectMapHash string            `json:"project_map_hash,omitempty"`
	PrefixHash     string            `json:"prefix_hash,omitempty"`
	State          State             `json:"state"`

	// v4 Session Intelligence metadata.
	Title           string           `json:"title,omitempty"`
	ParentSessionID string           `json:"parent_session_id,omitempty"`
	Status          Status           `json:"status,omitempty"`
	ContextVersion  int              `json:"context_version,omitempty"`
	TaskClass       *TaskClass       `json:"task_class,omitempty"`
	Routing         *Routing         `json:"routing,omitempty"`
	LastExecution   *Execution       `json:"last_execution,omitempty"`
	LastCheckpoint  string           `json:"last_checkpoint,omitempty"`
	ProviderChanges []ProviderChange `json:"provider_changes,omitempty"`
	Transfer        *Transfer        `json:"transfer,omitempty"`
	ArchivedAt      *time.Time       `json:"archived_at,omitempty"`
}

// Identity is the provider/account identity owning the session.
func (sess *Session) Identity() string {
	if sess.AccountID == "" {
		return sess.Provider + "/default"
	}
	return sess.Provider + "/" + sess.AccountID
}

// DisplayTitle is the title, or the task when untitled.
func (sess *Session) DisplayTitle() string {
	if sess.Title != "" {
		return sess.Title
	}
	if sess.State.Task != "" {
		return sess.State.Task
	}
	if len(sess.Turns) > 0 {
		return sess.Turns[0].Task
	}
	return ""
}

// PendingTransfer reports whether the session was created by a context
// transfer whose package has not been delivered to the provider yet.
func (sess *Session) PendingTransfer() bool {
	return sess.Transfer != nil && !sess.Transfer.Delivered && sess.ProviderSessionID == ""
}

// migrate upgrades a record read from an older schema in memory.
func (sess *Session) migrate(fromVersion int) {
	if sess.SentChunks == nil {
		sess.SentChunks = map[string]string{}
	}
	if sess.Status == "" {
		sess.Status = StatusActive
	}
	if fromVersion < 4 && sess.ContextVersion == 0 {
		sess.ContextVersion = len(sess.Turns)
	}
}

// Fingerprint identifies a project context: its absolute root and origin
// remote. Sessions are never reused across different fingerprints.
func Fingerprint(root, remote string) string {
	abs, _ := filepath.Abs(root)
	h := sha256.Sum256([]byte(abs + "\x00" + remote))
	return hex.EncodeToString(h[:12])
}

// Store manages sessions of one project.
type Store struct{ dir string }

// Open returns the session store for a project root.
func Open(root string) *Store { return &Store{dir: filepath.Join(store.Dir(root), "sessions")} }

// New creates (but does not save) a session.
func New(provider, root, fingerprint, branch, workDir string) *Session {
	now := time.Now().UTC()
	return &Session{ID: store.NewID("s"), Provider: provider, ProjectRoot: root, Fingerprint: fingerprint,
		Branch: branch, WorkDir: workDir, CreatedAt: now, UpdatedAt: now, SentChunks: map[string]string{}, Status: StatusActive}
}

// ErrNotFound is returned when no session matches.
var ErrNotFound = errors.New("session not found")

// ErrCorrupt is returned when a session record exists but cannot be decoded
// or fails its checksum.
var ErrCorrupt = errors.New("session record is corrupt")

// ErrUnsupportedVersion is returned when a session record exists but was
// written by a newer ROrchestrator (or has a foreign schema). The error also
// matches fsutil.ErrSchemaMismatch.
var ErrUnsupportedVersion = errors.New("session record has an unsupported schema version")

func (s *Store) path(id string) string { return filepath.Join(s.dir, id+".json") }

func validID(id string) bool {
	return id != "" && !strings.ContainsAny(id, `/\.`) && len(id) <= 128
}

func (s *Store) lock(id string) (func(), error) {
	if err := os.MkdirAll(s.dir, 0o700); err != nil {
		return nil, err
	}
	return fsutil.Lock(context.Background(), filepath.Join(s.dir, id+".lock"), lockWait, lockStale)
}

// Save persists a session atomically, with a checksum, under the session's
// lock.
func (s *Store) Save(sess *Session) error {
	if !validID(sess.ID) {
		return fmt.Errorf("invalid session id %q", sess.ID)
	}
	unlock, err := s.lock(sess.ID)
	if err != nil {
		return err
	}
	defer unlock()
	return s.write(sess)
}

func (s *Store) write(sess *Session) error {
	if sess.Status == "" {
		sess.Status = StatusActive
	}
	sess.UpdatedAt = time.Now().UTC()
	return fsutil.WriteVersionedJSONSum(s.path(sess.ID), schemaName, schemaVersion, sess)
}

// read loads one record by exact ID.
func (s *Store) read(id string) (*Session, error) {
	var sess Session
	ver, err := fsutil.ReadVersionedJSON(s.path(id), schemaName, schemaVersion, &sess)
	if err != nil {
		return nil, classifyReadErr(err)
	}
	sess.migrate(ver)
	return &sess, nil
}

// classifyReadErr maps a record read failure to the package's errors: a
// missing file and I/O failures are returned unchanged, a record from a newer
// schema wraps ErrUnsupportedVersion, anything else (bad JSON, checksum
// mismatch) wraps ErrCorrupt.
func classifyReadErr(err error) error {
	var pe *fs.PathError
	switch {
	case errors.As(err, &pe):
		return err
	case errors.Is(err, fsutil.ErrSchemaMismatch):
		return fmt.Errorf("%w: %w", ErrUnsupportedVersion, err)
	default:
		return fmt.Errorf("%w: %w", ErrCorrupt, err)
	}
}

// Update applies fn to the latest stored copy of session id under its lock
// and saves the result, so concurrent processes never lose each other's
// changes. fn's error aborts without saving.
func (s *Store) Update(id string, fn func(*Session) error) (*Session, error) {
	cur, err := s.Get(id)
	if err != nil {
		return nil, err
	}
	unlock, err := s.lock(cur.ID)
	if err != nil {
		return nil, err
	}
	defer unlock()
	fresh, err := s.read(cur.ID)
	if err != nil {
		return nil, err
	}
	if err := fn(fresh); err != nil {
		return nil, err
	}
	return fresh, s.write(fresh)
}

// Get loads a session by exact ID, provider session ID or unique prefix.
func (s *Store) Get(id string) (*Session, error) {
	if id == "" || strings.ContainsAny(id, `/\`) || strings.Contains(id, "..") {
		return nil, ErrNotFound
	}
	// Fast path: an exact ID reads one file. A record that exists but
	// cannot be loaded is reported as such, not as missing.
	if validID(id) {
		sess, err := s.read(id)
		if err == nil {
			return sess, nil
		}
		if !errors.Is(err, fs.ErrNotExist) {
			return nil, err
		}
	}
	all, probs, err := s.Scan()
	if err != nil {
		return nil, err
	}
	var match []*Session
	for _, x := range all {
		if x.ID == id || x.ProviderSessionID == id {
			return x, nil
		}
		if strings.HasPrefix(x.ID, id) {
			match = append(match, x)
		}
	}
	switch len(match) {
	case 0:
		// A unique prefix of an unreadable record: say why it cannot load.
		var bad []Problem
		for _, p := range probs {
			if strings.HasPrefix(strings.TrimSuffix(p.File, ".json"), id) {
				bad = append(bad, p)
			}
		}
		if len(bad) == 1 {
			if _, rerr := s.read(strings.TrimSuffix(bad[0].File, ".json")); rerr != nil && !errors.Is(rerr, fs.ErrNotExist) {
				return nil, rerr
			}
		}
		return nil, fmt.Errorf("%w: %s", ErrNotFound, id)
	case 1:
		return match[0], nil
	}
	return nil, fmt.Errorf("session prefix %q is ambiguous (%d matches)", id, len(match))
}

// Problem is a session file that could not be loaded.
type Problem struct {
	File string `json:"file"`
	Err  string `json:"error"`
	// Corrupt is true for checksum or decoding failures (as opposed to a
	// record written by a newer ROrchestrator).
	Corrupt bool `json:"corrupt"`
}

// List returns all sessions, most recently updated first. Unreadable
// records are skipped; Scan reports them.
func (s *Store) List() ([]*Session, error) {
	out, _, err := s.Scan()
	return out, err
}

// Scan returns all readable sessions (most recently updated first) and the
// files that could not be read.
func (s *Store) Scan() ([]*Session, []Problem, error) {
	entries, err := os.ReadDir(s.dir)
	if err != nil {
		if os.IsNotExist(err) {
			return nil, nil, nil
		}
		return nil, nil, err
	}
	var out []*Session
	var probs []Problem
	for _, e := range entries {
		if e.IsDir() || !strings.HasSuffix(e.Name(), ".json") || strings.HasPrefix(e.Name(), ".") {
			continue
		}
		id := strings.TrimSuffix(e.Name(), ".json")
		sess, err := s.read(id)
		if err != nil {
			probs = append(probs, Problem{File: e.Name(), Err: err.Error(), Corrupt: !errors.Is(err, fsutil.ErrSchemaMismatch)})
			continue
		}
		out = append(out, sess)
	}
	sort.Slice(out, func(i, j int) bool { return out[i].UpdatedAt.After(out[j].UpdatedAt) })
	return out, probs, nil
}

// Delete removes a session record. It is only called on an explicit user
// request.
func (s *Store) Delete(id string) error {
	sess, err := s.Get(id)
	if err != nil {
		return err
	}
	unlock, err := s.lock(sess.ID)
	if err != nil {
		return err
	}
	defer unlock()
	return os.Remove(s.path(sess.ID))
}

// Rename sets a session's title.
func (s *Store) Rename(id, title string) (*Session, error) {
	title = strings.TrimSpace(title)
	if len(title) > 120 {
		title = title[:120]
	}
	return s.Update(id, func(x *Session) error { x.Title = title; return nil })
}

// Archive hides a session from lists and automatic reuse (or restores it).
func (s *Store) Archive(id string, archived bool) (*Session, error) {
	return s.Update(id, func(x *Session) error {
		if archived {
			now := time.Now().UTC()
			x.Status, x.ArchivedAt = StatusArchived, &now
			return nil
		}
		if x.Status == StatusArchived {
			x.Status, x.ArchivedAt = StatusActive, nil
		}
		return nil
	})
}

// AddDecision records an explicit decision.
func (s *Store) AddDecision(id, text string) (*Session, error) {
	text = strings.TrimSpace(text)
	if text == "" {
		return nil, errors.New("decision text is empty")
	}
	return s.Update(id, func(x *Session) error {
		x.State.Decisions = appendBounded(x.State.Decisions, provider250(text), 30)
		x.ContextVersion++
		return nil
	})
}

// BeginExecution marks a persisted session as running before a provider
// call, so a crash leaves evidence of the interrupted execution. Sessions
// that were never persisted (no provider session yet) are not written.
func (s *Store) BeginExecution(sess *Session, runID, role string) {
	sess.LastExecution = &Execution{RunID: runID, Role: role, StartedAt: time.Now().UTC(), PID: os.Getpid(), Host: hostID()}
	if sess.ProviderSessionID == "" && !sess.PendingTransfer() {
		return
	}
	if sess.Status != StatusArchived {
		sess.Status = StatusRunning
	}
	_ = s.Save(sess)
}

// FinishExecution records the end of the current execution on sess (saved
// by the caller with the rest of the turn).
func FinishExecution(sess *Session, status string) {
	if sess.LastExecution == nil {
		sess.LastExecution = &Execution{StartedAt: time.Now().UTC()}
	}
	sess.LastExecution.FinishedAt = time.Now().UTC()
	sess.LastExecution.Status = status
	if sess.Status == StatusRunning || sess.Status == StatusInterrupted || sess.Status == "" {
		sess.Status = StatusActive
	}
}

// RecoverInterrupted marks sessions whose execution never finished as
// interrupted: the process that ran it on this machine is gone, or (for
// other machines) it started more than staleAfter ago. It also removes
// temporary files left by interrupted writes and returns the sessions it
// marked.
func (s *Store) RecoverInterrupted(staleAfter time.Duration) []*Session {
	all, err := s.List()
	if err != nil {
		return nil
	}
	var marked []*Session
	now := time.Now()
	for _, x := range all {
		if x.Status != StatusRunning || x.LastExecution == nil {
			continue
		}
		if !executionAbandoned(x.LastExecution, now, staleAfter) {
			continue
		}
		if got, err := s.Update(x.ID, func(y *Session) error {
			if y.Status != StatusRunning {
				return errors.New("changed")
			}
			y.Status = StatusInterrupted
			y.LastExecution.Interrupted = true
			return nil
		}); err == nil {
			marked = append(marked, got)
		}
	}
	if entries, err := os.ReadDir(s.dir); err == nil {
		for _, e := range entries {
			if strings.HasPrefix(e.Name(), ".") && strings.Contains(e.Name(), ".json.tmp-") {
				if fi, err := e.Info(); err == nil && now.Sub(fi.ModTime()) > time.Hour {
					_ = os.Remove(filepath.Join(s.dir, e.Name()))
				}
			}
		}
	}
	return marked
}

// executionAbandoned reports whether an unfinished execution can no longer
// be running. On this machine only the recorded process's liveness counts
// (an execution of this very process is never abandoned, however long it
// runs); staleAfter bounds trust only in executions recorded on another
// machine, whose processes cannot be checked. This mirrors RunningElsewhere.
func executionAbandoned(e *Execution, now time.Time, staleAfter time.Duration) bool {
	if e.Host == hostID() && e.PID > 0 {
		return e.PID != os.Getpid() && !processAlive(e.PID)
	}
	return now.Sub(e.StartedAt) >= staleAfter
}

// Current returns the most recently updated, non-archived session of this
// project context (nil when none).
func (s *Store) Current(fingerprint string) (*Session, error) {
	all, err := s.List()
	if err != nil {
		return nil, err
	}
	for _, x := range all {
		if x.Fingerprint == fingerprint && x.Status != StatusArchived {
			return x, nil
		}
	}
	return nil, nil
}

// PruneOlderThan deletes sessions not updated for days days (0 disables).
// Archived sessions are kept: archiving is an explicit request to keep.
func (s *Store) PruneOlderThan(days int) (int, error) {
	if days <= 0 {
		return 0, nil
	}
	all, err := s.List()
	if err != nil {
		return 0, err
	}
	cutoff := time.Now().Add(-time.Duration(days) * 24 * time.Hour)
	n := 0
	for _, x := range all {
		if x.Status == StatusArchived || x.Status == StatusRunning || x.UpdatedAt.After(cutoff) {
			continue
		}
		if os.Remove(s.path(x.ID)) == nil {
			n++
		}
	}
	return n, nil
}

func appendBounded(list []string, v string, max int) []string {
	for _, x := range list {
		if x == v {
			return list
		}
	}
	list = append(list, v)
	if len(list) > max {
		list = list[len(list)-max:]
	}
	return list
}

func provider250(s string) string {
	r := []rune(s)
	if len(r) > 250 {
		return string(r[:250]) + "…"
	}
	return s
}

// CheckCompatible returns an error when sess must not be resumed in the
// given project context. A branch change is reported as a warning.
func CheckCompatible(sess *Session, fingerprint, branch string) (warning string, err error) {
	if sess.Fingerprint != fingerprint {
		return "", fmt.Errorf("session %s belongs to a different project context (%s); refusing to resume", sess.ID, sess.ProjectRoot)
	}
	if sess.Status == StatusArchived {
		return "", fmt.Errorf("session %s is archived; unarchive it first (RO sessions archive --undo %s)", sess.ID, sess.ID)
	}
	if sess.ProviderSessionID == "" && !sess.PendingTransfer() {
		return "", fmt.Errorf("session %s has no provider session to resume", sess.ID)
	}
	if sess.Branch != "" && branch != "" && sess.Branch != branch {
		return fmt.Sprintf("session %s was started on branch %q, current branch is %q", sess.ID, sess.Branch, branch), nil
	}
	return "", nil
}

// CheckAffinity reports a warning when resuming sess with a different model
// than the session originally used, which may reduce provider cache affinity.
func CheckAffinity(sess *Session, model string) string {
	if sess == nil || sess.Model == "" || model == "" || sess.Model == model {
		return ""
	}
	return fmt.Sprintf("session %s used model %q, current config requests %q (model switch may reduce provider cache affinity)", sess.ID, sess.Model, model)
}

// FindReusable returns the most recent session for provider that is
// compatible, on the same branch, and updated within window.
func (s *Store) FindReusable(provider, fingerprint, branch string, window time.Duration) (*Session, error) {
	return s.FindReusableForModel(provider, "", fingerprint, branch, window)
}

// AccountMatcher reports whether a session's recorded account may be
// resumed by the current execution identity. nil matches only sessions
// without an account (the native login).
type AccountMatcher func(sessionAccountID string) bool

// FindReusableForAccount is FindReusableForModel restricted to sessions that
// belong to the current account, so a conversation is never resumed under
// another account's authentication.
func (s *Store) FindReusableForAccount(provider, model, fingerprint, branch string, window time.Duration, match AccountMatcher) (*Session, error) {
	if match == nil {
		match = func(id string) bool { return id == "" }
	}
	all, err := s.List()
	if err != nil {
		return nil, err
	}
	var fallback *Session
	for _, x := range all {
		if x.Provider != provider || time.Since(x.UpdatedAt) > window || !match(x.AccountID) || !x.autoReusable() {
			continue
		}
		if w, err := CheckCompatible(x, fingerprint, branch); err == nil && w == "" {
			if model == "" || x.Model == model {
				return x, nil
			}
			if fallback == nil && x.Model == "" {
				fallback = x
			}
		}
	}
	return fallback, nil
}

// CheckAccount returns an error when sess was created under a different
// account than the one that would resume it.
func CheckAccount(sess *Session, match AccountMatcher, currentLabel string) error {
	if match == nil {
		match = func(id string) bool { return id == "" }
	}
	if match(sess.AccountID) {
		return nil
	}
	owner := sess.AccountID
	if owner == "" {
		owner = "the native " + sess.Provider + " login"
	}
	return fmt.Errorf("session %s belongs to account %s; refusing to resume it with %s (sessions never move between accounts)", sess.ID, owner, currentLabel)
}

// FindReusableForModel prefers a compatible session with matching model
// affinity to avoid unnecessary model switching, falling back to any
// compatible session when model is empty or no exact model match exists.
func (s *Store) FindReusableForModel(provider, model, fingerprint, branch string, window time.Duration) (*Session, error) {
	all, err := s.List()
	if err != nil {
		return nil, err
	}
	var fallback *Session
	for _, x := range all {
		if x.Provider != provider || time.Since(x.UpdatedAt) > window || !x.autoReusable() {
			continue
		}
		if w, err := CheckCompatible(x, fingerprint, branch); err == nil && w == "" {
			if model == "" || x.Model == model {
				return x, nil
			}
			if fallback == nil && x.Model == "" {
				fallback = x
			}
		}
	}
	return fallback, nil
}

// autoReusable reports whether automatic reuse may pick the session:
// archived, running, interrupted and native-missing sessions are only ever
// resumed explicitly.
func (sess *Session) autoReusable() bool {
	switch sess.Status {
	case StatusArchived, StatusRunning, StatusInterrupted, StatusNativeMissing:
		return false
	}
	return sess.ProviderSessionID != ""
}

// Prune keeps the max most recent sessions and deletes the rest.
func (s *Store) Prune(max int) (int, error) {
	if max <= 0 {
		return 0, nil
	}
	listed, err := s.List()
	if err != nil {
		return 0, err
	}
	// Archived sessions are kept on purpose and running ones are in use.
	var all []*Session
	for _, x := range listed {
		if x.Status != StatusArchived && x.Status != StatusRunning {
			all = append(all, x)
		}
	}
	if len(all) <= max {
		return 0, nil
	}
	n := 0
	for _, x := range all[max:] {
		if os.Remove(s.path(x.ID)) == nil {
			n++
		}
	}
	return n, nil
}

// AddTurn appends a turn and keeps the task state compact.
func (sess *Session) AddTurn(t Turn) {
	if len(t.Task) > 300 {
		t.Task = t.Task[:300] + "…"
	}
	sess.Turns = append(sess.Turns, t)
	if len(sess.Turns) > 100 {
		sess.Turns = sess.Turns[len(sess.Turns)-100:]
	}
}

// MergeSent records chunks sent in a turn.
func (sess *Session) MergeSent(chunks map[string]string) {
	if sess.SentChunks == nil {
		sess.SentChunks = map[string]string{}
	}
	for k, v := range chunks {
		sess.SentChunks[k] = v
	}
}
