// Package session persists ROrchestrator sessions. A session binds a
// provider session/conversation ID to one project context and records what
// context has already been sent, so resumed turns can send only deltas.
package session

import (
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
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
	// schemaVersion 3 adds AccountID. Version 2 records are read unchanged:
	// their empty AccountID means the provider's native global login, which
	// is the only identity that existed before accounts.
	schemaVersion = 3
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
		Branch: branch, WorkDir: workDir, CreatedAt: now, UpdatedAt: now, SentChunks: map[string]string{}}
}

// ErrNotFound is returned when no session matches.
var ErrNotFound = errors.New("session not found")

func (s *Store) path(id string) string { return filepath.Join(s.dir, id+".json") }

// Save persists a session atomically.
func (s *Store) Save(sess *Session) error {
	if strings.ContainsAny(sess.ID, `/\.`) {
		return fmt.Errorf("invalid session id %q", sess.ID)
	}
	sess.UpdatedAt = time.Now().UTC()
	return fsutil.WriteVersionedJSON(s.path(sess.ID), schemaName, schemaVersion, sess)
}

// Get loads a session by exact ID or unique prefix.
func (s *Store) Get(id string) (*Session, error) {
	if id == "" || strings.ContainsAny(id, `/\`) || strings.Contains(id, "..") {
		return nil, ErrNotFound
	}
	all, err := s.List()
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
		return nil, fmt.Errorf("%w: %s", ErrNotFound, id)
	case 1:
		return match[0], nil
	}
	return nil, fmt.Errorf("session prefix %q is ambiguous (%d matches)", id, len(match))
}

// List returns all sessions, most recently updated first.
func (s *Store) List() ([]*Session, error) {
	entries, err := os.ReadDir(s.dir)
	if err != nil {
		if os.IsNotExist(err) {
			return nil, nil
		}
		return nil, err
	}
	var out []*Session
	for _, e := range entries {
		if e.IsDir() || !strings.HasSuffix(e.Name(), ".json") {
			continue
		}
		var sess Session
		if _, err := fsutil.ReadVersionedJSON(filepath.Join(s.dir, e.Name()), schemaName, schemaVersion, &sess); err != nil {
			continue
		}
		if sess.SentChunks == nil {
			sess.SentChunks = map[string]string{}
		}
		out = append(out, &sess)
	}
	sort.Slice(out, func(i, j int) bool { return out[i].UpdatedAt.After(out[j].UpdatedAt) })
	return out, nil
}

// CheckCompatible returns an error when sess must not be resumed in the
// given project context. A branch change is reported as a warning.
func CheckCompatible(sess *Session, fingerprint, branch string) (warning string, err error) {
	if sess.Fingerprint != fingerprint {
		return "", fmt.Errorf("session %s belongs to a different project context (%s); refusing to resume", sess.ID, sess.ProjectRoot)
	}
	if sess.ProviderSessionID == "" {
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
		if x.Provider != provider || time.Since(x.UpdatedAt) > window || !match(x.AccountID) {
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
		if x.Provider != provider || time.Since(x.UpdatedAt) > window {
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

// Prune keeps the max most recent sessions and deletes the rest.
func (s *Store) Prune(max int) (int, error) {
	if max <= 0 {
		return 0, nil
	}
	all, err := s.List()
	if err != nil || len(all) <= max {
		return 0, err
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
