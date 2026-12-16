package orchestrator

import (
	"context"
	"errors"
	"fmt"
	"io/fs"
	"os"
	"path"
	"path/filepath"
	"strings"
	"syscall"

	"github.com/RidTheWann/ROrchestrator/internal/fsutil"
	"github.com/RidTheWann/ROrchestrator/internal/security"
)

// maxLinkHops bounds how many symbolic links realPath follows.
const maxLinkHops = 255

// applyOp is one file of a candidate to bring into the project.
type applyOp struct {
	rel      string // slash-separated, as listed by the candidate
	src, dst string
	remove   bool        // the candidate deleted the file
	link     string      // when set: create a symbolic link with this target
	perm     os.FileMode // regular files
}

// applyTxn applies a candidate as one transaction: every file it replaces
// is saved first, and any failure restores the project as it was.
type applyTxn struct {
	rootAbs, rootReal string
	backup            *ArenaBackup
	ops               []applyOp
	// entries[i] is the saved original of ops[i].
	entries []ArenaBackupEntry
	applied int
	// madeDirs are directories the apply created, in creation order.
	madeDirs []string
}

// applyCandidate copies cand's changed files from its worktree or sandbox
// into the project. Paths are checked before anything is touched and again
// as each file is written (so a symbolic link created by the apply cannot
// redirect a later write); symbolic links must stay inside the project. The
// originals are saved in backupDir first and restored if any step fails, so
// the project is never left half-applied.
func (e *Engine) applyCandidate(ctx context.Context, cand CompeteCandidate, backupDir string) (*ArenaBackup, error) {
	if cand.WorkDir == "" {
		return nil, errors.New("candidate worktree or sandbox is no longer available")
	}
	if len(cand.ChangedFiles) == 0 {
		return nil, fmt.Errorf("%s made no file changes to apply", cand.Provider)
	}
	rootAbs, err := filepath.Abs(e.Root)
	if err != nil {
		return nil, err
	}
	workAbs, err := filepath.Abs(cand.WorkDir)
	if err != nil {
		return nil, err
	}
	rootReal, err := realPath(rootAbs)
	if err != nil {
		return nil, err
	}
	workReal, err := realPath(workAbs)
	if err != nil {
		return nil, err
	}
	tx := &applyTxn{rootAbs: rootAbs, rootReal: rootReal, backup: &ArenaBackup{Dir: backupDir}}
	for _, relPath := range cand.ChangedFiles {
		if security.IsSecretPath(relPath) {
			continue
		}
		op, skip, err := planApply(relPath, rootAbs, rootReal, workAbs, workReal)
		if err != nil {
			return nil, err
		}
		if !skip {
			tx.ops = append(tx.ops, op)
		}
	}
	if err := tx.saveOriginals(); err != nil {
		return nil, fmt.Errorf("back up project files before applying: %w", err)
	}
	if err := tx.run(ctx); err != nil {
		if rerr := tx.rollback(); rerr != nil {
			return tx.backup, fmt.Errorf("%w; restoring the project failed too (%v): the originals are in %s", err, rerr, backupDir)
		}
		return nil, fmt.Errorf("%w (the project was restored; nothing was applied)", err)
	}
	return tx.backup, nil
}

// planApply checks one changed path and decides what applying it means.
// skip is true for entries that are not applied (directories, special
// files).
func planApply(relPath, rootAbs, rootReal, workAbs, workReal string) (op applyOp, skip bool, err error) {
	rel, err := cleanRelPath(relPath)
	if err != nil {
		return op, false, err
	}
	src := filepath.Join(workAbs, filepath.FromSlash(rel))
	dst := filepath.Join(rootAbs, filepath.FromSlash(rel))
	if !parentInside(workAbs, workReal, src) {
		return op, false, fmt.Errorf("refusing %q: its folder leaves the candidate's worktree", relPath)
	}
	if !parentInside(rootAbs, rootReal, dst) {
		return op, false, fmt.Errorf("refusing %q: its folder leaves the project", relPath)
	}
	op = applyOp{rel: rel, src: src, dst: dst}
	// Lstat: a symlink in the worktree is copied as a link, never
	// followed, and a link in the project is replaced, not written through.
	info, err := os.Lstat(src)
	switch {
	case errors.Is(err, fs.ErrNotExist):
		op.remove = true
		return op, false, nil
	case err != nil:
		return op, false, err
	case info.IsDir():
		return op, true, nil
	case info.Mode()&os.ModeSymlink != 0:
		target, err := os.Readlink(src)
		if err != nil {
			return op, false, err
		}
		if err := checkLinkTarget(rootReal, dst, target); err != nil {
			return op, false, fmt.Errorf("refusing symbolic link %s -> %s: %w", rel, target, err)
		}
		op.link = target
		return op, false, nil
	case !info.Mode().IsRegular():
		return op, true, nil
	}
	op.perm = info.Mode().Perm()
	return op, false, nil
}

// saveOriginals records the project's version of every file the apply
// touches, copying regular files into the backup directory.
func (tx *applyTxn) saveOriginals() error {
	for _, op := range tx.ops {
		entry := ArenaBackupEntry{Path: op.rel}
		info, err := os.Lstat(op.dst)
		switch {
		case errors.Is(err, fs.ErrNotExist), isNotDir(err):
			// Nothing there to save.
		case err != nil:
			return err
		case info.Mode()&os.ModeSymlink != 0:
			link, err := os.Readlink(op.dst)
			if err != nil {
				return err
			}
			entry.Existed, entry.Link = true, link
		case !info.Mode().IsRegular():
			return fmt.Errorf("refusing to replace %s: not a regular file", op.rel)
		default:
			data, err := os.ReadFile(op.dst)
			if err != nil {
				return err
			}
			saved := filepath.Join(tx.backup.Dir, filepath.FromSlash(op.rel))
			if err := os.MkdirAll(filepath.Dir(saved), 0o700); err != nil {
				return err
			}
			if err := os.WriteFile(saved, data, 0o600); err != nil {
				return err
			}
			entry.Existed, entry.Mode = true, uint32(info.Mode().Perm())
		}
		tx.entries = append(tx.entries, entry)
	}
	tx.backup.Files = tx.entries
	return nil
}

// run applies the operations in order, then checks that no symbolic link
// the apply created (alone or chained with another) leads outside the
// project.
func (tx *applyTxn) run(ctx context.Context) error {
	for i, op := range tx.ops {
		if err := ctx.Err(); err != nil {
			return err
		}
		// Checked against the project as it is now: a link created
		// earlier in this apply must not redirect this write.
		if !parentInside(tx.rootAbs, tx.rootReal, op.dst) {
			return fmt.Errorf("refusing %q: its folder leaves the project", op.rel)
		}
		tx.applied = i + 1
		if err := tx.apply(op); err != nil {
			return fmt.Errorf("apply %s: %w", op.rel, err)
		}
	}
	for _, op := range tx.ops {
		if op.link == "" {
			continue
		}
		if p, err := realPath(op.dst); err != nil || !insideDir(tx.rootReal, p) {
			return fmt.Errorf("refusing symbolic link %s -> %s: it leads outside the project", op.rel, op.link)
		}
	}
	return nil
}

func (tx *applyTxn) apply(op applyOp) error {
	if op.remove {
		if err := removeIfPresent(op.dst); err != nil {
			return err
		}
		return nil
	}
	if err := tx.mkdirAll(filepath.Dir(op.dst)); err != nil {
		return err
	}
	if op.link != "" {
		if err := removeIfPresent(op.dst); err != nil {
			return err
		}
		if err := os.Symlink(op.link, op.dst); err != nil {
			return err
		}
		if p, err := realPath(op.dst); err != nil || !insideDir(tx.rootReal, p) {
			return fmt.Errorf("symbolic link -> %s leads outside the project", op.link)
		}
		return nil
	}
	data, err := os.ReadFile(op.src)
	if err != nil {
		return err
	}
	// Written to a temporary file and renamed over the destination: a
	// symbolic link there is replaced, never written through.
	return fsutil.AtomicWrite(op.dst, data, op.perm)
}

// mkdirAll creates dir and its missing parents, remembering which ones it
// created so a rollback can remove them.
func (tx *applyTxn) mkdirAll(dir string) error {
	var missing []string
	for d := dir; ; d = filepath.Dir(d) {
		if _, err := os.Lstat(d); err == nil {
			break
		} else if !errors.Is(err, fs.ErrNotExist) {
			return err
		}
		missing = append(missing, d)
		if filepath.Dir(d) == d || !insideDir(tx.rootAbs, filepath.Dir(d)) {
			break
		}
	}
	for i := len(missing) - 1; i >= 0; i-- {
		if err := os.Mkdir(missing[i], 0o755); err != nil && !errors.Is(err, fs.ErrExist) {
			return err
		}
		tx.madeDirs = append(tx.madeDirs, missing[i])
	}
	return nil
}

// rollback restores every file the apply may have touched, newest first,
// and removes the directories it created.
func (tx *applyTxn) rollback() error {
	var errs []string
	for i := tx.applied - 1; i >= 0; i-- {
		if err := tx.restore(tx.ops[i], tx.entries[i]); err != nil {
			errs = append(errs, fmt.Sprintf("%s: %v", tx.ops[i].rel, err))
		}
	}
	for i := len(tx.madeDirs) - 1; i >= 0; i-- {
		_ = os.Remove(tx.madeDirs[i]) // only if still empty
	}
	if len(errs) > 0 {
		return errors.New(strings.Join(errs, "; "))
	}
	return nil
}

func (tx *applyTxn) restore(op applyOp, entry ArenaBackupEntry) error {
	if !parentInside(tx.rootAbs, tx.rootReal, op.dst) {
		return errors.New("its folder now leads outside the project; not restored")
	}
	if !entry.Existed {
		if err := removeIfPresent(op.dst); err != nil {
			return err
		}
		return nil
	}
	if entry.Link != "" {
		if err := removeIfPresent(op.dst); err != nil {
			return err
		}
		if err := os.MkdirAll(filepath.Dir(op.dst), 0o755); err != nil {
			return err
		}
		return os.Symlink(entry.Link, op.dst)
	}
	data, err := os.ReadFile(filepath.Join(tx.backup.Dir, filepath.FromSlash(op.rel)))
	if err != nil {
		return err
	}
	if info, err := os.Lstat(op.dst); err == nil && info.IsDir() {
		return errors.New("a directory is in its place")
	}
	perm := os.FileMode(entry.Mode).Perm()
	if perm == 0 {
		perm = 0o644
	}
	return fsutil.AtomicWrite(op.dst, data, perm)
}

// cleanRelPath validates a candidate's changed path: relative, inside the
// tree, and naming a file (not the tree itself).
func cleanRelPath(p string) (string, error) {
	slash := filepath.ToSlash(p)
	c := path.Clean(slash)
	native := filepath.FromSlash(c)
	switch {
	case strings.TrimSpace(p) == "", c == ".":
		return "", fmt.Errorf("refusing empty path %q", p)
	case path.IsAbs(c), filepath.IsAbs(native), filepath.VolumeName(native) != "":
		return "", fmt.Errorf("refusing absolute path %q", p)
	case c == "..", strings.HasPrefix(c, "../"):
		return "", fmt.Errorf("refusing path outside the tree: %q", p)
	}
	return c, nil
}

// parentInside reports whether the folder of p is inside root, both as
// fsutil resolves it and following every symbolic link on the way (also
// dangling ones, which a write would follow).
func parentInside(rootAbs, rootReal, p string) bool {
	dir := filepath.Dir(p)
	if !fsutil.WithinRoot(rootAbs, dir) {
		return false
	}
	r, err := realPath(dir)
	return err == nil && insideDir(rootReal, r)
}

// checkLinkTarget refuses a symbolic link target that leads outside the
// project from the link's location dst.
func checkLinkTarget(rootReal, dst, target string) error {
	if target == "" {
		return errors.New("empty target")
	}
	if filepath.IsAbs(target) || filepath.VolumeName(target) != "" || os.IsPathSeparator(target[0]) {
		return errors.New("absolute targets are not applied (use a path relative to the link)")
	}
	resolved := filepath.Join(filepath.Dir(dst), target)
	r, err := realPath(resolved)
	if err != nil {
		return err
	}
	if !insideDir(rootReal, r) {
		return errors.New("it leads outside the project")
	}
	return nil
}

// insideDir reports whether p (already resolved) is root or below it.
func insideDir(root, p string) bool {
	rel, err := filepath.Rel(root, p)
	if err != nil {
		return false
	}
	return rel == "." || (rel != ".." && !strings.HasPrefix(rel, ".."+string(filepath.Separator)) && !filepath.IsAbs(rel))
}

// realPath resolves p the way the system does when a file is opened or
// created there: every symbolic link along the way is followed, including a
// dangling one (unlike filepath.EvalSymlinks, which fails on it), and the
// part that does not exist yet is appended as it is.
func realPath(p string) (string, error) {
	abs, err := filepath.Abs(p)
	if err != nil {
		return "", err
	}
	vol := filepath.VolumeName(abs)
	rest := splitPathElems(abs[len(vol):])
	cur := vol + string(filepath.Separator)
	hops := 0
	for len(rest) > 0 {
		c := rest[0]
		rest = rest[1:]
		switch c {
		case ".":
			continue
		case "..":
			cur = filepath.Dir(cur)
			continue
		}
		next := filepath.Join(cur, c)
		info, err := os.Lstat(next)
		if err != nil {
			if errors.Is(err, fs.ErrNotExist) || isNotDir(err) {
				// Nothing there (yet): the rest is taken as written.
				cur = next
				continue
			}
			return "", err
		}
		if info.Mode()&os.ModeSymlink == 0 {
			cur = next
			continue
		}
		if hops++; hops > maxLinkHops {
			return "", fmt.Errorf("%s: too many levels of symbolic links", p)
		}
		target, err := os.Readlink(next)
		if err != nil {
			return "", err
		}
		if tv := filepath.VolumeName(target); tv != "" {
			cur = tv + string(filepath.Separator)
			target = target[len(tv):]
		} else if target != "" && os.IsPathSeparator(target[0]) {
			cur = vol + string(filepath.Separator)
		}
		rest = append(splitPathElems(target), rest...)
	}
	return filepath.Clean(cur), nil
}

func splitPathElems(p string) []string {
	return strings.FieldsFunc(p, func(r rune) bool { return r == '/' || r == filepath.Separator })
}

// removeIfPresent removes the file or link at p, if there is one.
func removeIfPresent(p string) error {
	if err := os.Remove(p); err != nil && !errors.Is(err, fs.ErrNotExist) && !isNotDir(err) {
		return err
	}
	return nil
}

// isNotDir reports a path that runs through a regular file (ENOTDIR).
func isNotDir(err error) bool {
	return errors.Is(err, syscall.ENOTDIR)
}
