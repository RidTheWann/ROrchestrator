// Package store defines the on-disk layout of a project's .rorch directory
// and shared helpers such as ID generation and retention pruning.
//
// Layout:
//
//	.rorch/config.toml      project configuration (optional)
//	.rorch/index.json       project index and map
//	.rorch/sessions/*.json  ROrchestrator sessions
//	.rorch/memory.json      project memory
//	.rorch/metrics.jsonl    usage metrics (append-only)
//	.rorch/runs/<id>/       per-run logs (redacted)
package store

import (
	"crypto/rand"
	"encoding/hex"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/fsutil"
)

// Dir returns the .rorch directory for a project root.
func Dir(root string) string { return filepath.Join(root, ".rorch") }

// Ensure creates the .rorch directory with a .gitignore that keeps local data
// out of version control (the config file may be committed deliberately).
func Ensure(root string) (created bool, err error) {
	d := Dir(root)
	if _, err := os.Stat(d); err == nil {
		return false, nil
	}
	if err := os.MkdirAll(d, 0o700); err != nil {
		return false, err
	}
	gi := "# ROrchestrator local data: never commit. Only config.toml may be shared.\n*\n!config.toml\n"
	if err := fsutil.AtomicWrite(filepath.Join(d, ".gitignore"), []byte(gi), 0o644); err != nil {
		return true, err
	}
	return true, nil
}

// Initialized reports whether .rorch exists.
func Initialized(root string) bool {
	st, err := os.Stat(Dir(root))
	return err == nil && st.IsDir()
}

// NewID returns a sortable, random identifier with a prefix, e.g.
// "run-20260101-150405-a1b2c3d4e5f6".
func NewID(prefix string) string {
	b := make([]byte, 6) // 48 bits: IDs made in the same second must not collide
	_, _ = rand.Read(b)
	return fmt.Sprintf("%s-%s-%s", prefix, time.Now().UTC().Format("20060102-150405"), hex.EncodeToString(b))
}

// RunDir returns (and creates) the log directory for a run.
func RunDir(root, runID string) (string, error) {
	if !validID(runID) {
		return "", fmt.Errorf("invalid run id %q", runID)
	}
	d := filepath.Join(Dir(root), "runs", runID)
	return d, os.MkdirAll(d, 0o700)
}

// PruneRuns deletes run directories older than retention. It only touches
// directories directly inside .rorch/runs whose names start with "run-".
func PruneRuns(root string, retentionDays int) (int, error) {
	if retentionDays <= 0 {
		return 0, nil
	}
	runs := filepath.Join(Dir(root), "runs")
	entries, err := os.ReadDir(runs)
	if err != nil {
		if os.IsNotExist(err) {
			return 0, nil
		}
		return 0, err
	}
	cutoff := time.Now().Add(-time.Duration(retentionDays) * 24 * time.Hour)
	n := 0
	for _, e := range entries {
		if !e.IsDir() || !strings.HasPrefix(e.Name(), "run-") {
			continue
		}
		info, err := e.Info()
		if err != nil || info.ModTime().After(cutoff) {
			continue
		}
		if err := os.RemoveAll(filepath.Join(runs, e.Name())); err == nil {
			n++
		}
	}
	return n, nil
}

// validID reports whether id is safe to use as a single path element.
func validID(id string) bool {
	if id == "" || len(id) > 128 {
		return false
	}
	for _, r := range id {
		if !(r >= 'a' && r <= 'z' || r >= 'A' && r <= 'Z' || r >= '0' && r <= '9' || r == '-' || r == '_' || r == '.') {
			return false
		}
	}
	return id != "." && id != ".."
}
