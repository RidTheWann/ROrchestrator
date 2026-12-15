package modelview

import (
	"bytes"
	"strings"
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/modelcap"
	"github.com/RidTheWann/ROrchestrator/internal/orchestrator"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/ui"
)

func TestCapabilityCellsKeepUnknown(t *testing.T) {
	m := modelcap.Model{ID: "m", Reasoning: modelcap.Supported, Vision: modelcap.Unsupported}
	if got := CapabilityCells(m); got != "R+ C? T? S? V-" {
		t.Fatalf("cells %q", got)
	}
}

func TestRenderDetailsListsUnknowns(t *testing.T) {
	var buf bytes.Buffer
	p := ui.New(&buf, "never")
	m := modelcap.Model{ID: "gemini-x", Provider: "antigravity", Availability: modelcap.AvailListed, Reasoning: modelcap.Supported,
		SupportedEfforts: []string{"low", "high"}}
	v := orchestrator.ModelView{Provider: "antigravity", Key: "antigravity"}
	v.Caps.EffortFlag, v.Caps.EffortPerModel = true, true
	RenderDetails(p, v, &m)
	out := buf.String()
	for _, want := range []string{"gemini-x", "low, high (reported for this model)", "Unknown (not reported by the CLI; never guessed)", "context window"} {
		if !strings.Contains(strings.ToLower(out), strings.ToLower(want)) {
			t.Errorf("details missing %q:\n%s", want, out)
		}
	}
	if strings.Contains(out, "Routing tier") {
		t.Error("tier shown for a model without one")
	}
}

func TestKnownModelIDsDedupes(t *testing.T) {
	views := []orchestrator.ModelView{
		{Snapshot: &modelcap.Snapshot{Models: []modelcap.Model{{ID: "b"}, {ID: "a"}}}, Observed: []modelcap.Model{{ID: "A"}}},
		{Selection: provider.ModelSelection{DocumentedModels: []string{"c", "b"}}},
	}
	if got := strings.Join(KnownModelIDs(views), ","); got != "a,b,c" {
		t.Fatalf("ids %q", got)
	}
}
