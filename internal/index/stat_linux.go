//go:build linux

package index

import (
	"os"
	"syscall"
)

type fileStatMeta struct {
	Inode uint64
	CTime int64
	Valid bool
}

func extractStatMeta(info os.FileInfo, _ string) fileStatMeta {
	st, ok := info.Sys().(*syscall.Stat_t)
	if !ok || st == nil {
		return fileStatMeta{}
	}
	return fileStatMeta{
		Inode: st.Ino,
		CTime: st.Ctim.Nano(),
		Valid: true,
	}
}
