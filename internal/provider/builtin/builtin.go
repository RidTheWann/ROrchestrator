// Package builtin registers the adapters compiled into ROrchestrator. It is
// the only place that names concrete adapters: the router, orchestrator,
// model router and session manager work through provider interfaces.
//
// Adding an official native CLI means writing an adapter package that
// implements provider.Provider (plus any optional interfaces) and adding one
// MustRegister call here. No code is ever loaded at run time.
package builtin

import (
	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/provider/antigravity"
	"github.com/RidTheWann/ROrchestrator/internal/provider/claude"
)

// Registry returns a new registry holding the built-in adapters.
func Registry() *provider.Registry {
	r := provider.NewRegistry()
	r.MustRegister(provider.Factory{ID: claude.Name, DisplayName: "Claude Code",
		New: func(path string) provider.Provider { return claude.New(path) }})
	r.MustRegister(provider.Factory{ID: antigravity.Name, DisplayName: "Antigravity",
		New: func(path string) provider.Provider { return antigravity.New(path) }})
	return r
}
