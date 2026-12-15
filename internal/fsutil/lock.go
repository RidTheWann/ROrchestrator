package fsutil

import (
	"context"
	"errors"
	"fmt"
	"os"
	"strconv"
	"time"
)

// ErrLocked is returned when a lock is still held after the wait timeout.
var ErrLocked = errors.New("resource is locked by another ROrchestrator process")

// Lock acquires an advisory, cross-process lock by exclusively creating
// path (portable: no platform locking APIs). A lock file older than stale is
// considered abandoned by a crashed process and taken over. The returned
// function releases the lock.
func Lock(ctx context.Context, path string, wait, stale time.Duration) (func(), error) {
	deadline := time.Now().Add(wait)
	for {
		f, err := os.OpenFile(path, os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0o600)
		if err == nil {
			_, _ = f.WriteString(strconv.Itoa(os.Getpid()) + " " + time.Now().UTC().Format(time.RFC3339Nano) + "\n")
			_ = f.Close()
			return func() { _ = os.Remove(path) }, nil
		}
		if !os.IsExist(err) {
			return nil, fmt.Errorf("lock %s: %w", path, err)
		}
		if fi, serr := os.Stat(path); serr == nil && stale > 0 && time.Since(fi.ModTime()) > stale {
			// Abandoned by a crashed process: remove and retry at once.
			_ = os.Remove(path)
			continue
		}
		if time.Now().After(deadline) {
			return nil, fmt.Errorf("%w (%s)", ErrLocked, path)
		}
		select {
		case <-ctx.Done():
			return nil, ctx.Err()
		case <-time.After(15 * time.Millisecond):
		}
	}
}
