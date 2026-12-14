//go:build windows

package procexec

import (
	"os/exec"
	"time"
)

func setProcessGroup(cmd *exec.Cmd) {}

// terminateGroup kills the process. Windows has no POSIX process groups; child
// processes may survive (documented limitation).
func terminateGroup(cmd *exec.Cmd, grace time.Duration) error {
	if cmd.Process == nil {
		return nil
	}
	return cmd.Process.Kill()
}
