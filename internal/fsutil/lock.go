package fsutil

import (
	"context"
	"errors"
	"fmt"
	"os"
	"strconv"
	"sync"
	"time"
)

// ErrLocked is returned when a lock is still held after the wait timeout.
var ErrLocked = errors.New("resource is locked by another ROrchestrator process")

// lockPoll is how often a held lock is retried while waiting.
const lockPoll = 15 * time.Millisecond

// Lock acquires an exclusive, advisory, cross-process lock on path, waiting
// up to wait (and no longer than ctx allows) while another holder has it.
// It returns ErrLocked (wrapped) when the lock is still held after wait. The
// returned function releases the lock; calling it more than once is safe.
//
// On Unix (flock) and Windows (LockFileEx) the lock is an operating-system
// lock on an open file descriptor of path: the kernel releases it when the
// holder exits or crashes, so an abandoned lock never needs to be detected
// and stale is ignored (it is kept for compatibility). Each call opens its own
// descriptor, so goroutines of one process exclude each other too. The lock
// file is created if needed and deliberately left in place on release:
// removing it while another process has it open (and is about to lock it)
// would let a third process lock a new file at the same path and break
// mutual exclusion. Its content (the holder's PID and the time) is
// informational only.
//
// On platforms without such a lock (neither Unix with flock nor Windows)
// Lock falls back to exclusively creating path, taking over a lock file
// older than stale; see lockExcl.
func Lock(ctx context.Context, path string, wait, stale time.Duration) (func(), error) {
	if !haveOSLock {
		return lockExcl(ctx, path, wait, stale)
	}
	f, err := os.OpenFile(path, os.O_CREATE|os.O_RDWR, 0o600)
	if err != nil {
		return nil, fmt.Errorf("lock %s: %w", path, err)
	}
	deadline := time.Now().Add(wait)
	for {
		ok, err := tryLockFile(f)
		if err != nil {
			_ = f.Close()
			return nil, fmt.Errorf("lock %s: %w", path, err)
		}
		if ok {
			// Informational only; the OS lock is what excludes others.
			if f.Truncate(0) == nil {
				_, _ = f.WriteAt([]byte(ownerLine()), 0)
			}
			var once sync.Once
			return func() {
				once.Do(func() {
					_ = unlockFile(f)
					_ = f.Close()
				})
			}, nil
		}
		if err := waitTurn(ctx, deadline, path); err != nil {
			_ = f.Close()
			return nil, err
		}
	}
}

// waitTurn sleeps until the next attempt. It returns ErrLocked once the
// deadline has passed and ctx's error when ctx ends first.
func waitTurn(ctx context.Context, deadline time.Time, path string) error {
	remaining := time.Until(deadline)
	if remaining <= 0 {
		return fmt.Errorf("%w (%s)", ErrLocked, path)
	}
	d := lockPoll
	if remaining < d {
		d = remaining
	}
	t := time.NewTimer(d)
	defer t.Stop()
	select {
	case <-ctx.Done():
		return ctx.Err()
	case <-t.C:
		return nil
	}
}

func ownerLine() string {
	return strconv.Itoa(os.Getpid()) + " " + time.Now().UTC().Format(time.RFC3339Nano) + "\n"
}
