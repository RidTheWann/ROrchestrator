// Command rorch is the ROrchestrator CLI: a local-first orchestrator for the
// Claude Code and Google Antigravity command-line agents.
package main

import (
	"os"

	"github.com/RidTheWann/ROrchestrator/internal/cli"
)

func main() {
	os.Exit(cli.Main(os.Args[1:]))
}
