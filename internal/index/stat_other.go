//go:build !linux && !darwin && !freebsd && !netbsd && !openbsd

package index

import "os"

type fileStatMeta struct {
	Inode uint64
	CTime int64
	Valid bool
}

func extractStatMeta(os.FileInfo) fileStatMeta {
	return fileStatMeta{}
}
