//go:build !windows

package fsutil

import (
	"errors"
	"io/fs"
	"syscall"
)

// isLink reports whether resolve must follow fi as a symbolic link.
func isLink(fi fs.FileInfo) bool { return fi.Mode()&fs.ModeSymlink != 0 }

// isNotDir reports whether err says a path component is not a directory.
func isNotDir(err error) bool { return errors.Is(err, syscall.ENOTDIR) }
