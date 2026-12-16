package orchestrator

import (
	"fmt"

	"github.com/RidTheWann/ROrchestrator/internal/rules"
)

// warnRuleFindings tells the user about prompt-injection findings in the
// project's instruction files (RO.md, AGENTS.md, CLAUDE.md, .rorch/rules.md).
// Such files are fenced as untrusted data in the prompt instead of being
// placed in the stable prefix as conventions.
func (e *Engine) warnRuleFindings(files []rules.RuleFile) {
	if e.Out == nil {
		return
	}
	for _, f := range files {
		for _, fnd := range f.Findings {
			e.Out.Warn(fmt.Sprintf("possible prompt injection in %s:%d (%q); the instruction file is fenced as untrusted data", fnd.Source, fnd.Line, fnd.Match))
		}
	}
}
