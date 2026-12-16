//go:build windows

package index

import (
	"os"
	"unsafe"

	"golang.org/x/sys/windows"
)

type fileStatMeta struct {
	Inode uint64
	CTime int64
	Valid bool
}

// fileBasicInfo mirrors FILE_BASIC_INFO.
type fileBasicInfo struct {
	CreationTime   int64
	LastAccessTime int64
	LastWriteTime  int64
	ChangeTime     int64
	FileAttributes uint32
	_              uint32
}

// extractStatMeta reads the NTFS file index (the inode equivalent) and the
// change time, which, as on Unix, moves when a file is rewritten even if
// its modification time is set back. os.Stat exposes neither, so the file
// is opened for attribute access only (no read, no sharing restrictions).
func extractStatMeta(_ os.FileInfo, path string) fileStatMeta {
	p, err := windows.UTF16PtrFromString(path)
	if err != nil {
		return fileStatMeta{}
	}
	h, err := windows.CreateFile(p, windows.FILE_READ_ATTRIBUTES,
		windows.FILE_SHARE_READ|windows.FILE_SHARE_WRITE|windows.FILE_SHARE_DELETE,
		nil, windows.OPEN_EXISTING, windows.FILE_FLAG_BACKUP_SEMANTICS|windows.FILE_FLAG_OPEN_REPARSE_POINT, 0)
	if err != nil {
		return fileStatMeta{}
	}
	defer windows.CloseHandle(h)
	var bi fileBasicInfo
	if err := windows.GetFileInformationByHandleEx(h, windows.FileBasicInfo, (*byte)(unsafe.Pointer(&bi)), uint32(unsafe.Sizeof(bi))); err != nil {
		return fileStatMeta{}
	}
	var fi windows.ByHandleFileInformation
	if err := windows.GetFileInformationByHandle(h, &fi); err != nil {
		return fileStatMeta{}
	}
	return fileStatMeta{
		Inode: uint64(fi.FileIndexHigh)<<32 | uint64(fi.FileIndexLow),
		CTime: bi.ChangeTime,
		Valid: true,
	}
}
