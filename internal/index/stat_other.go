//go:build !linux && !darwin && !freebsd && !netbsd && !openbsd && !windows

package index

import "os"

type fileStatMeta struct {
	Inode uint64
	CTime int64
	Valid bool
}

func extractStatMeta(os.FileInfo, string) fileStatMeta {
	return fileStatMeta{}
}
