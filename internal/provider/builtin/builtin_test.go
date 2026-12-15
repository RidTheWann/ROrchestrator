package builtin

import (
	"fmt"
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/provider"
)

func TestBuiltinAdapters(t *testing.T) {
	r := Registry()
	if fmt.Sprint(r.IDs()) != "[antigravity claude]" {
		t.Fatalf("built-in adapters: %v", r.IDs())
	}
	ps := r.Instantiate(nil)
	for id, p := range ps {
		if p.Name() != id {
			t.Fatalf("%s constructs %s", id, p.Name())
		}
		f := provider.FeaturesOf(p)
		if !f.EnvBinding || !f.CapabilityAssessment || !f.ModelSelection {
			t.Fatalf("%s features: %+v", id, f)
		}
	}
	// Only Antigravity has an official model-listing command.
	if !provider.FeaturesOf(ps["antigravity"]).ModelListing || provider.FeaturesOf(ps["claude"]).ModelListing {
		t.Fatal("model listing features")
	}
	// Built-in IDs cannot be registered twice.
	err := r.Register(provider.Factory{ID: "claude", New: func(string) provider.Provider { return ps["claude"] }})
	if err == nil {
		t.Fatal("duplicate built-in accepted")
	}
}
