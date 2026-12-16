// Package router classifies tasks and decides how to execute them: which
// provider, which role and permission level, how much context to retrieve,
// and whether an independent review is warranted.
//
// Architectural separation:
//   - Package router (Provider Router) decides WHICH provider handles a task
//     and WHICH reviewer provider runs independent review.
//   - Package modelroute (Model Router) decides WHICH model and thinking
//     effort are used inside the selected provider.
//
// All routing decisions are deterministic, explainable, and locally computed
// with zero extra model calls.
package router

import (
	"errors"
	"fmt"
	"regexp"
	"strings"

	"github.com/RidTheWann/ROrchestrator/internal/config"
	"github.com/RidTheWann/ROrchestrator/internal/contextpack"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
)

// Task types.
const (
	TypeQuestion     = "question"
	TypeBugfix       = "bugfix"
	TypeFeature      = "feature"
	TypeRefactor     = "refactor"
	TypeArchitecture = "architecture"
	TypeReview       = "review"
	TypeTest         = "test"
	TypeDocs         = "docs"
)

// Levels for complexity and risk.
const (
	Low    = "low"
	Medium = "medium"
	High   = "high"
)

// Task profiles (aligned with config.DefaultTaskProfiles).
const (
	ProfileSimple   = "simple"
	ProfileNormal   = "normal"
	ProfileComplex  = "complex"
	ProfileCritical = "critical"
	ProfileExtreme  = "extreme"
)

// Quota states reported by supported native CLIs (decoupled from package quota).
const (
	QuotaUnknown     = ""
	QuotaAvailable   = "AVAILABLE"
	QuotaLow         = "LOW"
	QuotaExhausted   = "EXHAUSTED"
	QuotaStale       = "STALE"
	QuotaUnsupported = "UNSUPPORTED"
)

// Candidate eligibility status labels.
const (
	StatusEligible   = "ELIGIBLE"
	StatusIneligible = "INELIGIBLE"
)

// Classification describes a task.
type Classification struct {
	Type              string   `json:"type"`
	Complexity        string   `json:"complexity"`
	Risk              string   `json:"risk"`
	Profile           string   `json:"profile,omitempty"`
	SecuritySensitive bool     `json:"security_sensitive,omitempty"`
	Signals           []string `json:"signals"`
}

// ProviderHistory summarizes strictly local, observed execution history for
// one provider. It is only consulted when observations meet the configured
// minimum threshold.
type ProviderHistory struct {
	Observations        int    `json:"observations"`
	Successes           int    `json:"successes"`
	Errors              int    `json:"errors"`
	VerifiedRuns        int    `json:"verified_runs,omitempty"`
	VerificationPasses  int    `json:"verification_passes,omitempty"`
	VerificationFails   int    `json:"verification_fails,omitempty"`
	AvgDurationMS       int64  `json:"avg_duration_ms,omitempty"`
	RecentFailureStreak int    `json:"recent_failure_streak,omitempty"`
	LastErrorCategory   string `json:"last_error_category,omitempty"`
	// TaskObservations / TaskSuccesses count the runs of the task type
	// being routed; with enough of them they replace the overall rate.
	TaskObservations int `json:"task_observations,omitempty"`
	TaskSuccesses    int `json:"task_successes,omitempty"`
}

// Availability describes the detected, verified state of one provider at
// routing time. Unknown authentication or unknown capabilities are never
// interpreted as confirmed availability.
type Availability struct {
	Name         string                      `json:"name"`
	Installed    bool                        `json:"installed"`
	Auth         provider.AuthState          `json:"auth"`
	Enabled      bool                        `json:"enabled"`
	AuthDetail   string                      `json:"auth_detail,omitempty"`
	Capabilities *provider.CapabilityProfile `json:"capabilities,omitempty"`
	QuotaLevel   string                      `json:"quota_level,omitempty"`
	QuotaDetail  string                      `json:"quota_detail,omitempty"`
	BlockingErr  string                      `json:"blocking_err,omitempty"`
	// RecentRuns counts this provider's tasks among the project's most
	// recent runs (for balanced routing).
	RecentRuns int              `json:"recent_runs,omitempty"`
	History    *ProviderHistory `json:"history,omitempty"`
}

// Usable reports whether the provider has confirmed availability for basic
// headless execution: enabled, installed, verified as authenticated, no
// blocking condition, and confirmed headless capability.
func (a Availability) Usable() bool {
	if !a.Enabled || !a.Installed || a.Auth != provider.AuthOK || a.BlockingErr != "" {
		return false
	}
	if a.Capabilities == nil || !a.Capabilities.Detected || !a.Capabilities.Headless {
		return false
	}
	return true
}

// TaskRequirements specifies explicit execution capabilities needed for a run.
type TaskRequirements struct {
	// Permission overrides the role-derived permission level when non-empty.
	Permission        string
	RequireResume     bool
	RequireModelFlag  bool
	RequireEffortFlag bool
	ExtraCapabilities []string
}

// Input to provider routing.
type Input struct {
	Task string
	// Mode overrides config routing (from --mode flags).
	Mode string
	// Agent is an explicit provider choice (--agent).
	Agent string
	// SessionProvider pins routing to the provider that owns an existing
	// session being resumed (--session). Never silently switched.
	SessionProvider string
	// CandidateFiles is the number of relevant files found by retrieval.
	CandidateFiles int
	Providers      []Availability
	Config         *config.Config
	Requirements   TaskRequirements
}

// Decision is the provider-routing outcome.
type Decision struct {
	Classification
	Role       string `json:"role"`
	Permission string `json:"permission"`
	Primary    string `json:"primary"`
	Review     bool   `json:"review"`
	Reviewer   string `json:"reviewer,omitempty"`
	// Collaborate: Partner drafts a plan, Primary implements it, Partner
	// reviews (Reviewer == Partner) and Primary fixes what it found.
	Collaborate    bool                    `json:"collaborate,omitempty"`
	Partner        string                  `json:"partner,omitempty"`
	BudgetTokens   int                     `json:"budget_tokens"`
	MaxFiles       int                     `json:"max_files"`
	Reasons        []string                `json:"reasons"`
	ProviderReport *ProviderDecisionReport `json:"provider_report,omitempty"`
}

// actionVerbs are the change verbs of English and Indonesian requests, as
// a regular-expression alternation.
const actionVerbs = `add|implement|create|build|write|fix|change|modify|update|remove|delete|rename|refactor|migrate|replace|introduce|support|convert|upgrade|optimi[sz]e|edit|` +
	`tambah(kan|in)?|buat(kan|in|lah)?|bikin(kan|in)?|perbaiki|benerin|betulkan|ubah(lah)?|ganti(kan|in)?|hapus(kan|in)?|implementasi(kan)?|tulis(kan|lah)?|` +
	`pasang(kan)?|perbarui|rapikan|rapihin|modifikasi(kan)?|refaktor(kan|lah)?|sunting`

// hasAction reports whether task asks for a change.
func hasAction(task string) bool {
	return actionWords.MatchString(notActionRe.ReplaceAllString(task, " "))
}

// The classifier understands English and Indonesian.
var (
	questionStart = regexp.MustCompile(`(?i)^\s*(what|why|how|where|which|who|when|does|do|is|are|can|could|should|explain|describe|summari[sz]e|tell me|show me|list|` +
		`apa|apakah|kenapa|mengapa|bagaimana|gimana|dimana|di mana|kapan|siapa|berapa|bisakah|jelaskan|jelasin|terangkan|ceritakan|tunjukkan|rangkum(kan)?|ringkas(kan)?)\b`)
	// strongQuestion starts are questions even when they mention identifiers
	// that look like verbs ("Where is Add implemented?").
	strongQuestion = regexp.MustCompile(`(?i)^\s*(what|why|where|which|who|when|explain|describe|summari[sz]e|how (does|do|is|are|can|did|would)|is there|are there|does|do|` +
		`(can|could|would) you (please )?(explain|describe|summari[sz]e|tell me|show me)|` +
		`apa itu|apa maksud|apakah|kenapa|mengapa|dimana|di mana|jelaskan|jelasin|terangkan)\b`)
	actionWords = regexp.MustCompile(`(?i)\b(` + actionVerbs + `)\b`)
	// actionRequest is a question that asks for an action ("Can you fix
	// this bug?", "Apakah bisa perbaiki bug ini?"): an edit request, not a
	// read-only question.
	actionRequest = regexp.MustCompile(`(?i)^\s*(?:(?:can|could|would|will) you(?:\s+please)?|please|pls|kindly|` +
		`(?:apakah|bisakah|bisa|boleh|bolehkah|mohon|tolong)(?:\s+(?:kamu|anda|kau|lo|lu|bisa|tolong|minta|bantu|dibantu|saya))*)\s+(?:` + actionVerbs + `)\b`)
	// notActionRe removes phrases in which an action word means something
	// else ("buat apa" = "what for").
	notActionRe = regexp.MustCompile(`(?i)\bbuat (apa|apaan|siapa)\b`)
	// smallTalkRe is a greeting or thanks with nothing to do: it is answered
	// as a simple question (cheapest model, read-only).
	smallTalkRe = regexp.MustCompile(`(?i)^\s*(hi|hello|hey|hai|halo|hallo|helo|yo|good (morning|afternoon|evening)|selamat (pagi|siang|sore|malam)|pagi|siang|sore|malam|` +
		`thanks?( you| a lot| so much)?|thank you|thx|ty|makasih|terima ?kasih|trims|apa kabar|gimana kabar|bye|goodbye|dadah)\b[\s\p{P}\p{S}]*(\p{L}+[\s\p{P}\p{S}]*){0,3}$`)
	deepDebugRe = regexp.MustCompile(`(?i)\b(race condition|deadlock|memory leak|heisenbug|intermittent|flaky|data corruption|segfault|stack overflow|concurren(t|cy)|production incident|root[- ]cause|` +
		`kebocoran memori|bocor memori|kondisi balapan|kebuntuan|kadang[- ]kadang (gagal|error|crash|hang)|sesekali (gagal|error|crash)|tidak menentu|data (rusak|korup)|korupsi data|konkurensi|insiden produksi|akar masalah)\b`)
	extremeScopeRe = regexp.MustCompile(`(?i)\b(exhaustive(ly)?|in[- ]depth|deep[- ]dive|comprehensive (analysis|audit|review)|formal(ly)? (proof|verif)|prove that|extremely (complex|difficult)|root[- ]cause analysis across|` +
		`mendalam|secara (menyeluruh|komprehensif)|(analisis|audit|tinjauan|review) (menyeluruh|komprehensif)|bukti formal|verifikasi formal|buktikan bahwa|sangat (kompleks|rumit|sulit)|analisis akar masalah di seluruh)\b`)
)

var typeKeywords = []struct {
	typ   string
	words []string
}{
	{TypeReview, []string{"review", "audit", "inspect the changes", "code review",
		"tinjau", "periksa perubahan", "periksa kode", "cek perubahan", "cek kode"}},
	{TypeArchitecture, []string{"architecture", "architect", "design a", "design an", "design the", "system design", "trade-off", "tradeoff", "propose", "evaluate options", "high-level plan", "roadmap",
		"arsitektur", "rancang", "desain sistem", "rencana tingkat tinggi", "peta jalan", "usulkan", "evaluasi opsi", "bandingkan opsi", "bandingkan pendekatan"}},
	{TypeBugfix, []string{"fix", "bug", "crash", "error", "exception", "fails", "failing", "broken", "regression", "incorrect", "wrong", "panic*", "doesn't work", "does not work", "issue",
		"perbaiki", "benerin", "betulkan", "gagal", "rusak", "tidak jalan", "gak jalan", "ga jalan", "nggak jalan", "tidak berfungsi"}},
	{TypeRefactor, []string{"refactor", "restructure", "rename", "extract", "clean up", "cleanup", "simplif*", "deduplicate", "reorganize", "split", "migrate",
		"rapikan", "rapihin", "sederhanakan"}},
	{TypeTest, []string{"add tests", "write tests", "unit test", "test coverage", "coverage", "integration test", "e2e", "tambahkan tes", "tambahkan test", "buatkan tes", "buatkan test"}},
	{TypeDocs, []string{"readme", "documentation", "document ", "docstring", "comments", "changelog", "docs", "dokumentasi"}},
	{TypeFeature, []string{"add", "implement*", "create", "build", "support", "introduce", "new feature", "endpoint", "command",
		"tambah", "buatkan", "buatin", "bikin", "implementasi", "fitur baru"}},
}

// Keyword lists match whole words with common inflections (see
// containsWord); an entry ending in "*" is a stem that matches any
// continuation ("vulnerab*" matches "vulnerability").
var securityWords = []string{"security", "vulnerab*", "auth", "authn", "authz", "authenticat*", "authoriz*", "authoris*", "login", "password", "credential", "secret", "token", "crypto*",
	"encrypt*", "decrypt*", "sanitiz*", "sanitis*", "injection", "xss", "csrf", "permission", "privilege", "access control", "oauth*", "jwt",
	"session cookie", "payment", "billing", "migration", "delete data", "drop table",
	"keamanan", "kerentanan", "autentikasi", "otentikasi", "otorisasi", "kata sandi", "sandi", "kredensial", "rahasia",
	"enkripsi", "dekripsi", "sanitasi", "injeksi", "hak akses", "izin akses", "pembayaran", "tagihan", "migrasi", "hapus data"}

var bigWords = []string{"entire", "whole codebase", "all files", "across the", "every ", "rewrite", "redesign", "migrate", "overhaul", "end-to-end", "multi-module",
	"seluruh", "semua file", "semua berkas", "semua modul", "setiap file", "setiap modul", "tulis ulang", "rombak", "desain ulang", "migrasi", "menyeluruh", "lintas modul", "ujung ke ujung"}

// Classify analyses the task text and retrieval size locally (zero LLM calls).
func Classify(task string, candidateFiles int) Classification {
	l := strings.ToLower(task)
	c := Classification{Type: TypeFeature}
	action := hasAction(task)
	isQuestion := !actionRequest.MatchString(task) && (strongQuestion.MatchString(task) ||
		(questionStart.MatchString(task) || strings.HasSuffix(strings.TrimSpace(task), "?")) && !action)
	// A greeting followed by a request ("hi fix login bug") is the request.
	if smallTalkRe.MatchString(task) && !action {
		c.Type = TypeQuestion
		c.Signals = append(c.Signals, "small talk: a greeting or thanks")
	} else if isQuestion {
		c.Type = TypeQuestion
		c.Signals = append(c.Signals, "phrased as a question without change verbs")
	} else {
		for _, tk := range typeKeywords {
			if w := firstContained(l, tk.words); w != "" {
				c.Type = tk.typ
				c.Signals = append(c.Signals, fmt.Sprintf("keyword %q → %s", strings.TrimSpace(w), tk.typ))
				break
			}
		}
	}
	// Complexity.
	words := len(strings.Fields(task))
	score := 0
	switch {
	case words > 120:
		score += 2
	case words > 40:
		score++
	}
	switch {
	case candidateFiles > 15:
		score += 2
	case candidateFiles > 6:
		score++
	}
	if w := firstContained(l, bigWords); w != "" {
		score += 2
		c.Signals = append(c.Signals, fmt.Sprintf("scope keyword %q", strings.TrimSpace(w)))
	}
	switch c.Type {
	case TypeArchitecture, TypeRefactor:
		score++
	case TypeQuestion, TypeDocs:
		score--
	}
	switch {
	case score >= 3:
		c.Complexity = High
	case score >= 1:
		c.Complexity = Medium
	default:
		c.Complexity = Low
	}
	// Risk.
	if w := firstContained(l, securityWords); w != "" && c.Type != TypeQuestion && c.Type != TypeDocs {
		c.Risk = High
		c.SecuritySensitive = true
		c.Signals = append(c.Signals, fmt.Sprintf("security-sensitive keyword %q", w))
	} else {
		switch c.Type {
		case TypeQuestion, TypeDocs, TypeReview, TypeArchitecture:
			c.Risk = Low
		case TypeRefactor:
			c.Risk = Medium
			if c.Complexity == High {
				c.Risk = High
			}
		default:
			c.Risk = Medium
			if c.Complexity == Low {
				c.Risk = Low
			}
		}
	}
	c.Profile = deriveProfile(task, c)
	return c
}

func deriveProfile(task string, c Classification) string {
	switch {
	case extremeScopeRe.MatchString(task):
		return ProfileExtreme
	case c.Type == TypeArchitecture:
		return ProfileCritical
	case c.Risk == High && c.Complexity == High:
		return ProfileCritical
	case c.Complexity == High:
		return ProfileComplex
	case c.Type == TypeBugfix && deepDebugRe.MatchString(task):
		return ProfileComplex
	case c.Type == TypeRefactor && c.Complexity != Low:
		return ProfileComplex
	case c.SecuritySensitive:
		return ProfileComplex
	case (c.Type == TypeQuestion || c.Type == TypeDocs) && c.Complexity == Low:
		return ProfileSimple
	default:
		return ProfileNormal
	}
}

func firstContained(s string, words []string) string {
	for _, w := range words {
		if containsWord(s, w) {
			return strings.TrimSuffix(w, "*")
		}
	}
	return ""
}

// inflections are the word endings a keyword may carry and still match
// ("fix" matches "fixes" and "fixed", "tambah" matches "tambahkan"), so
// "auth" does not match "author" nor "add" match "address".
var inflections = map[string]bool{"s": true, "es": true, "d": true, "ed": true, "ing": true, "ly": true,
	"kan": true, "an": true, "in": true, "lah": true, "nya": true}

// containsWord matches w as a whole word of s, optionally followed by an
// inflection. A w ending in "*" is a stem: it matches at a word start with
// any continuation.
func containsWord(s, w string) bool {
	stem := strings.HasSuffix(w, "*")
	w = strings.TrimSuffix(w, "*")
	if w == "" {
		return false
	}
	idx := 0
	for {
		i := strings.Index(s[idx:], w)
		if i < 0 {
			return false
		}
		pos := idx + i
		idx = pos + 1
		if pos > 0 && isWordChar(s[pos-1]) {
			continue
		}
		end := pos + len(w)
		if stem || end == len(s) || !isWordChar(s[end-1]) || !isWordChar(s[end]) {
			return true
		}
		rest := end
		for rest < len(s) && isWordChar(s[rest]) {
			rest++
		}
		if inflections[s[end:rest]] {
			return true
		}
	}
}

func isWordChar(b byte) bool {
	return b == '_' || b >= 'a' && b <= 'z' || b >= 'A' && b <= 'Z' || b >= '0' && b <= '9'
}

// ErrNoProvider is returned when no eligible provider exists.
var ErrNoProvider = errors.New("no usable provider")

// Route classifies the task and runs the Intelligent Provider Decision Engine.
func Route(in Input) (Decision, error) {
	cfg := in.Config
	if cfg == nil {
		cfg = config.Default()
	}
	d := Decision{Classification: Classify(in.Task, in.CandidateFiles)}
	mode := in.Mode
	if mode == "" {
		mode = cfg.General.RoutingMode
	}

	// Role and permission.
	switch d.Type {
	case TypeQuestion, TypeArchitecture:
		d.Role, d.Permission = contextpack.RoleAnswer, provider.PermReadOnly
		d.Reasons = append(d.Reasons, "analysis task: read-only, no file changes")
	case TypeReview:
		d.Role, d.Permission = contextpack.RoleReview, provider.PermReadOnly
		d.Reasons = append(d.Reasons, "review task: read-only")
	default:
		d.Role, d.Permission = contextpack.RoleImplement, cfg.Permissions.Policy
		if d.Permission == provider.PermReadOnly {
			d.Reasons = append(d.Reasons, "permissions.policy=read-only: the agent cannot modify files")
		}
	}
	if in.Requirements.Permission != "" && d.Role == contextpack.RoleImplement {
		d.Permission = in.Requirements.Permission
	}

	// Context budget scales with complexity: simple tasks get less context.
	full := cfg.Context.BudgetTokens
	switch d.Complexity {
	case Low:
		d.BudgetTokens, d.MaxFiles = maxInt(1500, full/3), maxInt(3, cfg.Context.MaxFiles/2)
	case Medium:
		d.BudgetTokens, d.MaxFiles = maxInt(2000, full*2/3), cfg.Context.MaxFiles
	default:
		d.BudgetTokens, d.MaxFiles = full, cfg.Context.MaxFiles
	}
	d.Reasons = append(d.Reasons, fmt.Sprintf("%s complexity → context budget ≈%d tokens (estimate), up to %d files", d.Complexity, d.BudgetTokens, d.MaxFiles))
	if d.SecuritySensitive {
		d.Reasons = append(d.Reasons, "security-sensitive task: strict provider eligibility and verification checks apply")
	}

	// Intelligent Provider Decision Engine.
	report, err := selectProvider(in, d.Classification, d.Permission, mode, cfg)
	d.ProviderReport = report
	if err != nil {
		return d, err
	}
	d.Primary = report.SelectedProvider
	d.Reasons = append(d.Reasons, report.SelectionReasons...)

	// Collaboration: a second provider plans and reviews the change.
	if d.Role == contextpack.RoleImplement && in.Agent == "" && in.SessionProvider == "" &&
		mode != config.ModeClaude && mode != config.ModeAntigravity && wantsCollaboration(cfg.Router.Collaboration, d.Classification) {
		if rev, err := SelectReviewer(ReviewerInput{Primary: d.Primary, Providers: in.Providers, Config: cfg, RequireDifferent: true}); err == nil && rev.Reviewer != d.Primary {
			d.Collaborate, d.Partner = true, rev.Reviewer
			d.Review, d.Reviewer = true, rev.Reviewer
			d.Reasons = append(d.Reasons, fmt.Sprintf("collaboration: %s drafts a plan and reviews, %s implements and fixes", rev.Reviewer, d.Primary))
		}
	}

	// Independent review decision.
	switch {
	case d.Collaborate:
		// Planned above.
	case d.Role != contextpack.RoleImplement:
		// Nothing to review.
	case mode == config.ModeCrossReview || cfg.Review.CrossReview == "always":
		d.Review = true
		d.Reasons = append(d.Reasons, "cross-review requested")
	case cfg.Review.CrossReview == "auto" && d.Risk == High:
		d.Review = true
		d.Reasons = append(d.Reasons, "high-risk change → independent read-only review")
	}
	if d.Review && !d.Collaborate {
		revDec, revErr := SelectReviewer(ReviewerInput{
			Primary:                   d.Primary,
			Providers:                 in.Providers,
			Config:                    cfg,
			AllowSameProviderFallback: true,
		})
		if revErr != nil {
			// No provider supports read-only review: disable review honestly with reason.
			d.Review = false
			note := "independent review skipped: " + revErr.Error()
			d.Reasons = append(d.Reasons, note)
			if d.ProviderReport != nil {
				d.ProviderReport.ReviewNote = note
			}
		} else {
			d.Reviewer = revDec.Reviewer
			if revDec.Reason != "" {
				d.Reasons = append(d.Reasons, revDec.Reason)
				if d.ProviderReport != nil {
					d.ProviderReport.ReviewNote = revDec.Reason
				}
			}
		}
	}
	return d, nil
}

// wantsCollaboration reports whether setting (router.collaboration) asks
// for collaboration on a change classified as c: "always" for every change,
// "auto" (the default) for complex or high-risk ones.
func wantsCollaboration(setting string, c Classification) bool {
	switch setting {
	case "always":
		return true
	case "off":
		return false
	}
	switch c.Profile {
	case ProfileComplex, ProfileCritical, ProfileExtreme:
		return true
	}
	return c.Risk == High
}

func maxInt(a, b int) int {
	if a > b {
		return a
	}
	return b
}
