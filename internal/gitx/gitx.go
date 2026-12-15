// Package gitx wraps the git CLI for state capture, change detection, diffs
// and worktree isolation. All invocations use argv (no shell) and disable
// interactive prompts.
package gitx

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"sort"
	"strings"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/procexec"
	"github.com/RidTheWann/ROrchestrator/internal/security"
)

// ErrNotRepo is returned when a directory is not inside a git work tree.
var ErrNotRepo = errors.New("not a git repository")

// Git runs git commands in a repository.
type Git struct {
	Root string
	path string
}

func gitPath() (string, error) {
	p, err := exec.LookPath("git")
	if err != nil {
		return "", fmt.Errorf("git not found on PATH: %w", err)
	}
	return p, nil
}

// safeConfig is passed to every git invocation. The repository's own
// .git/config and hooks are writable by an agent that can edit files, so
// settings that make git run commands are switched off: the filesystem
// monitor and hooks (ROrchestrator never commits, so no hook is needed).
// Diffs also pass --no-textconv and --no-ext-diff.
var safeConfig = []string{
	"-c", "core.quotepath=off",
	"-c", "core.fsmonitor=false",
	"-c", "core.hooksPath=" + os.DevNull,
}

func run(ctx context.Context, dir string, args ...string) ([]byte, error) {
	gp, err := gitPath()
	if err != nil {
		return nil, err
	}
	env := append(os.Environ(), "GIT_TERMINAL_PROMPT=0", "GIT_OPTIONAL_LOCKS=0", "LC_ALL=C")
	res, err := procexec.Run(ctx, procexec.Spec{
		Path: gp, Args: append(append([]string{}, safeConfig...), args...), Dir: dir, Env: env,
		Timeout: 2 * time.Minute, KillGrace: 2 * time.Second, MaxStdout: 64 << 20,
	})
	if err != nil {
		return nil, err
	}
	if res.ExitCode != 0 {
		return res.Stdout, fmt.Errorf("git %s: exit %d: %s", strings.Join(args, " "), res.ExitCode, strings.TrimSpace(security.Redact(string(res.Stderr))))
	}
	return res.Stdout, nil
}

// Open finds the repository containing dir.
func Open(ctx context.Context, dir string) (*Git, error) {
	out, err := run(ctx, dir, "rev-parse", "--show-toplevel")
	if err != nil {
		return nil, fmt.Errorf("%w: %v", ErrNotRepo, err)
	}
	gp, _ := gitPath()
	return &Git{Root: filepath.Clean(strings.TrimSpace(string(out))), path: gp}, nil
}

// Run executes git in the repository root.
func (g *Git) Run(ctx context.Context, args ...string) ([]byte, error) {
	return run(ctx, g.Root, args...)
}

// Head returns the HEAD commit, or "" for a repository without commits.
func (g *Git) Head(ctx context.Context) string {
	out, err := g.Run(ctx, "rev-parse", "--verify", "-q", "HEAD")
	if err != nil {
		return ""
	}
	return strings.TrimSpace(string(out))
}

// Branch returns the current branch name ("" when detached).
func (g *Git) Branch(ctx context.Context) string {
	out, err := g.Run(ctx, "symbolic-ref", "--short", "-q", "HEAD")
	if err != nil {
		return ""
	}
	return strings.TrimSpace(string(out))
}

// RemoteURL returns the origin URL with any embedded credentials redacted.
func (g *Git) RemoteURL(ctx context.Context) string {
	out, err := g.Run(ctx, "config", "--get", "remote.origin.url")
	if err != nil {
		return ""
	}
	return security.Redact(strings.TrimSpace(string(out)))
}

// ListFiles returns tracked and untracked-but-not-ignored files, honouring
// .gitignore, .git/info/exclude and the global excludes file exactly as git
// does.
func (g *Git) ListFiles(ctx context.Context) ([]string, error) {
	out, err := g.Run(ctx, "ls-files", "-z", "--cached", "--others", "--exclude-standard")
	if err != nil {
		return nil, err
	}
	seen := map[string]bool{}
	var files []string
	for _, f := range bytes.Split(out, []byte{0}) {
		s := string(f)
		if s == "" || seen[s] {
			continue
		}
		seen[s] = true
		files = append(files, s)
	}
	sort.Strings(files)
	return files, nil
}

// Change is one entry from git status.
type Change struct {
	Path string `json:"path"`
	Code string `json:"code"` // two-letter porcelain status, e.g. " M", "??"
}

// Status returns the porcelain status, including untracked files.
func (g *Git) Status(ctx context.Context) ([]Change, error) {
	// --no-renames reports a rename as a deletion and an addition, so both
	// paths count as changed.
	out, err := g.Run(ctx, "status", "--porcelain=v1", "-z", "--untracked-files=all", "--no-renames")
	if err != nil {
		return nil, err
	}
	var changes []Change
	parts := bytes.Split(out, []byte{0})
	for i := 0; i < len(parts); i++ {
		p := string(parts[i])
		if len(p) < 4 {
			continue
		}
		c := Change{Code: p[:2], Path: p[3:]}
		if c.Code[0] == 'R' || c.Code[0] == 'C' {
			i++ // the next field is the original path
		}
		changes = append(changes, c)
	}
	return changes, nil
}

// Snapshot captures the working tree state before an agent runs, so that
// changes made by the agent can be distinguished from pre-existing edits.
type Snapshot struct {
	Head  string            `json:"head"`
	Dirty map[string]string `json:"dirty"` // path -> content hash ("" if deleted)
	Taken time.Time         `json:"taken"`
}

// TakeSnapshot records HEAD and the content hash of every dirty file.
func (g *Git) TakeSnapshot(ctx context.Context) (*Snapshot, error) {
	st, err := g.Status(ctx)
	if err != nil {
		return nil, err
	}
	s := &Snapshot{Head: g.Head(ctx), Dirty: map[string]string{}, Taken: time.Now()}
	for _, c := range st {
		s.Dirty[c.Path] = hashFile(filepath.Join(g.Root, c.Path))
	}
	return s, nil
}

func hashFile(p string) string {
	f, err := os.Open(p)
	if err != nil {
		return ""
	}
	defer f.Close()
	h := sha256.New()
	if _, err := io.Copy(h, f); err != nil {
		return ""
	}
	return hex.EncodeToString(h.Sum(nil))
}

// ChangedSince returns paths modified after the snapshot was taken: files
// newly dirty, dirty files whose content changed, files reverted to clean, and
// files touched by commits made since the snapshot.
func (g *Git) ChangedSince(ctx context.Context, s *Snapshot) ([]string, error) {
	st, err := g.Status(ctx)
	if err != nil {
		return nil, err
	}
	changed := map[string]bool{}
	now := map[string]bool{}
	for _, c := range st {
		now[c.Path] = true
		before, wasDirty := s.Dirty[c.Path]
		if !wasDirty || before != hashFile(filepath.Join(g.Root, c.Path)) {
			changed[c.Path] = true
		}
	}
	for p := range s.Dirty {
		if !now[p] {
			changed[p] = true
		}
	}
	if head := g.Head(ctx); head != s.Head && s.Head != "" && head != "" {
		out, err := g.Run(ctx, "diff", "--name-only", "--no-renames", "-z", s.Head, head)
		if err == nil {
			for _, f := range bytes.Split(out, []byte{0}) {
				if len(f) > 0 {
					changed[string(f)] = true
				}
			}
		}
	}
	paths := make([]string, 0, len(changed))
	for p := range changed {
		paths = append(paths, p)
	}
	sort.Strings(paths)
	return paths, nil
}

// Diff returns the diff of the working tree against base (default HEAD),
// restricted to paths when given. Untracked files are included as new-file
// diffs. Secret files are excluded entirely.
func (g *Git) Diff(ctx context.Context, base string, paths []string) (string, error) {
	if base == "" {
		base = "HEAD"
		if g.Head(ctx) == "" {
			// No commits yet: diff against the empty tree.
			base = g.emptyTree(ctx)
		}
	}
	args := []string{"diff", "--no-color", "--no-ext-diff", "--no-textconv", base, "--"}
	safe := filterSecrets(paths)
	if len(paths) > 0 && len(safe) == 0 {
		return "", nil
	}
	args = append(args, safe...)
	out, err := g.Run(ctx, args...)
	if err != nil {
		return "", err
	}
	diff := stripSecretHunks(string(out))
	st, err := g.Status(ctx)
	if err != nil {
		return diff, nil
	}
	want := map[string]bool{}
	for _, p := range safe {
		want[p] = true
	}
	var b strings.Builder
	b.WriteString(diff)
	for _, c := range st {
		if c.Code != "??" || security.IsSecretPath(c.Path) || (len(want) > 0 && !want[c.Path]) {
			continue
		}
		full := filepath.Join(g.Root, c.Path)
		// Lstat, not Stat: an untracked symlink (notes.txt -> .env) must not
		// pull the target's contents into a diff shown to another model.
		fi, err := os.Lstat(full)
		if err != nil {
			continue
		}
		if fi.Mode()&os.ModeSymlink != 0 {
			fmt.Fprintf(&b, "diff --git a/%s b/%s\nnew file (untracked symlink, target not included)\n", c.Path, c.Path)
			continue
		}
		if !fi.Mode().IsRegular() {
			continue
		}
		content, err := os.ReadFile(full)
		if err != nil || bytes.IndexByte(content, 0) >= 0 {
			continue
		}
		if len(content) > 200<<10 {
			fmt.Fprintf(&b, "diff --git a/%s b/%s\nnew file (untracked, %d bytes, too large to include)\n", c.Path, c.Path, len(content))
			continue
		}
		fmt.Fprintf(&b, "diff --git a/%s b/%s\nnew file (untracked)\n--- /dev/null\n+++ b/%s\n", c.Path, c.Path, c.Path)
		for _, l := range strings.Split(strings.TrimRight(string(content), "\n"), "\n") {
			b.WriteString("+" + l + "\n")
		}
	}
	return b.String(), nil
}

// Empty tree object ids for the two object formats git supports.
const (
	emptyTreeSHA1   = "4b825dc642cb6eb9a060e54bf8d69288fbee4904"
	emptyTreeSHA256 = "6ef19b41225c5369f1c104d45d8d85efa9b057b53b14b4b9b939dd74decc5321"
)

// emptyTree returns the empty tree id for the repository's object format.
func (g *Git) emptyTree(ctx context.Context) string {
	out, err := g.Run(ctx, "rev-parse", "--show-object-format")
	if err == nil && strings.TrimSpace(string(out)) == "sha256" {
		return emptyTreeSHA256
	}
	return emptyTreeSHA1
}

func filterSecrets(paths []string) []string {
	var out []string
	for _, p := range paths {
		if !security.IsSecretPath(p) {
			out = append(out, p)
		}
	}
	return out
}

// stripSecretHunks removes per-file diff sections for secret files.
func stripSecretHunks(diff string) string {
	if diff == "" {
		return diff
	}
	var b strings.Builder
	skip := false
	for _, l := range strings.SplitAfter(diff, "\n") {
		if strings.HasPrefix(l, "diff --git ") {
			fields := strings.Fields(l)
			skip = len(fields) >= 4 && security.IsSecretPath(strings.TrimPrefix(fields[3], "b/"))
			if skip {
				b.WriteString(strings.TrimRight(l, "\n") + "\n[secret file diff omitted]\n")
			}
		}
		if !skip {
			b.WriteString(l)
		}
	}
	return b.String()
}

// AddWorktree creates an isolated worktree at dir on a new branch.
func (g *Git) AddWorktree(ctx context.Context, dir, branch string) error {
	if g.Head(ctx) == "" {
		return errors.New("worktree isolation requires at least one commit")
	}
	_, err := g.Run(ctx, "worktree", "add", "-b", branch, dir, "HEAD")
	return err
}

// RemoveWorktree removes a worktree created by AddWorktree (only if clean).
func (g *Git) RemoveWorktree(ctx context.Context, dir string) error {
	_, err := g.Run(ctx, "worktree", "remove", dir)
	return err
}

// ForceRemoveWorktree forcibly removes an ephemeral arena worktree created by
// ROrchestrator and prunes stale worktree metadata.
func (g *Git) ForceRemoveWorktree(ctx context.Context, dir string) error {
	_, err := g.Run(ctx, "worktree", "remove", "--force", dir)
	if err != nil {
		_ = os.RemoveAll(dir)
		_, _ = g.Run(ctx, "worktree", "prune")
	}
	return nil
}

// DeleteBranch removes an ephemeral local branch created for an arena run
// (only branches prefixed with "rorch/" are permitted).
func (g *Git) DeleteBranch(ctx context.Context, branch string) error {
	if !strings.HasPrefix(branch, "rorch/") {
		return fmt.Errorf("refusing to delete non-ephemeral branch %q", branch)
	}
	_, err := g.Run(ctx, "branch", "-D", branch)
	return err
}
