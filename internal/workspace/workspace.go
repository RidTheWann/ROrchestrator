// Package workspace isolates and compares project directories without git:
// it copies a project into a sandbox, records a content snapshot (SHA-256
// per file), finds the files that changed, and renders unified diffs. It is
// used by the Dual-Agent Arena when the project is not a git repository (or
// when copy isolation is chosen explicitly).
package workspace

import (
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"os"
	"path"
	"path/filepath"
	"sort"
	"strings"

	"github.com/RidTheWann/ROrchestrator/internal/fsutil"
	"github.com/RidTheWann/ROrchestrator/internal/security"
)

// Entry describes one file of a snapshot.
type Entry struct {
	Mode fs.FileMode `json:"mode"`
	Size int64       `json:"size"`
	// Hash is the SHA-256 of a regular file's content.
	Hash string `json:"hash,omitempty"`
	// Link is a symbolic link's target.
	Link string `json:"link,omitempty"`
}

// IsLink reports whether e is a symbolic link.
func (e Entry) IsLink() bool { return e.Mode&fs.ModeSymlink != 0 }

// Same reports whether two entries have the same type, content (or link
// target) and executable bit.
func (e Entry) Same(o Entry) bool {
	return e.Mode.Type() == o.Mode.Type() && e.Hash == o.Hash && e.Link == o.Link &&
		(e.Mode.Perm()&0o111 != 0) == (o.Mode.Perm()&0o111 != 0)
}

// Tree maps slash-separated relative paths to entries.
type Tree map[string]Entry

// Paths returns the tree's paths, sorted.
func (t Tree) Paths() []string {
	out := make([]string, 0, len(t))
	for p := range t {
		out = append(out, p)
	}
	sort.Strings(out)
	return out
}

// Options control which files are snapshotted or copied.
type Options struct {
	// Skip reports whether a path (slash-separated, relative) is left out;
	// for a directory its whole subtree is skipped. Nil uses DefaultSkip.
	Skip func(rel string, isDir bool) bool
	// MaxBytes and MaxFiles bound the regular files copied or scanned
	// (0 = no limit).
	MaxBytes int64
	MaxFiles int
}

// ErrTooLarge is returned when a project exceeds the configured limits.
var ErrTooLarge = errors.New("project too large to copy")

// skipDirs are dependency, cache and VCS directories: regenerable, often
// huge, and never part of an agent's answer.
var skipDirs = map[string]bool{
	".git": true, ".hg": true, ".svn": true, ".rorch": true,
	"node_modules": true, "bower_components": true, ".venv": true, "venv": true,
	"__pycache__": true, ".tox": true, ".mypy_cache": true, ".pytest_cache": true,
	".next": true, ".nuxt": true, ".gradle": true, ".cache": true, ".turbo": true,
	".terraform": true, "Pods": true,
}

// DefaultSkip leaves out VCS metadata, dependency and cache directories,
// and secret files (they are never handed to an agent's sandbox).
func DefaultSkip(rel string, isDir bool) bool {
	if isDir && skipDirs[path.Base(rel)] {
		return true
	}
	return security.IsSecretPath(rel)
}

func (o Options) skip(rel string, isDir bool) bool {
	if o.Skip != nil {
		return o.Skip(rel, isDir)
	}
	return DefaultSkip(rel, isDir)
}

type budget struct {
	o            Options
	bytes, files int64
}

func (b *budget) add(size int64) error {
	b.files++
	b.bytes += size
	if b.o.MaxFiles > 0 && b.files > int64(b.o.MaxFiles) {
		return fmt.Errorf("%w: more than %d files", ErrTooLarge, b.o.MaxFiles)
	}
	if b.o.MaxBytes > 0 && b.bytes > b.o.MaxBytes {
		return fmt.Errorf("%w: more than %d MiB", ErrTooLarge, b.o.MaxBytes>>20)
	}
	return nil
}

// Scan snapshots root.
func Scan(root string, o Options) (Tree, error) {
	t := Tree{}
	b := &budget{o: o}
	err := walk(root, o, func(rel, full string, info fs.FileInfo) error {
		e, err := entryOf(full, info)
		if err != nil {
			return err
		}
		if !e.IsLink() {
			if err := b.add(e.Size); err != nil {
				return err
			}
		}
		t[rel] = e
		return nil
	})
	return t, err
}

// EntryOf snapshots one path below root. ok is false when it does not exist.
func EntryOf(root, rel string) (Entry, bool, error) {
	full := filepath.Join(root, filepath.FromSlash(rel))
	info, err := os.Lstat(full)
	if errors.Is(err, fs.ErrNotExist) {
		return Entry{}, false, nil
	}
	if err != nil {
		return Entry{}, false, err
	}
	if !info.Mode().IsRegular() && info.Mode()&fs.ModeSymlink == 0 {
		return Entry{}, false, nil
	}
	e, err := entryOf(full, info)
	return e, err == nil, err
}

// Copy copies src into dst (which must not exist or be empty) and returns
// the snapshot of what was copied. Symbolic links are copied as links,
// never followed; a link whose target is absolute or leaves src is not
// copied (it is listed in skipped), so an agent cannot write through it
// into the original project. Besides a lexical check of each target, every
// copied link is finally resolved in dst against all the other copied links
// (see dropEscapingLinks), so chained links such as a/b/hop -> ../.. plus
// a/b/escape -> hop/.. cannot leave the copy either.
func Copy(src, dst string, o Options) (t Tree, skipped []string, err error) {
	srcAbs, err := filepath.Abs(src)
	if err != nil {
		return nil, nil, err
	}
	dstAbs, err := filepath.Abs(dst)
	if err != nil {
		return nil, nil, err
	}
	if within(srcAbs, dstAbs) && srcAbs != dstAbs {
		// Never copy the sandbox into itself.
		orig := o
		rel, _ := filepath.Rel(srcAbs, dstAbs)
		relSlash := filepath.ToSlash(rel)
		o.Skip = func(p string, isDir bool) bool {
			return p == relSlash || orig.skip(p, isDir)
		}
	}
	if err := os.MkdirAll(dstAbs, 0o755); err != nil {
		return nil, nil, err
	}
	t = Tree{}
	b := &budget{o: o}
	err = walk(srcAbs, o, func(rel, full string, info fs.FileInfo) error {
		target := filepath.Join(dstAbs, filepath.FromSlash(rel))
		if err := os.MkdirAll(filepath.Dir(target), 0o755); err != nil {
			return err
		}
		if info.Mode()&fs.ModeSymlink != 0 {
			link, err := os.Readlink(full)
			if err != nil {
				return err
			}
			if !linkStaysInside(rel, link) {
				skipped = append(skipped, rel)
				return nil
			}
			if err := os.Symlink(link, target); err != nil {
				// e.g. Windows without the symlink privilege.
				skipped = append(skipped, rel)
				return nil
			}
			t[rel] = Entry{Mode: info.Mode(), Link: link}
			return nil
		}
		if err := b.add(info.Size()); err != nil {
			return err
		}
		h, n, err := copyFile(full, target, info.Mode().Perm())
		if err != nil {
			return err
		}
		t[rel] = Entry{Mode: info.Mode(), Size: n, Hash: h}
		return nil
	})
	if err != nil {
		return nil, skipped, err
	}
	dropped, err := dropEscapingLinks(dstAbs, t)
	skipped = append(skipped, dropped...)
	if err != nil {
		return nil, skipped, err
	}
	sort.Strings(skipped)
	return t, skipped, nil
}

// dropEscapingLinks removes from dst (and from t) every copied symbolic link
// that, resolved with all the other copied links in place, points outside
// dst, and returns their paths. Removing a link can change where others
// resolve, so it repeats until a full pass removes nothing: every link left
// then stays inside dst.
func dropEscapingLinks(dst string, t Tree) ([]string, error) {
	var links []string
	for rel, e := range t {
		if e.IsLink() {
			links = append(links, rel)
		}
	}
	sort.Strings(links)
	var dropped []string
	for changed := true; changed; {
		changed = false
		kept := links[:0]
		for _, rel := range links {
			full := filepath.Join(dst, filepath.FromSlash(rel))
			if fsutil.WithinRoot(dst, full) {
				kept = append(kept, rel)
				continue
			}
			if err := os.Remove(full); err != nil && !errors.Is(err, fs.ErrNotExist) {
				return dropped, fmt.Errorf("remove escaping link %s: %w", rel, err)
			}
			delete(t, rel)
			dropped = append(dropped, rel)
			changed = true
		}
		links = kept
	}
	return dropped, nil
}

// Changed lists the paths added, modified or removed between two snapshots,
// sorted.
func Changed(before, after Tree) []string {
	var out []string
	for p, a := range after {
		if b, ok := before[p]; !ok || !b.Same(a) {
			out = append(out, p)
		}
	}
	for p := range before {
		if _, ok := after[p]; !ok {
			out = append(out, p)
		}
	}
	sort.Strings(out)
	return out
}

// walk visits regular files and symbolic links below root that o does not
// skip, in lexical order.
func walk(root string, o Options, fn func(rel, full string, info fs.FileInfo) error) error {
	return filepath.WalkDir(root, func(p string, d fs.DirEntry, err error) error {
		if err != nil {
			if p == root {
				return err
			}
			// An unreadable entry is left out rather than failing the copy.
			if d != nil && d.IsDir() {
				return filepath.SkipDir
			}
			return nil
		}
		if p == root {
			return nil
		}
		rel, err := filepath.Rel(root, p)
		if err != nil {
			return err
		}
		rel = filepath.ToSlash(rel)
		if d.IsDir() {
			if o.skip(rel, true) {
				return filepath.SkipDir
			}
			return nil
		}
		if o.skip(rel, false) {
			return nil
		}
		info, err := d.Info()
		if err != nil {
			return nil
		}
		if !info.Mode().IsRegular() && info.Mode()&fs.ModeSymlink == 0 {
			return nil // devices, sockets, pipes
		}
		return fn(rel, p, info)
	})
}

func entryOf(full string, info fs.FileInfo) (Entry, error) {
	e := Entry{Mode: info.Mode(), Size: info.Size()}
	if info.Mode()&fs.ModeSymlink != 0 {
		link, err := os.Readlink(full)
		if err != nil {
			return e, err
		}
		e.Link, e.Size = link, 0
		return e, nil
	}
	f, err := os.Open(full)
	if err != nil {
		return e, err
	}
	defer func() { _ = f.Close() }()
	h := sha256.New()
	n, err := io.Copy(h, f)
	if err != nil {
		return e, err
	}
	e.Size, e.Hash = n, hex.EncodeToString(h.Sum(nil))
	return e, nil
}

func copyFile(src, dst string, perm fs.FileMode) (string, int64, error) {
	in, err := os.Open(src)
	if err != nil {
		return "", 0, err
	}
	defer func() { _ = in.Close() }()
	out, err := os.OpenFile(dst, os.O_WRONLY|os.O_CREATE|os.O_EXCL, perm|0o600)
	if err != nil {
		return "", 0, err
	}
	h := sha256.New()
	n, err := io.Copy(io.MultiWriter(out, h), in)
	if cerr := out.Close(); err == nil {
		err = cerr
	}
	if err != nil {
		return "", 0, err
	}
	return hex.EncodeToString(h.Sum(nil)), n, nil
}

// linkStaysInside reports whether a relative link at rel resolves inside
// the copied tree.
func linkStaysInside(rel, link string) bool {
	if link == "" || filepath.IsAbs(link) || path.IsAbs(filepath.ToSlash(link)) || filepath.VolumeName(link) != "" {
		return false
	}
	resolved := path.Clean(path.Join(path.Dir(rel), filepath.ToSlash(link)))
	return resolved != ".." && !strings.HasPrefix(resolved, "../")
}

func within(root, p string) bool {
	return p == root || strings.HasPrefix(p, root+string(filepath.Separator))
}
