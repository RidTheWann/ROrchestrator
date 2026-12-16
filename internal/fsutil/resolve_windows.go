//go:build windows

package fsutil

import (
	"errors"
	"io/fs"
	"syscall"

	"golang.org/x/sys/windows"
)

// isLink reports whether resolve must follow fi as a symbolic link. Newer
// Go releases report directory junctions (mount points) as ModeIrregular
// rather than ModeSymlink; resolve tries os.Readlink on those too.
func isLink(fi fs.FileInfo) bool {
	return fi.Mode()&(fs.ModeSymlink|fs.ModeIrregular) != 0
}

// isNotDir reports whether err says a path component is not a directory or
// the name cannot exist.
func isNotDir(err error) bool {
	return errors.Is(err, syscall.ENOTDIR) || errors.Is(err, windows.ERROR_DIRECTORY) ||
		errors.Is(err, windows.ERROR_INVALID_NAME)
}
