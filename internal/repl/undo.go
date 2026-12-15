package repl

import (
	"context"
	"fmt"
	"os"
	"path/filepath"
	"sort"
	"strings"

	"github.com/RidTheWann/ROrchestrator/internal/gitx"
	"github.com/RidTheWann/ROrchestrator/internal/orchestrator"
)

const maxUndoFileBytes = 2 << 20 // 2 MiB cap per pre-dirty file backup

type preTurnState struct {
	head       string
	dirtyBytes map[string][]byte // path -> exact pre-turn content for already-dirty files
	untracked  map[string]bool   // paths that were untracked before the turn
	deleted    map[string]bool   // tracked paths that were already deleted before the turn
	dirty      map[string]bool   // every path git reported as changed before the turn
}

type undoFileAction struct {
	path         string
	removeNew    bool   // file was created during the turn -> remove it
	restoreBytes []byte // file had pre-existing edits -> write exact bytes back
	hasBytes     bool
	gitCheckout  bool   // tracked clean file -> git checkout HEAD -- path
	restoreFile  string // backup copy to write back (no git)
	restoreLink  string // symbolic link target to recreate (no git)
}

// undoFromArenaBackup builds an undo for an arena apply from the backup the
// engine took before applying (copy isolation, no git needed).
func undoFromArenaBackup(root, task string, bk *orchestrator.ArenaBackup) *turnUndo {
	if bk == nil || len(bk.Files) == 0 {
		return nil
	}
	u := &turnUndo{root: root, task: task}
	for _, f := range bk.Files {
		switch {
		case !f.Existed:
			u.actions = append(u.actions, undoFileAction{path: f.Path, removeNew: true})
		case f.Link != "":
			u.actions = append(u.actions, undoFileAction{path: f.Path, restoreLink: f.Link})
		default:
			u.actions = append(u.actions, undoFileAction{path: f.Path, restoreFile: filepath.Join(bk.Dir, filepath.FromSlash(f.Path))})
		}
	}
	return u
}

type turnUndo struct {
	// root is set for an undo that needs no git (an arena apply in a
	// project without a repository); head is then unused.
	root    string
	head    string
	task    string
	actions []undoFileAction
	// kept lists files changed in the turn that undo leaves as they are,
	// because their pre-turn edits were too large to back up.
	kept []string
}

// capturePreTurn snapshots git HEAD and any pre-existing dirty file contents so
// `/undo` can accurately revert ONLY the edits made by the next turn.
func capturePreTurn(ctx context.Context, g *gitx.Git) *preTurnState {
	if g == nil {
		return nil
	}
	st, err := g.Status(ctx)
	if err != nil {
		return nil
	}
	ps := &preTurnState{
		head:       g.Head(ctx),
		dirtyBytes: map[string][]byte{},
		untracked:  map[string]bool{},
		deleted:    map[string]bool{},
		dirty:      map[string]bool{},
	}
	for _, c := range st {
		ps.dirty[c.Path] = true
		if c.Code == "??" {
			ps.untracked[c.Path] = true
		}
		if strings.Contains(c.Code, "D") {
			ps.deleted[c.Path] = true
		}
		full := filepath.Join(g.Root, filepath.FromSlash(c.Path))
		if info, err := os.Stat(full); err == nil && !info.IsDir() && info.Size() <= maxUndoFileBytes {
			if data, err := os.ReadFile(full); err == nil {
				ps.dirtyBytes[c.Path] = data
			}
		}
	}
	return ps
}

func buildTurnUndo(ctx context.Context, g *gitx.Git, pre *preTurnState, task string, changed []string) *turnUndo {
	if g == nil || pre == nil || len(changed) == 0 {
		return nil
	}
	if curHead := g.Head(ctx); curHead != pre.head {
		// HEAD moved (e.g. a commit occurred); do not synthesize a destructive undo.
		return nil
	}
	st, err := g.Status(ctx)
	if err != nil {
		return nil
	}
	nowUntracked := map[string]bool{}
	for _, c := range st {
		if c.Code == "??" {
			nowUntracked[c.Path] = true
		}
	}

	u := &turnUndo{head: pre.head, task: task}
	for _, p := range changed {
		if data, ok := pre.dirtyBytes[p]; ok {
			u.actions = append(u.actions, undoFileAction{path: p, restoreBytes: data, hasBytes: true})
			continue
		}
		if pre.dirty[p] && !pre.deleted[p] {
			// The user had edited this file before the turn but it was too
			// large (or unreadable) to back up. Resetting it to HEAD would
			// discard the user's own work, so leave it and say so.
			u.kept = append(u.kept, p)
			continue
		}
		if nowUntracked[p] && !pre.untracked[p] {
			u.actions = append(u.actions, undoFileAction{path: p, removeNew: true})
			continue
		}
		if pre.deleted[p] {
			u.actions = append(u.actions, undoFileAction{path: p, removeNew: true})
			continue
		}
		u.actions = append(u.actions, undoFileAction{path: p, gitCheckout: true})
	}
	if len(u.actions) == 0 && len(u.kept) == 0 {
		return nil
	}
	sort.Strings(u.kept)
	return u
}

func applyTurnUndo(ctx context.Context, g *gitx.Git, u *turnUndo) (restored []string, removed []string, err error) {
	if u == nil || (g == nil && u.root == "") {
		return nil, nil, fmt.Errorf("nothing to undo")
	}
	root := u.root
	if root == "" {
		if curHead := g.Head(ctx); curHead != u.head {
			return nil, nil, fmt.Errorf("HEAD changed since the last turn; refusing to undo automatically")
		}
		root = g.Root
	}
	rootAbs, err := filepath.Abs(root)
	if err != nil {
		return nil, nil, err
	}

	var checkoutPaths []string
	for _, act := range u.actions {
		full := filepath.Join(rootAbs, filepath.FromSlash(act.path))
		clean, err := filepath.Abs(full)
		if err != nil || (clean != rootAbs && !strings.HasPrefix(clean, rootAbs+string(filepath.Separator))) {
			return restored, removed, fmt.Errorf("refusing to touch path outside repository: %q", act.path)
		}
		switch {
		case act.removeNew:
			if rerr := os.Remove(clean); rerr != nil && !os.IsNotExist(rerr) {
				return restored, removed, fmt.Errorf("remove %s: %w", act.path, rerr)
			}
			removed = append(removed, act.path)
		case act.hasBytes:
			if merr := os.MkdirAll(filepath.Dir(clean), 0o755); merr != nil {
				return restored, removed, fmt.Errorf("restore %s: %w", act.path, merr)
			}
			if werr := os.WriteFile(clean, act.restoreBytes, 0o644); werr != nil {
				return restored, removed, fmt.Errorf("restore %s: %w", act.path, werr)
			}
			restored = append(restored, act.path)
		case act.restoreFile != "":
			data, rerr := os.ReadFile(act.restoreFile)
			if rerr != nil {
				return restored, removed, fmt.Errorf("restore %s: %w", act.path, rerr)
			}
			mode := os.FileMode(0o644)
			if fi, serr := os.Stat(act.restoreFile); serr == nil {
				mode = fi.Mode().Perm()
			}
			if merr := os.MkdirAll(filepath.Dir(clean), 0o755); merr != nil {
				return restored, removed, fmt.Errorf("restore %s: %w", act.path, merr)
			}
			_ = removeIfLink(clean)
			if werr := os.WriteFile(clean, data, mode); werr != nil {
				return restored, removed, fmt.Errorf("restore %s: %w", act.path, werr)
			}
			restored = append(restored, act.path)
		case act.restoreLink != "":
			if merr := os.MkdirAll(filepath.Dir(clean), 0o755); merr != nil {
				return restored, removed, fmt.Errorf("restore %s: %w", act.path, merr)
			}
			_ = os.Remove(clean)
			if lerr := os.Symlink(act.restoreLink, clean); lerr != nil {
				return restored, removed, fmt.Errorf("restore %s: %w", act.path, lerr)
			}
			restored = append(restored, act.path)
		case act.gitCheckout:
			checkoutPaths = append(checkoutPaths, act.path)
		}
	}

	if len(checkoutPaths) > 0 && g == nil {
		return restored, removed, fmt.Errorf("git is needed to restore %s", strings.Join(checkoutPaths, ", "))
	}
	if len(checkoutPaths) > 0 {
		args := append([]string{"checkout", "HEAD", "--"}, checkoutPaths...)
		if _, cerr := g.Run(ctx, args...); cerr != nil {
			return restored, removed, fmt.Errorf("git restore failed: %w", cerr)
		}
		restored = append(restored, checkoutPaths...)
	}
	return restored, removed, nil
}

// removeIfLink removes p when it is a symbolic link, so a restore writes a
// regular file instead of writing through the link.
func removeIfLink(p string) error {
	if fi, err := os.Lstat(p); err == nil && fi.Mode()&os.ModeSymlink != 0 {
		return os.Remove(p)
	}
	return nil
}
