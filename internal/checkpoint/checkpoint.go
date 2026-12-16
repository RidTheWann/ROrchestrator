// Package checkpoint provides lightweight, non-destructive workspace snapshots
// under .rorch/checkpoints/ so users can experiment freely across multiple
// agent turns and time-travel back to any named state without rewriting git
// history.
package checkpoint

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/fsutil"
	"github.com/RidTheWann/ROrchestrator/internal/gitx"
	"github.com/RidTheWann/ROrchestrator/internal/security"
	"github.com/RidTheWann/ROrchestrator/internal/store"
)

const (
	maxCheckpointFileBytes = 2 << 20 // 2 MiB per dirty file
	maxCheckpoints         = 30
)

// SavedFile stores one dirty/untracked file's exact state at checkpoint time.
type SavedFile struct {
	Exists  bool   `json:"exists"`
	Content []byte `json:"content,omitempty"`
	Mode    uint32 `json:"mode,omitempty"`
}

// Checkpoint captures the working tree delta relative to git HEAD.
type Checkpoint struct {
	ID        string               `json:"id"`
	Name      string               `json:"name,omitempty"`
	Head      string               `json:"head"`
	Branch    string               `json:"branch,omitempty"`
	CreatedAt time.Time            `json:"created_at"`
	Files     map[string]SavedFile `json:"files,omitempty"`
	Skipped   []string             `json:"skipped,omitempty"`
	// Session describes the ROrchestrator session the checkpoint was taken
	// in (nil for checkpoints taken outside any session or before v0.9.5).
	// It is metadata only: restoring a checkpoint never changes a session.
	Session *SessionRef `json:"session,omitempty"`
}

// SessionRef is the session context of a checkpoint: what task was being
// executed, by which provider, account and model, what changed, and whether
// verification passed or the execution was interrupted. It never holds
// prompt text beyond the truncated task or any credential.
type SessionRef struct {
	SessionID    string   `json:"session_id"`
	Provider     string   `json:"provider"`
	AccountID    string   `json:"account_id,omitempty"`
	Model        string   `json:"model,omitempty"`
	Effort       string   `json:"effort,omitempty"`
	Task         string   `json:"task,omitempty"`
	RunID        string   `json:"run_id,omitempty"`
	ChangedFiles []string `json:"changed_files,omitempty"`
	// Verification is "passed", "failed" or "" (not verified).
	Verification string `json:"verification,omitempty"`
	Interrupted  bool   `json:"interrupted,omitempty"`
}

// Describe summarizes the reference in one line.
func (r *SessionRef) Describe() string {
	if r == nil {
		return ""
	}
	who := r.Provider
	if r.AccountID != "" {
		who += "/" + r.AccountID
	}
	if r.Model != "" {
		who += " · " + r.Model
	}
	if r.Effort != "" {
		who += " · effort " + r.Effort
	}
	out := "session " + r.SessionID + " (" + who + ")"
	if r.Verification != "" {
		out += " · verification " + r.Verification
	}
	if r.Interrupted {
		out += " · last execution INTERRUPTED"
	}
	return out
}

// Store manages checkpoints inside <root>/.rorch/checkpoints.
type Store struct {
	root string
	dir  string
}

// Open opens the checkpoint store for project root.
func Open(root string) *Store {
	return &Store{
		root: root,
		dir:  filepath.Join(store.Dir(root), "checkpoints"),
	}
}

// Create snapshots all current uncommitted changes relative to git HEAD.
func (s *Store) Create(ctx context.Context, g *gitx.Git, name string) (*Checkpoint, error) {
	return s.CreateWith(ctx, g, name, nil)
}

// CreateWith is Create recording the session the checkpoint belongs to.
func (s *Store) CreateWith(ctx context.Context, g *gitx.Git, name string, ref *SessionRef) (*Checkpoint, error) {
	if g == nil {
		return nil, errors.New("checkpoints require a git repository")
	}
	if _, err := store.Ensure(s.root); err != nil {
		return nil, err
	}
	if err := os.MkdirAll(s.dir, 0o700); err != nil {
		return nil, err
	}
	st, err := g.Status(ctx)
	if err != nil {
		return nil, err
	}
	cp := &Checkpoint{
		ID:        store.NewID("cp"),
		Name:      strings.TrimSpace(name),
		Head:      g.Head(ctx),
		Branch:    g.Branch(ctx),
		CreatedAt: time.Now().UTC(),
		Files:     map[string]SavedFile{},
		Session:   ref,
	}
	for _, c := range st {
		if isStorePath(c.Path) || security.IsSecretPath(c.Path) {
			continue
		}
		full := filepath.Join(g.Root, filepath.FromSlash(c.Path))
		// Lstat: a symlink is never followed, so content outside the
		// repository is neither captured here nor overwritten on restore.
		info, err := os.Lstat(full)
		if os.IsNotExist(err) {
			cp.Files[c.Path] = SavedFile{Exists: false}
			continue
		}
		// Anything not captured is recorded as skipped so that Restore
		// leaves it alone instead of treating it as a later change and
		// deleting or reverting it.
		if err != nil || !info.Mode().IsRegular() || info.Size() > maxCheckpointFileBytes {
			cp.Skipped = append(cp.Skipped, c.Path)
			continue
		}
		data, err := os.ReadFile(full)
		if err != nil {
			cp.Skipped = append(cp.Skipped, c.Path)
			continue
		}
		cp.Files[c.Path] = SavedFile{
			Exists:  true,
			Content: data,
			Mode:    uint32(info.Mode().Perm()),
		}
	}
	b, err := json.MarshalIndent(cp, "", "  ")
	if err != nil {
		return nil, err
	}
	if err := fsutil.AtomicWrite(filepath.Join(s.dir, cp.ID+".json"), b, 0o600); err != nil {
		return nil, err
	}
	s.prune()
	return cp, nil
}

// List returns saved checkpoints newest first.
func (s *Store) List() ([]*Checkpoint, error) {
	entries, err := os.ReadDir(s.dir)
	if os.IsNotExist(err) {
		return nil, nil
	}
	if err != nil {
		return nil, err
	}
	var out []*Checkpoint
	for _, e := range entries {
		if e.IsDir() || !strings.HasSuffix(e.Name(), ".json") {
			continue
		}
		data, err := os.ReadFile(filepath.Join(s.dir, e.Name()))
		if err != nil {
			continue
		}
		var cp Checkpoint
		if err := json.Unmarshal(data, &cp); err != nil {
			continue
		}
		out = append(out, &cp)
	}
	sort.Slice(out, func(i, j int) bool {
		return out[i].CreatedAt.After(out[j].CreatedAt)
	})
	return out, nil
}

// Find resolves a checkpoint by exact ID, ID prefix, or exact Name.
func (s *Store) Find(query string) (*Checkpoint, error) {
	q := strings.TrimSpace(query)
	if q == "" {
		return nil, errors.New("checkpoint ID or name is required")
	}
	all, err := s.List()
	if err != nil {
		return nil, err
	}
	for _, cp := range all {
		if cp.ID == q || (cp.Name != "" && strings.EqualFold(cp.Name, q)) {
			return cp, nil
		}
	}
	var prefixMatches []*Checkpoint
	for _, cp := range all {
		if strings.HasPrefix(cp.ID, q) {
			prefixMatches = append(prefixMatches, cp)
		}
	}
	if len(prefixMatches) == 1 {
		return prefixMatches[0], nil
	}
	if len(prefixMatches) > 1 {
		return nil, fmt.Errorf("ambiguous checkpoint prefix %q (%d matches)", q, len(prefixMatches))
	}
	return nil, fmt.Errorf("checkpoint %q not found", q)
}

// RestoreResult describes what Restore changed.
type RestoreResult struct {
	Restored []string `json:"restored,omitempty"`
	Removed  []string `json:"removed,omitempty"`
	// Kept lists files the checkpoint could not capture (too large, a
	// symlink, or unreadable); restore leaves them exactly as they are.
	Kept []string `json:"kept,omitempty"`
}

// Restore reverts the working tree to the exact state captured in cp without
// touching git history or secret files.
func (s *Store) Restore(ctx context.Context, g *gitx.Git, cp *Checkpoint) (*RestoreResult, error) {
	if g == nil || cp == nil {
		return nil, errors.New("invalid git repository or checkpoint")
	}
	if curHead := g.Head(ctx); curHead != cp.Head {
		return nil, fmt.Errorf("HEAD changed since checkpoint %s (saved %s, current %s); refusing to overwrite across commits",
			cp.ID, shortSHA(cp.Head), shortSHA(curHead))
	}
	rootAbs, err := filepath.Abs(g.Root)
	if err != nil {
		return nil, err
	}
	// safePath maps a repository-relative path to an absolute one that is
	// lexically inside the repository, outside .rorch/ and .git, and has no
	// symbolic link among its parent directories (checked again right before
	// each write or removal, since earlier steps change the tree).
	safePath := func(rel string) (string, error) {
		full, err := filepath.Abs(filepath.Join(rootAbs, filepath.FromSlash(rel)))
		if err != nil || (full != rootAbs && !strings.HasPrefix(full, rootAbs+string(filepath.Separator))) {
			return "", fmt.Errorf("path outside repository: %q", rel)
		}
		if reservedPath(rootAbs, full) {
			return "", fmt.Errorf("refusing to restore inside .rorch or .git: %q", rel)
		}
		if err := fsutil.NoSymlinkParents(rootAbs, full); err != nil {
			return "", fmt.Errorf("unsafe path %q: %w", rel, err)
		}
		return full, nil
	}
	// A checkpoint file is plain JSON under .rorch/ that anything able to
	// edit the project can rewrite: reject it whole, before changing
	// anything, if it names a path Create would never have recorded.
	for p := range cp.Files {
		if security.IsSecretPath(p) {
			continue
		}
		if _, err := safePath(p); err != nil {
			return nil, fmt.Errorf("checkpoint %s: %w", cp.ID, err)
		}
	}

	res := &RestoreResult{}
	skipped := make(map[string]bool, len(cp.Skipped))
	for _, p := range cp.Skipped {
		skipped[p] = true
		res.Kept = append(res.Kept, p)
	}
	st, err := g.Status(ctx)
	if err != nil {
		return nil, err
	}

	// 1. Clean up any dirty/untracked files that were NOT dirty at checkpoint time.
	var checkoutClean []string
	for _, c := range st {
		if isStorePath(c.Path) || security.IsSecretPath(c.Path) {
			continue
		}
		if _, inCP := cp.Files[c.Path]; inCP || skipped[c.Path] {
			continue
		}
		if c.Code == "??" {
			full, err := safePath(c.Path)
			if err != nil {
				return res, err
			}
			if rerr := os.Remove(full); rerr != nil && !os.IsNotExist(rerr) {
				return res, fmt.Errorf("remove %s: %w", c.Path, rerr)
			}
			res.Removed = append(res.Removed, c.Path)
		} else {
			checkoutClean = append(checkoutClean, c.Path)
		}
	}
	if len(checkoutClean) > 0 {
		args := append([]string{"checkout", "HEAD", "--"}, checkoutClean...)
		if _, err := g.Run(ctx, args...); err != nil {
			return res, fmt.Errorf("restore tracked files: %w", err)
		}
		res.Restored = append(res.Restored, checkoutClean...)
	}

	// 2. Reapply the exact file states saved in the checkpoint.
	paths := make([]string, 0, len(cp.Files))
	for p := range cp.Files {
		paths = append(paths, p)
	}
	sort.Strings(paths)
	for _, p := range paths {
		if security.IsSecretPath(p) || isStorePath(p) {
			continue
		}
		sf := cp.Files[p]
		full, err := safePath(p)
		if err != nil {
			return res, err
		}
		if !sf.Exists {
			if rerr := os.Remove(full); rerr != nil && !os.IsNotExist(rerr) {
				return res, fmt.Errorf("remove %s: %w", p, rerr)
			}
			res.Removed = append(res.Removed, p)
			continue
		}
		if err := os.MkdirAll(filepath.Dir(full), 0o755); err != nil {
			return res, err
		}
		// The checkpoint holds a regular file here; replace a symlink that
		// appeared since rather than writing through it.
		if fi, lerr := os.Lstat(full); lerr == nil && fi.Mode()&os.ModeSymlink != 0 {
			if rerr := os.Remove(full); rerr != nil {
				return res, fmt.Errorf("replace symlink %s: %w", p, rerr)
			}
		}
		mode := os.FileMode(sf.Mode)
		if mode == 0 {
			mode = 0o644
		}
		if err := os.WriteFile(full, sf.Content, mode); err != nil {
			return res, fmt.Errorf("restore %s: %w", p, err)
		}
		res.Restored = append(res.Restored, p)
	}
	sort.Strings(res.Restored)
	sort.Strings(res.Removed)
	sort.Strings(res.Kept)
	return res, nil
}

func (s *Store) prune() {
	all, err := s.List()
	if err != nil || len(all) <= maxCheckpoints {
		return
	}
	for _, old := range all[maxCheckpoints:] {
		// The ID comes from a file anything in the project can edit; only
		// delete names of the form Create generates.
		if !validID(old.ID) {
			continue
		}
		_ = os.Remove(filepath.Join(s.dir, old.ID+".json"))
	}
}

// validID reports whether id has the form store.NewID("cp") produces
// ("cp-" followed by letters, digits and dashes), so it is a single,
// harmless file name element.
func validID(id string) bool {
	if !strings.HasPrefix(id, "cp-") || len(id) == 3 || len(id) > 128 {
		return false
	}
	for _, r := range id[3:] {
		if !(r >= 'a' && r <= 'z' || r >= 'A' && r <= 'Z' || r >= '0' && r <= '9' || r == '-') {
			return false
		}
	}
	return true
}

// isStorePath reports whether a repository-relative (slash) path is the
// .rorch store or inside it. The comparison ignores case for
// case-insensitive file systems (Windows, macOS).
func isStorePath(rel string) bool {
	first, _, _ := strings.Cut(strings.TrimPrefix(filepath.ToSlash(rel), "./"), "/")
	return strings.EqualFold(first, ".rorch")
}

// reservedPath reports whether full (inside rootAbs) is in the .rorch store
// or in git's metadata (any ".git" element, which also covers nested
// repositories): restore never writes or deletes there. Besides the
// lexical check it resolves the parent directory, so a name spelled
// differently on a case-insensitive file system (or via an 8.3 short name
// on Windows) that lands in either place is caught too. The final element
// is not followed: a symbolic link there is replaced, never written
// through.
func reservedPath(rootAbs, full string) bool {
	rel, err := filepath.Rel(rootAbs, full)
	if err != nil {
		return true
	}
	if isStorePath(rel) {
		return true
	}
	for _, part := range strings.Split(filepath.ToSlash(rel), "/") {
		if strings.EqualFold(part, ".git") {
			return true
		}
	}
	parent := filepath.Dir(full)
	return fsutil.WithinRoot(filepath.Join(rootAbs, ".rorch"), parent) ||
		fsutil.WithinRoot(filepath.Join(rootAbs, ".git"), parent)
}

func shortSHA(s string) string {
	if len(s) > 10 {
		return s[:10]
	}
	return s
}
