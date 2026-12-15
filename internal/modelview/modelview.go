// Package modelview renders model capability views for the command line
// (`RO models`) and the interactive mode (`/models`), so both show the same
// facts the same way.
package modelview

import (
	"fmt"
	"sort"
	"strconv"
	"strings"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/modelcap"
	"github.com/RidTheWann/ROrchestrator/internal/orchestrator"
	"github.com/RidTheWann/ROrchestrator/internal/ui"
)

// Options control rendering.
type Options struct {
	// Capabilities adds a capability column per model.
	Capabilities bool
	// Compact limits output for the interactive mode.
	Compact bool
}

// Render prints the model views.
func Render(p *ui.Printer, views []orchestrator.ModelView, o Options) {
	for i, v := range views {
		if i > 0 || !o.Compact {
			p.Println()
		}
		title := v.Provider
		if v.Account != "" {
			title += " · account " + v.Account
		}
		p.Println(p.Bold(title))
		if !v.Detected {
			msg := "not installed"
			if v.Error != "" {
				msg += " (" + v.Error + ")"
			}
			p.Println("  " + p.Dim(msg))
			continue
		}
		if !o.Compact {
			pinned := v.Pinned
			if pinned == "" {
				pinned = "none (CLI default)"
			}
			p.Rows([][]string{
				{"  --model", yesNo(v.Caps.ModelFlag) + " (per " + v.Caps.Scope + ")"},
				{"  --effort", EffortSummary(v)},
				{"  Model list", yesNo(v.Caps.ModelList)},
				{"  Configured model", pinned},
			})
		} else {
			p.Println("  " + p.Dim("effort: "+EffortSummary(v)))
		}
		if v.Note != "" {
			p.Println("  " + p.Dim(v.Note))
		}
		if v.Error != "" {
			p.Warn(v.Provider + " model discovery: " + v.Error)
		}
		renderSnapshot(p, v, o)
		if len(v.Selection.DocumentedModels) > 0 {
			p.Println("  " + p.Dim("documented by the CLI's help (not verified for this account): "+strings.Join(v.Selection.DocumentedModels, ", ")))
		}
		if len(v.Observed) > 0 {
			p.Println(fmt.Sprintf("  %d models observed in local runs (verified for this identity, not a complete list):", len(v.Observed)))
			for _, m := range v.Observed {
				line := fmt.Sprintf("    %-28s last success %s", m.ID, when(m.LastUpdated))
				p.Println(line)
			}
		} else if !v.Caps.ModelList && v.Snapshot == nil {
			p.Println("  " + p.Dim("no models observed yet; models used in successful runs will appear here"))
		}
	}
}

func renderSnapshot(p *ui.Printer, v orchestrator.ModelView, o Options) {
	s := v.Snapshot
	if s == nil {
		if v.Caps.ModelList && v.Note == "" {
			p.Println("  " + p.Dim("no cached model list; run 'RO models --refresh'"))
		}
		return
	}
	state := "fresh"
	if s.Stale {
		state = "STALE"
	}
	p.Println(fmt.Sprintf("  %d models · source %s · last checked %s · %s", len(s.Models), s.Source, when(s.CheckedAt), state))
	for _, m := range s.Models {
		line := fmt.Sprintf("    %-28s %-9s", m.ID, m.Tier)
		if len(m.SupportedEfforts) > 0 {
			line += " effort: " + strings.Join(m.SupportedEfforts, ",")
		} else {
			line += " effort: not reported"
		}
		if o.Capabilities {
			line += "  " + CapabilityCells(m)
		}
		if m.Default {
			line += "  (default)"
		}
		p.Println(line)
	}
	if len(s.Added) > 0 {
		p.Println("  " + p.Dim("added since last check: "+strings.Join(s.Added, ", ")))
	}
	if len(s.Removed) > 0 {
		p.Warn("no longer listed (unavailable): " + strings.Join(s.Removed, ", "))
	}
	if o.Capabilities {
		p.Println("  " + p.Dim("capabilities: R=reasoning C=coding T=tool calling S=streaming V=vision · + supported · - unsupported · ? unknown"))
	}
}

// CapabilityCells renders the five capability states compactly.
func CapabilityCells(m modelcap.Model) string {
	letters := map[modelcap.Capability]string{modelcap.CapReasoning: "R", modelcap.CapCoding: "C", modelcap.CapToolCalling: "T", modelcap.CapStreaming: "S", modelcap.CapVision: "V"}
	var b strings.Builder
	for _, c := range modelcap.AllCapabilities {
		mark := "?"
		switch m.Capability(c) {
		case modelcap.Supported:
			mark = "+"
		case modelcap.Unsupported:
			mark = "-"
		}
		b.WriteString(letters[c] + mark + " ")
	}
	return strings.TrimSpace(b.String())
}

// EffortSummary describes the CLI's effort support.
func EffortSummary(v orchestrator.ModelView) string {
	if !v.Caps.EffortFlag {
		return "NOT SUPPORTED"
	}
	e := strings.Join(v.Caps.EffortLevels, ", ")
	if e == "" {
		e = "supported (levels not documented)"
	}
	if v.Caps.EffortPerModel {
		e += " (per model)"
	}
	return e
}

// RenderDetails prints everything known about one model, including what is
// unknown.
func RenderDetails(p *ui.Printer, v orchestrator.ModelView, m *modelcap.Model) {
	p.Section("Model " + m.ID)
	rows := [][]string{
		{"Provider", v.Provider},
		{"Identity", v.Key},
		{"Display name", orDash(m.DisplayName)},
		{"Family", orUnknown(m.Family)},
		{"Availability", availabilityLabel(m.Availability)},
		{"Verified", yesNo(m.Verified)},
		{"Source", orDash(m.Source)},
		{"Last updated", when(m.LastUpdated)},
	}
	if m.Tier != "" {
		rows = append(rows, []string{"Routing tier", m.Tier + " (" + orDash(m.TierSource) + "; a routing hint, not a capability)"})
	}
	rows = append(rows,
		[]string{"Context window", tokens(m.ContextWindow)},
		[]string{"Max output", tokens(m.MaxOutputTokens)},
	)
	for _, c := range modelcap.AllCapabilities {
		val := string(m.Capability(c))
		if src := m.Sources[string(c)]; src != "" {
			val += " (" + src + ")"
		}
		rows = append(rows, []string{label(c), val})
	}
	eff := "not reported for this model"
	switch {
	case len(m.SupportedEfforts) > 0:
		eff = strings.Join(m.SupportedEfforts, ", ") + " (reported for this model)"
	case v.Caps.EffortFlag && !v.Caps.EffortPerModel && len(v.Caps.EffortLevels) > 0:
		eff = strings.Join(v.Caps.EffortLevels, ", ") + " (documented for --effort; applies to every model)"
	case !v.Caps.EffortFlag:
		eff = "the CLI does not document --effort"
	}
	rows = append(rows, []string{"Effort levels", eff})
	if m.DefaultEffort != "" {
		rows = append(rows, []string{"Default effort", m.DefaultEffort})
	}
	if m.Observed != nil {
		rows = append(rows, []string{"Local runs", fmt.Sprintf("%d succeeded, %d failed", m.Observed.Successes, m.Observed.Failures)})
	}
	p.Rows(rows)
	if u := m.Unknowns(); len(u) > 0 {
		p.Println("  " + p.Dim("Unknown (not reported by the CLI; never guessed): "+strings.Join(u, ", ")))
	}
}

// KnownModelIDs lists every model ID the views know, sorted, for
// suggestions.
func KnownModelIDs(views []orchestrator.ModelView) []string {
	seen := map[string]bool{}
	var out []string
	add := func(id string) {
		if !seen[strings.ToLower(id)] {
			seen[strings.ToLower(id)] = true
			out = append(out, id)
		}
	}
	for _, v := range views {
		if v.Snapshot != nil {
			for _, m := range v.Snapshot.Models {
				add(m.ID)
			}
		}
		for _, m := range v.Observed {
			add(m.ID)
		}
		for _, d := range v.Selection.DocumentedModels {
			add(d)
		}
	}
	sort.Strings(out)
	return out
}

func availabilityLabel(a modelcap.Availability) string {
	switch a {
	case modelcap.AvailListed:
		return "listed by the CLI for this account"
	case modelcap.AvailObserved:
		return "observed in a successful local run"
	case modelcap.AvailDocumented:
		return "documented by the CLI's help (not verified for this account)"
	case modelcap.AvailRemoved:
		return "no longer listed (unavailable)"
	}
	return "unknown"
}

func label(c modelcap.Capability) string {
	s := strings.ReplaceAll(string(c), "_", " ")
	return strings.ToUpper(s[:1]) + s[1:]
}

func tokens(v *int64) string {
	if v == nil {
		return "unknown (not reported)"
	}
	return strconv.FormatInt(*v, 10) + " tokens"
}

func when(t time.Time) string {
	if t.IsZero() {
		return "never"
	}
	return t.Local().Format(time.DateTime)
}

func yesNo(b bool) string {
	if b {
		return "yes"
	}
	return "no"
}

func orDash(s string) string {
	if s == "" {
		return "—"
	}
	return s
}

func orUnknown(s string) string {
	if s == "" {
		return "unknown (not reported)"
	}
	return s
}
