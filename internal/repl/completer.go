package repl

import (
	"context"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/gitx"
	"github.com/RidTheWann/ROrchestrator/internal/index"
	"github.com/RidTheWann/ROrchestrator/internal/security"
	"github.com/RidTheWann/ROrchestrator/internal/session"
)

const maxCompletionResults = 24

// newCompleter returns a context-aware Tab completer supporting:
//   - slash commands and subcommands (including saved session IDs for /session resume)
//   - @file path mentions anywhere in a natural-language prompt
func (r *REPL) newCompleter() func(string) []string {
	return func(line string) []string {
		if strings.HasPrefix(line, "/") {
			return r.completeSlash(line)
		}
		return r.completeAtFile(line)
	}
}

func (r *REPL) completeSlash(line string) []string {
	lower := strings.ToLower(line)
	if strings.HasPrefix(lower, "/session resume ") {
		prefix := line[len("/session resume "):]
		sessions, err := session.Open(r.root).List()
		if err != nil {
			return nil
		}
		var out []string
		for _, s := range sessions {
			if strings.HasPrefix(s.ID, prefix) {
				out = append(out, "/session resume "+s.ID)
				if len(out) >= maxCompletionResults {
					break
				}
			}
		}
		return out
	}
	for _, sub := range []string{"/account use ", "/account status ", "/account default "} {
		if strings.HasPrefix(lower, sub) && r.engine != nil && r.engine.Accounts != nil {
			prefix := line[len(sub):]
			var out []string
			for _, a := range r.engine.Accounts.List() {
				if strings.HasPrefix(a.ID, prefix) {
					out = append(out, sub+a.ID)
				}
			}
			return out
		}
	}
	return SlashCommandCompletions(line)
}

// slashMenu returns the menu lines ("/command  description") shown below
// the composer while a slash command name is typed.
func slashMenu(prefix string) []string {
	lower := strings.ToLower(prefix)
	var out []string
	for _, c := range slashCommands {
		if strings.HasPrefix(c.cmd, lower) {
			out = append(out, fmt.Sprintf("%-12s %s", c.cmd, c.desc))
		}
	}
	return out
}

// completeAtFile expands `@path` mentions at the end of a prompt using the
// local project index (falling back to git ls-files). Secret paths are always
// excluded from completion suggestions.
func (r *REPL) completeAtFile(line string) []string {
	// Find the start of the active trailing whitespace-delimited token.
	lastSpace := strings.LastIndexAny(line, " \t")
	token := line[lastSpace+1:]
	if !strings.HasPrefix(token, "@") {
		return nil
	}
	query := strings.TrimPrefix(token, "@")
	prefixBase := line[:lastSpace+1] + "@"

	files := r.completionFiles()
	if len(files) == 0 {
		return nil
	}
	lowerQ := strings.ToLower(query)

	var prefixMatches, subMatches []string
	for _, f := range files {
		if security.IsSecretPath(f) {
			continue
		}
		lf := strings.ToLower(f)
		switch {
		case query == "" || strings.HasPrefix(lf, lowerQ):
			prefixMatches = append(prefixMatches, prefixBase+f)
		case strings.Contains(lf, lowerQ) || strings.HasPrefix(strings.ToLower(filepath.Base(f)), lowerQ):
			subMatches = append(subMatches, prefixBase+f)
		}
	}
	matches := append(prefixMatches, subMatches...)
	if len(matches) > maxCompletionResults {
		matches = matches[:maxCompletionResults]
	}
	return matches
}

// indexFileCache keeps the file list of the project index between Tab
// presses; it is reloaded only when index.json changes (mtime or size).
type indexFileCache struct {
	valid   bool
	modTime time.Time
	size    int64
	files   []string
}

// indexFiles returns the sorted paths of the project index, or nil when
// there is no usable index.
func (r *REPL) indexFiles() []string {
	fi, err := os.Stat(index.Path(r.root))
	if err != nil {
		r.idxCache = indexFileCache{}
		return nil
	}
	c := &r.idxCache
	if !c.valid || !c.modTime.Equal(fi.ModTime()) || c.size != fi.Size() {
		*c = indexFileCache{valid: true, modTime: fi.ModTime(), size: fi.Size()}
		if idx := index.Load(r.root); idx != nil && len(idx.Files) > 0 {
			c.files = idx.SortedPaths()
		}
	}
	return c.files
}

func (r *REPL) completionFiles() []string {
	if files := r.indexFiles(); len(files) > 0 {
		return files
	}
	if r.engine != nil && r.engine.Git != nil {
		ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
		defer cancel()
		if files, err := r.engine.Git.ListFiles(ctx); err == nil {
			return files
		}
	}
	if g, err := gitx.Open(context.Background(), r.root); err == nil {
		ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
		defer cancel()
		if files, err := g.ListFiles(ctx); err == nil {
			return files
		}
	}
	return nil
}
