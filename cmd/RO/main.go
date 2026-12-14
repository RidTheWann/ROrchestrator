// Command RO is the primary interactive entrypoint for ROrchestrator: a
// local-first AI coding assistant CLI orchestrating Claude Code and Google
// Antigravity.
//
// Running `RO` with no arguments starts the interactive terminal interface.
// Running `RO "<task>"` executes a one-shot natural-language task.
// All standard ROrchestrator subcommands (doctor, providers, auth, stats,
// cache, session, review, ...) are also supported directly.
package main

import (
	"os"

	"github.com/RidTheWann/ROrchestrator/internal/cli"
)

func main() {
	os.Exit(cli.MainRO(os.Args[1:]))
}
