//go:build !windows

package procexec

import (
	"context"
	"os/exec"
	"testing"
	"time"
)

func TestRunReportsTerminatingSignal(t *testing.T) {
	sh, err := exec.LookPath("sh")
	if err != nil {
		t.Skip("sh not available")
	}
	res, err := Run(context.Background(), Spec{Path: sh, Args: []string{"-c", "kill -ABRT $$"}, Timeout: 10 * time.Second})
	if err != nil {
		t.Fatalf("run: %v", err)
	}
	if res.Signal != "SIGABRT" || res.ExitCode != -1 {
		t.Fatalf("signal %q exit %d, want SIGABRT and -1", res.Signal, res.ExitCode)
	}
	res, err = Run(context.Background(), Spec{Path: sh, Args: []string{"-c", "exit 3"}, Timeout: 10 * time.Second})
	if err != nil || res.Signal != "" || res.ExitCode != 3 {
		t.Fatalf("normal exit: signal %q exit %d err %v", res.Signal, res.ExitCode, err)
	}
}
