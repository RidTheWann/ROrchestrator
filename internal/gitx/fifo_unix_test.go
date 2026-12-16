//go:build !windows

package gitx

import (
	"path/filepath"
	"syscall"
	"testing"
	"time"
)

// Opening a FIFO for reading blocks until a writer appears; hashFile must
// not open one, directly or through a symlink.
func TestHashFileDoesNotBlockOnFIFO(t *testing.T) {
	dir := t.TempDir()
	fifo := filepath.Join(dir, "pipe")
	if err := syscall.Mkfifo(fifo, 0o600); err != nil {
		t.Skipf("mkfifo: %v", err)
	}
	link := filepath.Join(dir, "link")
	if err := syscall.Symlink("pipe", link); err != nil {
		t.Fatal(err)
	}
	done := make(chan [2]string, 1)
	go func() { done <- [2]string{hashFile(fifo), hashFile(link)} }()
	select {
	case got := <-done:
		if got[0] != "" {
			t.Fatalf("FIFO hashed: %q", got[0])
		}
		if got[1] == "" {
			t.Fatal("symlink to a FIFO should hash its target path")
		}
	case <-time.After(5 * time.Second):
		t.Fatal("hashFile blocked on a FIFO")
	}
}
