// Package router classifies tasks and decides how to execute them: which
// provider, which role and permission level, how much context to retrieve,
// and whether an independent review is warranted. The default strategy uses
// exactly one provider call per task; a second (review) call is added only
// when risk or explicit configuration justifies it.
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

// Classification describes a task.
type Classification struct {
	Type       string   `json:"type"`
	Complexity string   `json:"complexity"`
	Risk       string   `json:"risk"`
	Signals    []string `json:"signals"`
}

// Availability of a provider at routing time.
type Availability struct {
	Name      string
	Installed bool
	Auth      provider.AuthState
	Enabled   bool
}

// Usable reports whether the provider can be invoked.
func (a Availability) Usable() bool {
	return a.Enabled && a.Installed && a.Auth != provider.AuthMissing
}

// Input to routing.
type Input struct {
	Task string
	// Mode overrides config routing (from --agent / --mode flags).
	Mode string
	// Agent is an explicit provider choice (--agent).
	Agent string
	// CandidateFiles is the number of relevant files found by retrieval.
	CandidateFiles int
	Providers      []Availability
	Config         *config.Config
}

// Decision is the routing outcome.
type Decision struct {
	Classification
	Role         string   `json:"role"`
	Permission   string   `json:"permission"`
	Primary      string   `json:"primary"`
	Review       bool     `json:"review"`
	Reviewer     string   `json:"reviewer,omitempty"`
	BudgetTokens int      `json:"budget_tokens"`
	MaxFiles     int      `json:"max_files"`
	Reasons      []string `json:"reasons"`
}

var (
	questionStart = regexp.MustCompile(`(?i)^\s*(what|why|how|where|which|who|when|does|do|is|are|can|could|should|explain|describe|summari[sz]e|tell me|show me|list)\b`)
	// strongQuestion starts are questions even when they mention identifiers
	// that look like verbs ("Where is Add implemented?").
	strongQuestion = regexp.MustCompile(`(?i)^\s*(what|why|where|which|who|when|explain|describe|summari[sz]e|how (does|do|is|are|can|did|would)|is there|are there|does|do)\b`)
	actionWords    = regexp.MustCompile(`(?i)\b(add|implement|create|build|write|fix|change|modify|update|remove|delete|rename|refactor|migrate|replace|introduce|support|convert|upgrade|optimi[sz]e)\b`)
)

var typeKeywords = []struct {
	typ   string
	words []string
}{
	{TypeReview, []string{"review", "audit", "inspect the changes", "code review"}},
	{TypeArchitecture, []string{"architecture", "architect", "design a", "design the", "system design", "trade-off", "tradeoff", "propose", "evaluate options", "high-level plan", "roadmap"}},
	{TypeBugfix, []string{"fix", "bug", "crash", "error", "exception", "fails", "failing", "broken", "regression", "incorrect", "wrong", "panic", "doesn't work", "does not work", "issue"}},
	{TypeRefactor, []string{"refactor", "restructure", "rename", "extract", "clean up", "cleanup", "simplify", "deduplicate", "reorganize", "split", "migrate"}},
	{TypeTest, []string{"add tests", "write tests", "unit test", "test coverage", "coverage", "integration test", "e2e"}},
	{TypeDocs, []string{"readme", "documentation", "document ", "docstring", "comments", "changelog", "docs"}},
	{TypeFeature, []string{"add", "implement", "create", "build", "support", "introduce", "new feature", "endpoint", "command"}},
}

var securityWords = []string{"security", "vulnerab", "auth", "login", "password", "credential", "secret", "token", "crypto",
	"encrypt", "decrypt", "sanitiz", "injection", "xss", "csrf", "permission", "privilege", "access control", "oauth", "jwt",
	"session cookie", "payment", "billing", "migration", "delete data", "drop table"}

var bigWords = []string{"entire", "whole codebase", "all files", "across the", "every ", "rewrite", "redesign", "migrate", "overhaul", "end-to-end", "multi-module"}

// Classify analyses the task text and retrieval size.
func Classify(task string, candidateFiles int) Classification {
	l := strings.ToLower(task)
	c := Classification{Type: TypeFeature}
	isQuestion := strongQuestion.MatchString(task) ||
		(questionStart.MatchString(task) || strings.HasSuffix(strings.TrimSpace(task), "?")) && !actionWords.MatchString(task)
	if isQuestion {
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
	return c
}

func firstContained(s string, words []string) string {
	for _, w := range words {
		if containsWord(s, w) {
			return w
		}
	}
	return ""
}

// containsWord matches w at a word start (so "add" does not match "address").
func containsWord(s, w string) bool {
	idx := 0
	for {
		i := strings.Index(s[idx:], w)
		if i < 0 {
			return false
		}
		pos := idx + i
		if pos == 0 || !isWordChar(s[pos-1]) {
			return true
		}
		idx = pos + 1
	}
}

func isWordChar(b byte) bool {
	return b == '_' || b >= 'a' && b <= 'z' || b >= 'A' && b <= 'Z' || b >= '0' && b <= '9'
}

// ErrNoProvider is returned when no usable provider exists.
var ErrNoProvider = errors.New("no usable provider")

// Route classifies the task and builds the execution decision.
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

	usable := map[string]bool{}
	var order []string
	for _, p := range in.Providers {
		if p.Usable() {
			usable[p.Name] = true
		}
	}
	for _, name := range []string{"claude", "antigravity"} {
		if usable[name] {
			order = append(order, name)
		}
	}

	pick := func(name, why string) error {
		if !usable[name] {
			return fmt.Errorf("%w: %s is not installed, enabled and authenticated (run `rorch doctor`)", ErrNoProvider, name)
		}
		d.Primary = name
		d.Reasons = append(d.Reasons, why)
		return nil
	}
	switch {
	case in.Agent != "":
		if err := pick(in.Agent, "provider chosen explicitly with --agent"); err != nil {
			return d, err
		}
	case mode == config.ModeClaude || mode == config.ModeAntigravity:
		if err := pick(mode, "routing mode "+mode); err != nil {
			return d, err
		}
	case mode == config.ModeManual:
		return d, fmt.Errorf("routing mode is manual: choose a provider with --agent claude|antigravity")
	default:
		if dp := cfg.General.DefaultProvider; dp != "auto" && usable[dp] {
			_ = pick(dp, "general.default_provider="+dp)
		} else if len(order) > 0 {
			_ = pick(order[0], "auto: first usable provider ("+strings.Join(order, ", ")+")")
		} else {
			return d, fmt.Errorf("%w: install and sign in to Claude Code (`claude`) or Antigravity (`agy`); run `rorch doctor`", ErrNoProvider)
		}
	}

	// Independent review decision.
	switch {
	case d.Role != contextpack.RoleImplement:
		// Nothing to review.
	case mode == config.ModeCrossReview || cfg.Review.CrossReview == "always":
		d.Review = true
		d.Reasons = append(d.Reasons, "cross-review requested")
	case cfg.Review.CrossReview == "auto" && d.Risk == High:
		d.Review = true
		d.Reasons = append(d.Reasons, "high-risk change → independent read-only review")
	}
	if d.Review {
		d.Reviewer = chooseReviewer(cfg.Review.Reviewer, d.Primary, order)
		if d.Reviewer == d.Primary {
			d.Reasons = append(d.Reasons, "reviewer uses the same provider in a fresh, read-only session (no other provider usable)")
		}
	}
	return d, nil
}

func chooseReviewer(pref, primary string, order []string) string {
	if pref != "auto" {
		for _, o := range order {
			if o == pref {
				return pref
			}
		}
	}
	for _, o := range order {
		if o != primary {
			return o
		}
	}
	return primary
}

func maxInt(a, b int) int {
	if a > b {
		return a
	}
	return b
}
