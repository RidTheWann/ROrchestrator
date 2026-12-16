// Package modelroute chooses the model and reasoning effort of a provider
// invocation. Classification is local and rule-based (no extra model call);
// model choice is limited to models the provider CLI reports for the
// signed-in account or that the user configured, and effort is limited to
// levels the CLI documents. Every decision carries a human-readable reason.
package modelroute

import (
	"regexp"
	"strings"

	"github.com/RidTheWann/ROrchestrator/internal/config"
	"github.com/RidTheWann/ROrchestrator/internal/router"
)

// Task categories.
const (
	CatSimpleQA         = "simple_qa"
	CatSimpleEdit       = "simple_code_edit"
	CatNormalCoding     = "normal_coding"
	CatComplexCoding    = "complex_coding"
	CatBugInvestigation = "bug_investigation"
	CatComplexDebugging = "complex_debugging"
	CatRefactoring      = "multi_file_refactoring"
	CatCodeReview       = "code_review"
	CatArchitecture     = "system_architecture"
	CatComplexAnalysis  = "complex_analysis"
	CatDocumentation    = "documentation"
	CatTesting          = "testing"
	confidenceAmbiguous = 0.55
)

// categoryProfile maps a category to its task profile.
var categoryProfile = map[string]string{
	CatSimpleQA:         "simple",
	CatSimpleEdit:       "normal",
	CatDocumentation:    "normal",
	CatNormalCoding:     "normal",
	CatTesting:          "normal",
	CatCodeReview:       "normal",
	CatComplexCoding:    "complex",
	CatBugInvestigation: "complex",
	CatComplexDebugging: "complex",
	CatRefactoring:      "complex",
	CatArchitecture:     "critical",
	CatComplexAnalysis:  "extreme",
}

var profileOrder = []string{"simple", "normal", "complex", "critical", "extreme"}

// Classification is the TaskClassifier output.
type Classification struct {
	TaskCategory           string  `json:"task_category"`
	Complexity             string  `json:"complexity"`
	EstimatedReasoningNeed string  `json:"estimated_reasoning_need"`
	RecommendedModelTier   string  `json:"recommended_model_tier"`
	RecommendedEffort      string  `json:"recommended_effort"`
	Confidence             float64 `json:"classification_confidence"`
	Profile                string  `json:"profile"`
	// Ambiguous is true when confidence is too low to act on: the router
	// then uses the default model and default effort.
	Ambiguous bool   `json:"ambiguous"`
	Reason    string `json:"reason"`
}

var (
	// English and Indonesian, like the provider router's classifier.
	extremeRe = regexp.MustCompile(`(?i)\b(exhaustive(ly)?|in[- ]depth|deep[- ]dive|comprehensive (analysis|audit|review)|formal(ly)? (proof|verif)|prove that|extremely (complex|difficult)|root[- ]cause analysis across|` +
		`mendalam|secara (menyeluruh|komprehensif)|(analisis|audit|tinjauan|review) (menyeluruh|komprehensif)|bukti formal|verifikasi formal|buktikan bahwa|sangat (kompleks|rumit|sulit)|analisis akar masalah di seluruh)\b`)
	debugDeepRe = regexp.MustCompile(`(?i)\b(race condition|deadlock|memory leak|heisenbug|intermittent|flaky|data corruption|segfault|stack overflow|concurren(t|cy)|production incident|` +
		`kebocoran memori|bocor memori|kondisi balapan|kebuntuan|kadang[- ]kadang (gagal|error|crash|hang)|sesekali (gagal|error|crash)|tidak menentu|data (rusak|korup)|korupsi data|konkurensi|insiden produksi)\b`)
	investigate = regexp.MustCompile(`(?i)\b(investigate|diagnose|debug|why does|why is|root cause|figure out|` +
		`selidiki|investigasi|diagnosa|diagnosis|cari tahu|cari penyebab|akar masalah|kenapa bisa)\b`)
	trivialRe = regexp.MustCompile(`(?i)\b(typo|rename (a|the|this) (variable|function)|one[- ]line|small change|quick fix|bump (the )?version|update (the )?comment|` +
		`salah ketik|satu baris|perubahan kecil|perbaikan cepat|naikkan versi|perbarui komentar)\b`)
)

// Classify classifies a task from its text and the provider router's
// classification. It never calls a model.
func Classify(task string, rc router.Classification, candidateFiles int, rt config.ModelRouting) Classification {
	c := Classification{Complexity: rc.Complexity}
	signals := len(rc.Signals)
	var reason []string
	switch rc.Type {
	case router.TypeQuestion:
		switch {
		case extremeRe.MatchString(task):
			c.TaskCategory, reason = CatComplexAnalysis, append(reason, "in-depth analysis requested")
		case rc.Complexity == router.High:
			c.TaskCategory, reason = CatComplexAnalysis, append(reason, "broad question across the codebase")
		case rc.Complexity == router.Low:
			c.TaskCategory, reason = CatSimpleQA, append(reason, "simple question")
		default:
			c.TaskCategory, reason = CatNormalCoding, append(reason, "code question")
		}
	case router.TypeBugfix:
		switch {
		case debugDeepRe.MatchString(task) || rc.Complexity == router.High:
			c.TaskCategory, reason = CatComplexDebugging, append(reason, "complex debugging")
		case investigate.MatchString(task) || rc.Complexity == router.Medium:
			c.TaskCategory, reason = CatBugInvestigation, append(reason, "bug investigation")
		default:
			c.TaskCategory, reason = CatSimpleEdit, append(reason, "small fix")
		}
	case router.TypeRefactor:
		if rc.Complexity == router.Low && candidateFiles <= 1 {
			c.TaskCategory, reason = CatSimpleEdit, append(reason, "local refactor")
		} else {
			c.TaskCategory, reason = CatRefactoring, append(reason, "multi-file refactoring")
		}
	case router.TypeArchitecture:
		if extremeRe.MatchString(task) {
			c.TaskCategory, reason = CatComplexAnalysis, append(reason, "in-depth architecture analysis")
		} else {
			c.TaskCategory, reason = CatArchitecture, append(reason, "system architecture")
		}
	case router.TypeReview:
		c.TaskCategory, reason = CatCodeReview, append(reason, "code review")
	case router.TypeDocs:
		c.TaskCategory, reason = CatDocumentation, append(reason, "documentation")
	case router.TypeTest:
		c.TaskCategory, reason = CatTesting, append(reason, "tests")
	default: // feature and anything else
		switch {
		case debugDeepRe.MatchString(task):
			c.TaskCategory, reason = CatComplexDebugging, append(reason, "complex debugging")
			signals++
		case investigate.MatchString(task):
			c.TaskCategory, reason = CatBugInvestigation, append(reason, "bug investigation")
			signals++
		case trivialRe.MatchString(task) || rc.Complexity == router.Low:
			c.TaskCategory, reason = CatSimpleEdit, append(reason, "simple code edit")
		case rc.Complexity == router.High:
			c.TaskCategory, reason = CatComplexCoding, append(reason, "large change")
		default:
			c.TaskCategory, reason = CatNormalCoding, append(reason, "normal coding")
		}
	}
	if candidateFiles >= 6 && (c.TaskCategory == CatNormalCoding || c.TaskCategory == CatBugInvestigation) {
		reason = append(reason, "many relevant files")
		if c.TaskCategory == CatNormalCoding {
			c.TaskCategory = CatComplexCoding
		} else {
			c.TaskCategory = CatComplexDebugging
		}
	}
	c.Profile = categoryProfile[c.TaskCategory]
	// An explicitly in-depth request (a comprehensive review, an exhaustive
	// bug hunt) needs the strongest profile whatever its type.
	if c.Profile != "extreme" && extremeRe.MatchString(task) {
		c.Profile = "extreme"
		reason = append(reason, "in-depth analysis requested")
		signals++
	}
	if rc.Risk == router.High && c.Profile != "extreme" && c.Profile != "critical" {
		c.Profile = bump(c.Profile)
		reason = append(reason, "high-risk area")
	}

	// Confidence: explicit signals and a clear type raise it; a bare
	// prompt with no recognizable intent stays ambiguous.
	conf := 0.5 + 0.1*float64(signals)
	if rc.Type != router.TypeFeature || actionHint(task) || c.TaskCategory == CatComplexDebugging || c.TaskCategory == CatBugInvestigation {
		conf += 0.15
	}
	if len(strings.Fields(task)) < 3 {
		conf -= 0.15
	}
	if conf > 0.95 {
		conf = 0.95
	}
	if conf < 0.3 {
		conf = 0.3
	}
	c.Confidence = float64(int(conf*100+0.5)) / 100
	if c.Confidence < confidenceAmbiguous {
		c.Ambiguous = true
		reason = append(reason, "ambiguous request: default model and effort")
	}
	p := rt.Profile(c.Profile)
	c.RecommendedModelTier, c.RecommendedEffort = p.ModelTier, p.Effort
	switch c.Profile {
	case "simple":
		c.EstimatedReasoningNeed = router.Low
	case "normal":
		c.EstimatedReasoningNeed = router.Medium
	default:
		c.EstimatedReasoningNeed = router.High
	}
	if c.Complexity == "" {
		c.Complexity = c.EstimatedReasoningNeed
	}
	c.Reason = strings.Join(reason, "; ")
	return c
}

func bump(profile string) string {
	for i, p := range profileOrder {
		if p == profile && i+1 < len(profileOrder) {
			return profileOrder[i+1]
		}
	}
	return profile
}

var actionRe = regexp.MustCompile(`(?i)\b(add|implement|create|build|write|support|introduce|endpoint|command|feature|` +
	`tambah(kan|in)?|buat(kan|in|lah)?|bikin(kan|in)?|implementasi(kan)?|tulis(kan|lah)?|modifikasi(kan)?|refaktor(kan)?|fitur)\b`)

func actionHint(task string) bool { return actionRe.MatchString(task) }

// CategoryLabel is a display label ("Complex Debugging").
func CategoryLabel(cat string) string {
	words := strings.Split(cat, "_")
	for i, w := range words {
		if w == "qa" {
			words[i] = "Q&A"
			continue
		}
		if w != "" {
			words[i] = strings.ToUpper(w[:1]) + w[1:]
		}
	}
	return strings.Join(words, " ")
}
