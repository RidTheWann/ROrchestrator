//go:build windows

package procexec

import (
	"os/exec"
	"time"
)

func setProcessGroup(cmd *exec.Cmd) {}

// termSignal is always "" on Windows, which has no POSIX signals.
func termSignal(cmd *exec.Cmd) string { return "" }

// terminateGroup kills the process. Windows has no POSIX process groups; child
// processes may survive (documented limitation).
func terminateGroup(cmd *exec.Cmd, grace time.Duration) error {
	if cmd.Process == nil {
		return nil
	}
	return cmd.Process.Kill()
}

// stopLeftovers is a no-op on Windows, which has no POSIX process groups:
// Run still returns once the process exits and stops reading output that a
// surviving child keeps open.
func stopLeftovers(cmd *exec.Cmd, kill bool) {}
