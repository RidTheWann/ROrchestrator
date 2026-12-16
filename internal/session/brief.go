package session

import (
	"crypto/sha256"
	"encoding/hex"
	"fmt"
	"sort"
	"strings"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/tokens"
)

// Context layers. ROrchestrator assembles provider prompts from four layers;
// this file builds Layer 2 for a session.
//
//	Layer 1  Project context   stable architecture, conventions, rules
//	                           (contextpack stable prefix, project memory)
//	Layer 2  Session context   task, decisions, progress, pending work,
//	                           provider ownership (this brief)
//	Layer 3  Task context      files and chunks retrieved for the task
//	Layer 4  Execution context failing checks, diffs, tool output
//	                           (contextpack attachments)
//
// Layer 2 is sent only when a provider starts a native session that must
// continue existing ROrchestrator work (a cross-provider transfer, or a
// native session the CLI lost). A natively resumed session already holds
// its history, and a brand-new session has none, so neither receives it.

// BriefOptions configure a session brief.
type BriefOptions struct {
	// Task is the request the brief accompanies (for relevance scoring).
	Task string
	// BudgetTokens caps the brief (estimated); <= 0 uses 1200.
	BudgetTokens int
	// IncludedFiles are files already sent in Layer 3: they are referenced,
	// not repeated.
	IncludedFiles []string
}

// Brief is a compact, deterministic Layer 2 context package.
type Brief struct {
	Text    string `json:"text"`
	Tokens  int    `json:"tokens_est"`
	Items   int    `json:"items"`
	Dropped int    `json:"dropped"`
	// Hash identifies the package content (local fingerprint).
	Hash string `json:"hash"`
}

type briefItem struct {
	section string
	text    string
	prio    float64 // base priority of the section
	score   float64
	order   int
}

var sectionOrder = []string{"Origin", "Task", "Decisions", "Pending work", "Verification", "Files modified", "Progress", "Last result"}

var sectionPrio = map[string]float64{
	"Origin": 10, "Task": 9, "Decisions": 7, "Pending work": 7, "Verification": 6,
	"Files modified": 5, "Progress": 3, "Last result": 2,
}

// BuildBrief builds the Layer 2 context package of sess: the most relevant
// facts first, deduplicated, within the token budget. The output depends
// only on its inputs.
func BuildBrief(sess *Session, o BriefOptions) Brief {
	budget := o.BudgetTokens
	if budget <= 0 {
		budget = 1200
	}
	var items []briefItem
	add := func(section, text string) {
		text = strings.TrimSpace(text)
		if text == "" {
			return
		}
		items = append(items, briefItem{section: section, text: text, prio: sectionPrio[section], order: len(items)})
	}

	origin := fmt.Sprintf("Continues ROrchestrator session %s, previously run by %s", sess.ID, sess.Provider)
	if sess.Transfer != nil {
		origin = fmt.Sprintf("Continues ROrchestrator session %s, previously run by %s", sess.Transfer.FromSession, sess.Transfer.FromProvider)
		if sess.Transfer.FromModel != "" {
			origin += " (model " + sess.Transfer.FromModel + ")"
		}
	}
	add("Origin", origin+". Its native conversation is not available here; this summary replaces it.")
	add("Task", sess.State.Task)
	if c := sess.TaskClass; c != nil && (c.Category != "" || c.Complexity != "") {
		add("Task", strings.TrimSpace(fmt.Sprintf("Classified as %s, %s complexity", c.Category, c.Complexity)))
	}
	for _, d := range sess.State.Decisions {
		add("Decisions", d)
	}
	for _, p := range sess.State.PendingWork {
		add("Pending work", p)
	}
	failing := map[string]bool{}
	if v := sess.State.Verification; v != nil {
		for _, f := range v.Failing {
			failing["verification failed: "+f] = true
		}
	}
	for _, e := range sess.State.OutstandingErrors {
		if failing[e] {
			continue // stated once, under Verification
		}
		add("Pending work", "Unresolved: "+e)
	}
	if v := sess.State.Verification; v != nil {
		line := fmt.Sprintf("%d checks ran, %d failed", v.Ran, v.Failed)
		if v.Passed {
			line = fmt.Sprintf("%d checks ran, all passed", v.Ran)
		}
		if len(v.Failing) > 0 {
			line += "; failing: " + strings.Join(v.Failing, ", ")
		}
		add("Verification", line)
	}
	if e := sess.LastExecution; e != nil && e.Interrupted {
		add("Verification", "The last execution was interrupted before it finished; the workspace may contain partial changes")
	}
	included := map[string]bool{}
	for _, f := range o.IncludedFiles {
		included[f] = true
	}
	for _, f := range sess.State.FilesTouched {
		if included[f] {
			add("Files modified", f+" (current content included below)")
		} else {
			add("Files modified", f)
		}
	}
	if sess.Transfer != nil {
		for _, l := range sess.Transfer.Progress {
			add("Progress", l)
		}
	}
	for _, l := range ProgressLines(sess.Turns, 8) {
		add("Progress", l)
	}
	add("Last result", truncateRunes(sess.State.LastResult, 600))

	// Deduplicate identical facts (normalized).
	seen := map[string]bool{}
	uniq := items[:0]
	for _, it := range items {
		k := strings.ToLower(strings.Join(strings.Fields(it.text), " "))
		if seen[k] {
			continue
		}
		seen[k] = true
		uniq = append(uniq, it)
	}
	items = uniq

	// Relevance: base priority plus overlap with the current task.
	terms := termSet(o.Task)
	for i := range items {
		items[i].score = items[i].prio + 2*overlap(terms, items[i].text)
	}
	ranked := append([]briefItem(nil), items...)
	sort.SliceStable(ranked, func(i, j int) bool {
		if ranked[i].score != ranked[j].score {
			return ranked[i].score > ranked[j].score
		}
		return ranked[i].order < ranked[j].order
	})

	header := "## Session context (ROrchestrator)\n"
	used := tokens.Estimate(header)
	keep := map[int]bool{}
	dropped := 0
	for _, it := range ranked {
		cost := tokens.Estimate("- "+it.text+"\n") + 1
		if used+cost > budget {
			dropped++
			continue
		}
		used += cost
		keep[it.order] = true
	}

	var b strings.Builder
	b.WriteString(header)
	n := 0
	for _, sec := range sectionOrder {
		first := true
		for _, it := range items {
			if it.section != sec || !keep[it.order] {
				continue
			}
			if first {
				b.WriteString("\n" + sec + ":\n")
				first = false
			}
			b.WriteString("- " + it.text + "\n")
			n++
		}
	}
	if dropped > 0 {
		fmt.Fprintf(&b, "\n(%d lower-priority items omitted to stay within the context budget.)\n", dropped)
	}
	text := b.String()
	sum := sha256.Sum256([]byte(text))
	return Brief{Text: text, Tokens: tokens.Estimate(text), Items: n, Dropped: dropped, Hash: hex.EncodeToString(sum[:8])}
}

// ProgressLines summarizes the last max turns, one line each (no prompt
// content beyond the truncated task already stored).
func ProgressLines(turns []Turn, max int) []string {
	if len(turns) > max {
		turns = turns[len(turns)-max:]
	}
	out := make([]string, 0, len(turns))
	for _, t := range turns {
		line := fmt.Sprintf("%s %s: %s", t.At.UTC().Format("01-02 15:04"), t.Role, t.Status)
		if t.Model != "" {
			line += " (" + t.Model + ")"
		}
		out = append(out, line)
	}
	return out
}

func termSet(s string) map[string]bool {
	out := map[string]bool{}
	for _, w := range strings.FieldsFunc(strings.ToLower(s), func(r rune) bool {
		return (r < 'a' || r > 'z') && (r < '0' || r > '9') && r != '_' && r != '.' && r != '/'
	}) {
		if len(w) >= 3 && !stopWords[w] {
			out[w] = true
		}
	}
	return out
}

var stopWords = map[string]bool{"the": true, "and": true, "for": true, "with": true, "this": true, "that": true, "from": true, "into": true, "are": true, "was": true}

// overlap is the share of the item's terms that occur in the task (0..1).
func overlap(task map[string]bool, text string) float64 {
	if len(task) == 0 {
		return 0
	}
	ts := termSet(text)
	if len(ts) == 0 {
		return 0
	}
	hit := 0
	for w := range ts {
		if task[w] {
			hit++
		}
	}
	return float64(hit) / float64(len(ts))
}

func truncateRunes(s string, n int) string {
	r := []rune(strings.TrimSpace(s))
	if len(r) <= n {
		return string(r)
	}
	return string(r[:n]) + "…"
}

// NewTransfer creates a session for target that continues src through a
// context transfer. The native session is never copied: the new session
// starts a fresh native session and receives a context package once. The
// caller records the change on src (RecordTransfer) and saves both.
func NewTransfer(src *Session, targetProvider, targetAccount, reason string) *Session {
	now := time.Now().UTC()
	// Keep the source's working directory (e.g. an isolated worktree the
	// work lives in); only a record without one falls back to the root.
	workDir := src.WorkDir
	if workDir == "" {
		workDir = src.ProjectRoot
	}
	dst := New(targetProvider, src.ProjectRoot, src.Fingerprint, src.Branch, workDir)
	dst.AccountID = targetAccount
	dst.ParentSessionID = src.ID
	dst.Title = src.Title
	dst.State = State{
		Task:              src.State.Task,
		FilesTouched:      append([]string(nil), src.State.FilesTouched...),
		OutstandingErrors: append([]string(nil), src.State.OutstandingErrors...),
		LastResult:        src.State.LastResult,
		Decisions:         append([]string(nil), src.State.Decisions...),
		PendingWork:       append([]string(nil), src.State.PendingWork...),
	}
	if v := src.State.Verification; v != nil {
		cp := *v
		cp.Failing = append([]string(nil), v.Failing...)
		dst.State.Verification = &cp
	}
	if src.TaskClass != nil {
		tc := *src.TaskClass
		dst.TaskClass = &tc
	}
	if src.LastExecution != nil && src.LastExecution.Interrupted {
		le := *src.LastExecution
		dst.LastExecution = &le
	}
	dst.ContextVersion = src.ContextVersion + 1
	dst.Transfer = &Transfer{FromSession: src.ID, FromProvider: src.Provider, FromAccount: src.AccountID, FromModel: src.Model, At: now,
		Progress: ProgressLines(src.Turns, 8)}
	change := ProviderChange{At: now, FromSession: src.ID, ToSession: dst.ID, From: src.Identity(), To: dst.Identity(), Reason: reason}
	dst.ProviderChanges = append(append([]ProviderChange(nil), src.ProviderChanges...), change)
	return dst
}

// RecordTransfer appends the provider change to the source session.
func RecordTransfer(src, dst *Session, reason string) {
	src.ProviderChanges = append(src.ProviderChanges, ProviderChange{
		At: time.Now().UTC(), FromSession: src.ID, ToSession: dst.ID, From: src.Identity(), To: dst.Identity(), Reason: reason})
}
