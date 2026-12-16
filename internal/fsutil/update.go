package fsutil

import (
	"context"
	"errors"
	"io/fs"
	"time"
)

// ErrNoChange may be returned by an UpdateVersionedJSON callback to leave
// the stored document untouched; UpdateVersionedJSON then returns nil.
var ErrNoChange = errors.New("no change")

// UpdateVersionedJSON performs a locked read-modify-write of the versioned
// JSON document at path. It takes Lock(ctx, lockPath, wait, 0), reads the
// document with ReadVersionedJSON(path, schema, version, ...) into a fresh
// T, calls fn with it and the stored version (0 when the document does not
// exist yet, so fn can migrate older data), and, unless fn returns an
// error, writes it back with WriteVersionedJSONSum at version. A corrupt or
// unreadable document is reported without calling fn and is not
// overwritten. If fn returns ErrNoChange (or an error wrapping it) nothing is
// written and nil is returned; any other error from fn is returned as is.
//
// lockPath should be a dedicated file (for example path + ".lock") and not
// path itself, because the document is replaced by rename on every write.
func UpdateVersionedJSON[T any](ctx context.Context, path, lockPath, schema string, version int, wait time.Duration, fn func(v *T, storedVersion int) error) error {
	unlock, err := Lock(ctx, lockPath, wait, 0)
	if err != nil {
		return err
	}
	defer unlock()
	var v T
	stored, err := ReadVersionedJSON(path, schema, version, &v)
	if errors.Is(err, fs.ErrNotExist) {
		stored, err = 0, nil
	}
	if err != nil {
		return err
	}
	if err := fn(&v, stored); err != nil {
		if errors.Is(err, ErrNoChange) {
			return nil
		}
		return err
	}
	return WriteVersionedJSONSum(path, schema, version, v)
}
