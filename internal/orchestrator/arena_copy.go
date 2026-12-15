package orchestrator

import (
	"context"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/config"
	"github.com/RidTheWann/ROrchestrator/internal/gitx"
	"github.com/RidTheWann/ROrchestrator/internal/security"
	"github.com/RidTheWann/ROrchestrator/internal/workspace"
)

// arenaSlot is one competitor's isolated working directory: a git worktree
// (git != nil) or a copy of the project (tree holds its initial snapshot).
type arenaSlot struct {
	provider string
	workDir  string
	branch   string
	git      *gitx.Git
	tree     workspace.Tree
}

// ArenaBackup records the project files an arena apply overwrote or
// removed (copy isolation), so the apply can be undone without git.
type ArenaBackup struct {
	Dir   string             `json:"dir"`
	Files []ArenaBackupEntry `json:"files"`
}

// ArenaBackupEntry is one file of an ArenaBackup.
type ArenaBackupEntry struct {
	Path string `json:"path"`
	// Existed is false for files the apply created (undo removes them).
	Existed bool `json:"existed"`
	// Link is set when the original was a symbolic link.
	Link string `json:"link,omitempty"`
}

// sandboxStale is the age after which leftover sandboxes (from a crash or
// an interactive session that never ended) are removed.
const sandboxStale = 7 * 24 * time.Hour

// arenaIsolation resolves the isolation mode for this arena.
func (e *Engine) arenaIsolation(ctx context.Context, want string) (string, error) {
	if want == "" {
		want = e.Cfg.Arena.Isolation
	}
	switch want {
	case "", config.ArenaAuto:
		if e.Git != nil && e.Git.Head(ctx) != "" {
			return config.ArenaWorktree, nil
		}
		return config.ArenaCopy, nil
	case config.ArenaWorktree, config.ArenaCopy:
		return want, nil
	}
	return "", fmt.Errorf("unknown arena isolation %q (use auto, worktree or copy)", want)
}

// arenaSandboxRoot is where copy sandboxes live: the user state directory,
// outside the project, so that git commands an agent runs in its sandbox
// can never reach the project's own repository.
func arenaSandboxRoot() (string, error) {
	d, err := config.UserStateDir()
	if err != nil {
		return "", err
	}
	return filepath.Join(d, "arena"), nil
}

func (e *Engine) copyOptions() workspace.Options {
	mb := e.Cfg.Arena.CopyMaxMB
	if mb <= 0 {
		mb = 2048
	}
	return workspace.Options{MaxBytes: int64(mb) << 20, MaxFiles: 200000}
}

// copySlots copies the project once per competitor. Both copies must match:
// a project edited while it was being copied would give the agents
// different starting points.
func (e *Engine) copySlots(ctx context.Context, rep *CompeteReport, targets []string) ([]arenaSlot, error) {
	root, err := arenaSandboxRoot()
	if err != nil {
		return nil, err
	}
	if err := os.MkdirAll(root, 0o700); err != nil {
		return nil, err
	}
	pruneSandboxes(root, rep.ArenaID)
	rep.sandboxRoot = root
	var slots []arenaSlot
	fail := func(err error) ([]arenaSlot, error) {
		for _, s := range slots {
			_ = removeSandbox(root, s.workDir)
		}
		return nil, err
	}
	for _, prov := range targets {
		if err := ctx.Err(); err != nil {
			return fail(err)
		}
		dir := filepath.Join(root, rep.ArenaID+"-"+prov)
		slots = append(slots, arenaSlot{provider: prov, workDir: dir})
		tree, skipped, err := workspace.Copy(e.Root, dir, e.copyOptions())
		if err != nil {
			if errors.Is(err, workspace.ErrTooLarge) {
				err = fmt.Errorf("%w (raise arena.copy_max_mb, or use a git repository with --isolation worktree)", err)
			}
			return fail(fmt.Errorf("copy project for %s: %w", prov, err))
		}
		slots[len(slots)-1].tree = tree
		if rep.dirBase == nil {
			rep.dirBase, rep.CopySkipped = tree, skipped
			continue
		}
		if d := workspace.Changed(rep.dirBase, tree); len(d) > 0 {
			return fail(fmt.Errorf("the project changed while the arena was copying it (%s); run the arena again", strings.Join(firstN(d, 5), ", ")))
		}
	}
	return slots, nil
}

// copyChanges finds what a competitor changed in its copy and renders the
// diff against the project.
func (e *Engine) copyChanges(s arenaSlot) (changed []string, diff string, err error) {
	after, err := workspace.Scan(s.workDir, workspace.Options{})
	if err != nil {
		return nil, "", err
	}
	changed = workspace.Changed(s.tree, after)
	var b strings.Builder
	for _, p := range changed {
		old := workspace.Side{Root: e.Root}
		if base, ok := s.tree[p]; !ok {
			old.Missing = true
		} else if cur, exists, cerr := workspace.EntryOf(e.Root, p); cerr != nil || !exists || !cur.Same(base) {
			old = workspace.Side{Unavailable: true, Note: "the original was changed in the project after the arena started"}
		}
		_, inNew := after[p]
		b.WriteString(workspace.Diff(p, old, workspace.Side{Root: s.workDir, Missing: !inNew}))
	}
	return changed, b.String(), nil
}

// copyConflicts lists cand's files that changed in the project since the
// arena copied it.
func copyConflicts(root string, base workspace.Tree, cand CompeteCandidate) ([]string, error) {
	var out []string
	for _, p := range cand.ChangedFiles {
		cur, exists, err := workspace.EntryOf(root, p)
		if err != nil {
			return nil, err
		}
		b, had := base[p]
		switch {
		case had != exists:
			out = append(out, p)
		case exists && !cur.Same(b):
			out = append(out, p)
		}
	}
	return out, nil
}

// backupBeforeApply saves the project files cand is about to overwrite or
// remove, and notes the files it will create.
func backupBeforeApply(root, sandboxRoot, arenaID string, cand CompeteCandidate) (*ArenaBackup, error) {
	dir := filepath.Join(sandboxRoot, arenaID+"-backup")
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return nil, err
	}
	bk := &ArenaBackup{Dir: dir}
	for _, p := range cand.ChangedFiles {
		if security.IsSecretPath(p) {
			continue
		}
		full := filepath.Join(root, filepath.FromSlash(p))
		info, err := os.Lstat(full)
		if errors.Is(err, os.ErrNotExist) {
			bk.Files = append(bk.Files, ArenaBackupEntry{Path: p})
			continue
		}
		if err != nil {
			return nil, err
		}
		if info.Mode()&os.ModeSymlink != 0 {
			link, err := os.Readlink(full)
			if err != nil {
				return nil, err
			}
			bk.Files = append(bk.Files, ArenaBackupEntry{Path: p, Existed: true, Link: link})
			continue
		}
		if !info.Mode().IsRegular() {
			return nil, fmt.Errorf("refusing to replace %s: not a regular file", p)
		}
		data, err := os.ReadFile(full)
		if err != nil {
			return nil, err
		}
		dst := filepath.Join(dir, filepath.FromSlash(p))
		if err := os.MkdirAll(filepath.Dir(dst), 0o700); err != nil {
			return nil, err
		}
		if err := os.WriteFile(dst, data, info.Mode().Perm()|0o600); err != nil {
			return nil, err
		}
		bk.Files = append(bk.Files, ArenaBackupEntry{Path: p, Existed: true})
	}
	return bk, nil
}

// removeSandbox deletes a copy sandbox, but only a directory directly below
// the arena sandbox root.
func removeSandbox(root, dir string) error {
	if root == "" || dir == "" || filepath.Dir(filepath.Clean(dir)) != filepath.Clean(root) {
		return fmt.Errorf("refusing to remove %q: not an arena sandbox", dir)
	}
	return os.RemoveAll(dir)
}

// pruneSandboxes removes arena sandboxes and backups older than
// sandboxStale (left behind by a crash or an unfinished session).
func pruneSandboxes(root, current string) {
	entries, err := os.ReadDir(root)
	if err != nil {
		return
	}
	for _, en := range entries {
		if !en.IsDir() || !strings.HasPrefix(en.Name(), "arena-") || strings.HasPrefix(en.Name(), current) {
			continue
		}
		info, err := en.Info()
		if err != nil || time.Since(info.ModTime()) < sandboxStale {
			continue
		}
		_ = removeSandbox(root, filepath.Join(root, en.Name()))
	}
}

// IsolationLabel describes an arena isolation mode for people.
func IsolationLabel(iso string) string {
	switch iso {
	case config.ArenaCopy:
		return "copies of the project folder (no git)"
	case config.ArenaWorktree:
		return "git worktrees"
	}
	return iso
}

// inArenaSandbox reports whether dir is an arena copy sandbox. A session
// that worked in one continues in the project itself: the sandbox is
// temporary and its applied changes live in the project.
func inArenaSandbox(dir string) bool {
	root, err := arenaSandboxRoot()
	if err != nil || dir == "" {
		return false
	}
	return filepath.Dir(filepath.Clean(dir)) == filepath.Clean(root)
}

func firstN(s []string, n int) []string {
	if len(s) > n {
		return s[:n]
	}
	return s
}
