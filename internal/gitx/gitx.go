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
// settings that make git run commands are switched off: the pager, the
// filesystem monitor, hooks (ROrchestrator never commits, so no hook is
// needed), a repository-chosen attributes file and submodule recursion
// (submodules have their own config). Filter drivers defined by the
// repository are neutralized per invocation (see filterGuard). Diffs also
// pass --no-textconv and --no-ext-diff.
var safeConfig = []string{
	"--no-pager",
	"-c", "core.quotepath=off",
	"-c", "core.fsmonitor=false",
	"-c", "core.hooksPath=" + os.DevNull,
	"-c", "core.attributesFile=" + os.DevNull,
	"-c", "submodule.recurse=false",
}

func gitEnv() []string {
	return append(os.Environ(), "GIT_TERMINAL_PROMPT=0", "GIT_OPTIONAL_LOCKS=0", "LC_ALL=C")
}

// execGit runs git with safeConfig followed by args.
func execGit(ctx context.Context, gp, dir string, env, args []string) (procexec.Result, error) {
	return procexec.Run(ctx, procexec.Spec{
		Path: gp, Args: append(append([]string{}, safeConfig...), args...), Dir: dir, Env: env,
		Timeout: 2 * time.Minute, KillGrace: 2 * time.Second, MaxStdout: 64 << 20,
	})
}

func run(ctx context.Context, dir string, args ...string) ([]byte, error) {
	gp, err := gitPath()
	if err != nil {
		return nil, err
	}
	env := gitEnv()
	guard, err := filterGuard(ctx, gp, dir, env)
	if err != nil {
		return nil, err
	}
	res, err := execGit(ctx, gp, dir, env, append(guard, args...))
	if err != nil {
		return nil, err
	}
	if res.ExitCode != 0 {
		return res.Stdout, fmt.Errorf("git %s: exit %d: %s", strings.Join(args, " "), res.ExitCode, strings.TrimSpace(security.Redact(string(res.Stderr))))
	}
	return res.Stdout, nil
}

// filterKeyPattern matches the filter driver settings that run commands.
const filterKeyPattern = `^filter\..*\.(clean|smudge|process)$`

// trustedConfigScope reports whether a config scope is outside the reach of
// an agent editing the repository: the user's and the system's own config,
// and -c / GIT_CONFIG_PARAMETERS given to this process.
func trustedConfigScope(scope string) bool {
	return scope == "system" || scope == "global" || scope == "command"
}

// filterGuard returns -c options that neutralize every filter driver
// command (filter.<name>.clean/smudge/process) the repository's own config
// (local or worktree scope, including files it includes) defines. Git runs
// these for paths a .gitattributes file maps to the driver, on status,
// diff, checkout and worktree add, and an agent can write both files. A
// setting the repository overrides falls back to the user's or system's
// value (so e.g. a global Git LFS setup keeps working), or to empty, which
// disables it; neutralized drivers are also made non-required. When git is
// too old to report config scopes (before 2.26), every driver is
// neutralized.
func filterGuard(ctx context.Context, gp, dir string, env []string) ([]string, error) {
	scoped := true
	res, err := execGit(ctx, gp, dir, env, []string{"config", "-z", "--show-scope", "--get-regexp", filterKeyPattern})
	if err == nil && res.ExitCode == 129 { // unknown option: no --show-scope
		scoped = false
		res, err = execGit(ctx, gp, dir, env, []string{"config", "-z", "--get-regexp", filterKeyPattern})
	}
	if err != nil {
		return nil, fmt.Errorf("inspect git filter config: %w", err)
	}
	switch res.ExitCode {
	case 0:
	case 1: // no filter drivers configured
		return nil, nil
	default:
		return nil, fmt.Errorf("inspect git filter config: exit %d: %s", res.ExitCode, strings.TrimSpace(security.Redact(string(res.Stderr))))
	}
	return filterOverrides(string(res.Stdout), scoped)
}

// filterOverrides builds the -c options for filterGuard from the output of
// git config -z [--show-scope] --get-regexp.
func filterOverrides(out string, scoped bool) ([]string, error) {
	type key struct{ name, v string }
	trusted := map[key]string{}
	untrusted := map[key]bool{}
	fields := strings.Split(out, "\x00")
	for i := 0; i < len(fields); i++ {
		scope := ""
		if scoped {
			scope = fields[i]
			i++
			if i >= len(fields) {
				break
			}
		}
		entry := fields[i]
		if entry == "" {
			continue
		}
		k, val, _ := strings.Cut(entry, "\n")
		dot := strings.LastIndexByte(k, '.')
		if !strings.HasPrefix(k, "filter.") || dot < len("filter.") {
			continue
		}
		kk := key{name: k[len("filter."):dot], v: k[dot+1:]}
		if scoped && trustedConfigScope(scope) {
			trusted[kk] = val
		} else {
			untrusted[kk] = true
		}
	}
	if len(untrusted) == 0 {
		return nil, nil
	}
	keys := make([]key, 0, len(untrusted))
	for k := range untrusted {
		keys = append(keys, k)
	}
	sort.Slice(keys, func(i, j int) bool {
		if keys[i].name != keys[j].name {
			return keys[i].name < keys[j].name
		}
		return keys[i].v < keys[j].v
	})
	var args []string
	done := map[string]bool{}
	for _, k := range keys {
		// "-c name=value" splits at the first '='; a driver name that
		// contains one (or a newline) cannot be overridden reliably.
		if strings.ContainsAny(k.name, "=\n") {
			return nil, fmt.Errorf("refusing to run git: the repository config defines filter driver %q, which cannot be neutralized", k.name)
		}
		args = append(args, "-c", "filter."+k.name+"."+k.v+"="+trusted[k])
		if !done[k.name] {
			done[k.name] = true
			args = append(args, "-c", "filter."+k.name+".required=false")
		}
	}
	return args, nil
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

// hashFile returns the content hash of a regular file, a hash of the target
// of a symbolic link (never followed), or "" for anything else (missing
// files, directories, and FIFOs or devices, whose reads could block forever).
func hashFile(p string) string {
	fi, err := os.Lstat(p)
	if err != nil {
		return ""
	}
	if fi.Mode()&os.ModeSymlink != 0 {
		target, err := os.Readlink(p)
		if err != nil {
			return ""
		}
		sum := sha256.Sum256([]byte("symlink\x00" + target))
		return hex.EncodeToString(sum[:])
	}
	if !fi.Mode().IsRegular() {
		return ""
	}
	f, err := openRegular(p, fi)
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

// openRegular opens p, which Lstat reported as the regular file fi, and
// checks that the file opened is still that file (not a FIFO or link swapped
// in meanwhile).
func openRegular(p string, fi os.FileInfo) (*os.File, error) {
	f, err := os.Open(p)
	if err != nil {
		return nil, err
	}
	if got, err := f.Stat(); err != nil || !got.Mode().IsRegular() || !os.SameFile(fi, got) {
		_ = f.Close()
		return nil, fmt.Errorf("%s changed while being read", p)
	}
	return f, nil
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
		out, err := g.Run(ctx, "diff", "--no-ext-diff", "--no-textconv", "--name-only", "--no-renames", "-z", s.Head, head)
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
	// Rename detection is forced on (whatever diff.renames says) so that a
	// secret file renamed to an innocuous name (.env -> notes.txt) shows up
	// as one section naming both paths, which stripSecretHunks drops as a
	// whole; as a deletion plus an addition, the addition would carry the
	// secret content under the new name.
	args := []string{"diff", "--no-color", "--no-ext-diff", "--no-textconv", "-M", base, "--"}
	safe := filterSecrets(paths)
	if len(paths) > 0 && len(safe) == 0 {
		return "", nil
	}
	st, stErr := g.Status(ctx)
	if len(paths) > 0 {
		// Secret paths stay in the pathspec, and every changed secret
		// path joins it, so that a rename from or to a secret file is
		// paired (and then dropped) rather than shown as a plain addition.
		args = append(args, paths...)
		for _, c := range st {
			if security.IsSecretPath(c.Path) {
				args = append(args, c.Path)
			}
		}
	}
	out, err := g.Run(ctx, args...)
	if err != nil {
		return "", err
	}
	diff := stripSecretHunks(string(out))
	if stErr != nil {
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
		content, size, err := readUntracked(full, fi)
		if err != nil || bytes.IndexByte(content, 0) >= 0 {
			continue
		}
		if size > maxUntrackedDiff {
			fmt.Fprintf(&b, "diff --git a/%s b/%s\nnew file (untracked, %d bytes, too large to include)\n", c.Path, c.Path, size)
			continue
		}
		fmt.Fprintf(&b, "diff --git a/%s b/%s\nnew file (untracked)\n--- /dev/null\n+++ b/%s\n", c.Path, c.Path, c.Path)
		for _, l := range strings.Split(strings.TrimRight(string(content), "\n"), "\n") {
			b.WriteString("+" + l + "\n")
		}
	}
	return b.String(), nil
}

// maxUntrackedDiff is the largest untracked file whose content Diff
// includes; larger files are listed by size only.
const maxUntrackedDiff = 200 << 10

// binarySniff is how much of a too-large file is read to tell text from
// binary (as git does, by looking for a NUL byte).
const binarySniff = 8000

// readUntracked returns the content of the regular file full (Lstat info
// fi) and its size. Only files up to maxUntrackedDiff are read whole; for
// larger ones just the first binarySniff bytes are returned, so a huge file
// is never loaded into memory.
func readUntracked(full string, fi os.FileInfo) ([]byte, int64, error) {
	f, err := openRegular(full, fi)
	if err != nil {
		return nil, 0, err
	}
	defer f.Close()
	limit := int64(maxUntrackedDiff)
	if fi.Size() > limit {
		limit = binarySniff
	}
	// Read one byte more than the limit to notice a file that grew.
	content, err := io.ReadAll(io.LimitReader(f, limit+1))
	if err != nil {
		return nil, 0, err
	}
	size := fi.Size()
	if int64(len(content)) > limit {
		content = content[:limit]
		if size <= maxUntrackedDiff {
			size = maxUntrackedDiff + 1 // grew past the limit while being read
		}
	} else if fi.Size() <= maxUntrackedDiff {
		size = int64(len(content))
	}
	return content, size, nil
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

// stripSecretHunks removes per-file diff sections for secret files. A
// section is dropped when any path it names (in its "diff --git" header,
// ---/+++ lines or rename/copy headers) is a secret path; paths with spaces
// and C-quoted paths (special characters) are decoded first.
func stripSecretHunks(diff string) string {
	if diff == "" {
		return diff
	}
	var b strings.Builder
	lines := strings.SplitAfter(diff, "\n")
	for i := 0; i < len(lines); {
		if !strings.HasPrefix(lines[i], "diff --git ") {
			b.WriteString(lines[i])
			i++
			continue
		}
		end := i + 1
		for end < len(lines) && !strings.HasPrefix(lines[end], "diff --git ") {
			end++
		}
		if sectionHasSecret(lines[i:end]) {
			b.WriteString(strings.TrimRight(lines[i], "\n") + "\n[secret file diff omitted]\n")
		} else {
			for _, l := range lines[i:end] {
				b.WriteString(l)
			}
		}
		i = end
	}
	return b.String()
}

// sectionHasSecret reports whether one file's section of a diff names a
// secret path.
func sectionHasSecret(sec []string) bool {
	for _, p := range diffHeaderPaths(strings.TrimSuffix(strings.TrimPrefix(sec[0], "diff --git "), "\n")) {
		if security.IsSecretPath(p) {
			return true
		}
	}
	for _, l := range sec[1:] {
		l = strings.TrimSuffix(l, "\n")
		if strings.HasPrefix(l, "@@") {
			break // hunk content follows; extended headers are over
		}
		var raw string
		switch {
		case strings.HasPrefix(l, "--- "), strings.HasPrefix(l, "+++ "):
			raw = strings.TrimSuffix(l[4:], "\t") // git adds a tab after names with spaces
			if raw == "/dev/null" {
				continue
			}
			raw = trimDiffPrefix(unquoteOrRaw(raw))
		case strings.HasPrefix(l, "rename from "), strings.HasPrefix(l, "rename to "),
			strings.HasPrefix(l, "copy from "), strings.HasPrefix(l, "copy to "):
			_, rest, _ := strings.Cut(l, " ")
			_, rest, _ = strings.Cut(rest, " ")
			raw = unquoteOrRaw(rest)
		default:
			continue
		}
		if security.IsSecretPath(raw) {
			return true
		}
	}
	return false
}

// diffHeaderPaths returns the candidate paths named by the rest of a
// "diff --git " header line. Unquoted names may contain spaces, so the
// header is ambiguous in general: every split at " b/" is returned, which
// is conservative for a secret check.
func diffHeaderPaths(rest string) []string {
	if strings.HasPrefix(rest, `"`) {
		a, tail, ok := cUnquote(rest)
		if !ok {
			return nil
		}
		tail = strings.TrimPrefix(tail, " ")
		bp := unquoteOrRaw(tail)
		return []string{trimDiffPrefix(a), trimDiffPrefix(bp)}
	}
	var out []string
	// "a/<name> b/<name>": an unquoted a-name followed by a quoted b-name.
	if i := strings.Index(rest, ` "`); i >= 0 {
		if bp, tail, ok := cUnquote(rest[i+1:]); ok && tail == "" {
			out = append(out, trimDiffPrefix(rest[:i]), trimDiffPrefix(bp))
		}
	}
	for i := 0; ; {
		j := strings.Index(rest[i:], " b/")
		if j < 0 {
			break
		}
		j += i
		out = append(out, trimDiffPrefix(rest[:j]), rest[j+3:])
		i = j + 1
	}
	if len(out) == 0 {
		out = append(out, trimDiffPrefix(rest))
	}
	return out
}

func trimDiffPrefix(p string) string {
	if strings.HasPrefix(p, "a/") || strings.HasPrefix(p, "b/") {
		return p[2:]
	}
	return p
}

// unquoteOrRaw decodes s when it is a complete C-quoted string, else returns
// it unchanged.
func unquoteOrRaw(s string) string {
	if u, tail, ok := cUnquote(s); ok && tail == "" {
		return u
	}
	return s
}

// cUnquote decodes the C-style quoted string git writes for names with
// special characters ("a/\303\251.env"), returning the decoded value and the
// text after the closing quote.
func cUnquote(s string) (string, string, bool) {
	if !strings.HasPrefix(s, `"`) {
		return "", s, false
	}
	var b []byte
	for i := 1; i < len(s); i++ {
		c := s[i]
		switch c {
		case '"':
			return string(b), s[i+1:], true
		case '\\':
			i++
			if i >= len(s) {
				return "", s, false
			}
			switch e := s[i]; e {
			case 'a':
				b = append(b, '\a')
			case 'b':
				b = append(b, '\b')
			case 'f':
				b = append(b, '\f')
			case 'n':
				b = append(b, '\n')
			case 'r':
				b = append(b, '\r')
			case 't':
				b = append(b, '\t')
			case 'v':
				b = append(b, '\v')
			case '0', '1', '2', '3':
				if i+2 >= len(s) || !isOctal(s[i+1]) || !isOctal(s[i+2]) {
					return "", s, false
				}
				b = append(b, (e-'0')<<6|(s[i+1]-'0')<<3|(s[i+2]-'0'))
				i += 2
			default:
				b = append(b, e) // \\ and \"
			}
		default:
			b = append(b, c)
		}
	}
	return "", s, false
}

func isOctal(c byte) bool { return c >= '0' && c <= '7' }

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
