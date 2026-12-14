// Package version exposes build metadata for ROrchestrator.
//
// Values are overridden at build time with -ldflags, for example:
//
//	go build -ldflags "-X github.com/RidTheWann/ROrchestrator/internal/version.Version=v0.1.0" ./cmd/rorch
package version

import (
	"fmt"
	"runtime"
	"runtime/debug"
)

// These variables are set via -ldflags at build time.
var (
	Version = "0.5.0-dev"
	Commit  = ""
	Date    = ""
)

// Name is the product name.
const Name = "ROrchestrator"

// PrimaryBinary is the primary interactive executable name.
const PrimaryBinary = "RO"

// Binary is the legacy CLI executable name (kept for full compatibility).
const Binary = "rorch"

// Info returns a human-readable version string.
func Info() string {
	commit := Commit
	if commit == "" {
		if bi, ok := debug.ReadBuildInfo(); ok {
			for _, s := range bi.Settings {
				if s.Key == "vcs.revision" && len(s.Value) >= 12 {
					commit = s.Value[:12]
				}
			}
		}
	}
	out := fmt.Sprintf("%s %s", Name, Version)
	if commit != "" {
		out += " (" + commit + ")"
	}
	if Date != "" {
		out += " built " + Date
	}
	return out + fmt.Sprintf(" %s/%s %s", runtime.GOOS, runtime.GOARCH, runtime.Version())
}
