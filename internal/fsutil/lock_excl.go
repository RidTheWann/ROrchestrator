package fsutil

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"fmt"
	"os"
	"sync"
	"time"
)

// lockExcl is the portable fallback behind Lock on platforms without an OS
// file lock: the lock is held by exclusively creating path. A lock file
// older than stale is treated as abandoned by a crashed process and removed.
// The file records a random token so that release removes only the caller's
// own lock file, never one a later holder created; a failed removal of a
// stale file is not retried in a tight loop but waits like a held lock.
// Unlike the OS locks, two processes that see the same stale file at the
// same moment can still both take it over; stale should therefore be well
// above the longest time the lock is held.
func lockExcl(ctx context.Context, path string, wait, stale time.Duration) (func(), error) {
	var tb [8]byte
	_, _ = rand.Read(tb[:])
	content := hex.EncodeToString(tb[:]) + " " + ownerLine()
	deadline := time.Now().Add(wait)
	for {
		f, err := os.OpenFile(path, os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0o600)
		if err == nil {
			_, werr := f.WriteString(content)
			cerr := f.Close()
			if werr != nil || cerr != nil {
				_ = os.Remove(path)
				return nil, fmt.Errorf("lock %s: write: %v %v", path, werr, cerr)
			}
			var once sync.Once
			return func() {
				once.Do(func() {
					if b, err := os.ReadFile(path); err == nil && string(b) == content {
						_ = os.Remove(path)
					}
				})
			}, nil
		}
		if !os.IsExist(err) {
			// Some systems (Windows) report a directory in the way as
			// "is a directory" rather than "exists"; anything already at
			// path is treated as a held lock.
			if _, lerr := os.Lstat(path); lerr != nil {
				return nil, fmt.Errorf("lock %s: %w", path, err)
			}
		}
		if fi, serr := os.Stat(path); serr == nil && stale > 0 && time.Since(fi.ModTime()) > stale {
			if os.Remove(path) == nil {
				continue // retry at once; the next iteration creates the file
			}
		}
		if err := waitTurn(ctx, deadline, path); err != nil {
			return nil, err
		}
	}
}
