package contextpack

import (
	"strings"
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/retrieval"
)

func TestStablePrefixDeterminismAndDynamicSeparation(t *testing.T) {
	constraints := []string{
		"Work only inside the project directory; do not modify files outside it.",
		"Never read, print or copy secrets (.env files, keys, tokens, credentials).",
	}
	conventions := []MemoryItem{
		{ID: "m-2", Text: "Use table-driven tests for Go packages.", Source: "docs/adr/002.md"},
		{ID: "m-1", Text: "Keep external dependencies minimal.", Source: "docs/adr/001.md"},
	}
	summary := "Files: 42 indexed; languages: Go(40), Markdown(2)\nGo module: example.com/app"

	out1 := Build(Input{
		Task:           "Fix the off-by-one bug in pagination.go",
		Role:           RoleImplement,
		Constraints:    constraints,
		ProjectSummary: summary,
		Conventions:    conventions,
		Memory:         []MemoryItem{{ID: "m-9", Text: "Pagination previously failed on page 0", Summary: true}},
		Selection:      sel(),
		Verification:   []string{"go test ./..."},
		Dedup:          true,
		Compress:       true,
	})
	// Second run with completely different task, different dynamic memory,
	// different verification commands, and reversed convention slice order.
	out2 := Build(Input{
		Task:           "Add rate limiting to the HTTP middleware in server.go",
		Role:           RoleImplement,
		Constraints:    constraints,
		ProjectSummary: summary,
		Conventions:    []MemoryItem{conventions[1], conventions[0]},
		Memory:         []MemoryItem{{ID: "m-10", Text: "Middleware runs before auth", Summary: false}},
		Selection:      sel(),
		Verification:   []string{"go vet ./...", "go test ./internal/server"},
		Dedup:          true,
		Compress:       true,
	})

	if out1.StablePrefix == "" || out1.PrefixHash == "" {
		t.Fatal("stable prefix must not be empty")
	}
	if out1.StablePrefix != out2.StablePrefix || out1.PrefixHash != out2.PrefixHash {
		t.Fatalf("stable prefix changed across tasks:\n---1---\n%s\n---2---\n%s", out1.StablePrefix, out2.StablePrefix)
	}
	if !strings.HasPrefix(out1.Prompt, out1.StablePrefix) || !strings.HasPrefix(out2.Prompt, out2.StablePrefix) {
		t.Fatal("Prompt must begin with StablePrefix")
	}
	// Stable prefix must never contain random fence nonces (<untrusted-data id="...").
	if strings.Contains(out1.StablePrefix, `id="`) {
		t.Fatalf("random fence nonce leaked into stable prefix:\n%s", out1.StablePrefix)
	}
	// Exact user tasks must be preserved verbatim in the dynamic suffix.
	if !strings.Contains(out1.Prompt, "<task>\nFix the off-by-one bug in pagination.go\n</task>") {
		t.Fatal("exact user task 1 not preserved")
	}
	if !strings.Contains(out2.Prompt, "<task>\nAdd rate limiting to the HTTP middleware in server.go\n</task>") {
		t.Fatal("exact user task 2 not preserved")
	}
	// Section ordering: instructions -> project -> conventions -> constraints -> task -> context -> verification.
	order := []string{
		"## Expected output",
		"## Project\n",
		"## Project conventions",
		"## Constraints",
		"<task>",
		"## Relevant context",
		"## Verification",
	}
	prev := -1
	for _, marker := range order {
		idx := strings.Index(out1.Prompt, marker)
		if idx <= prev {
			t.Errorf("section %q at %d is not after previous section %d\n%s", marker, idx, prev, out1.Prompt)
		}
		prev = idx
	}
	if out1.Metrics.StablePrefixBytes != len(out1.StablePrefix) || out1.Metrics.DynamicSuffixBytes <= 0 {
		t.Fatalf("unexpected prefix/dynamic metrics: %+v", out1.Metrics)
	}
}

// buildLegacyV01 reproduces the v0.1 task-first layout for reproducible
// before/after prompt construction benchmarking.
func buildLegacyV01(in Input) string {
	var b strings.Builder
	b.WriteString("<task>\n")
	b.WriteString(strings.TrimSpace(in.Task))
	b.WriteString("\n</task>\n")
	if len(in.Constraints) > 0 {
		b.WriteString("\n## Constraints\n")
		for _, c := range in.Constraints {
			b.WriteString("- " + c + "\n")
		}
	}
	if in.ProjectSummary != "" {
		b.WriteString("\n## Project\n" + in.ProjectSummary + "\n")
	}
	b.WriteString("\n## Expected output\n")
	b.WriteString(expectedOutput(in.Role))
	return b.String()
}

func commonPrefixLen(a, b string) int {
	n := len(a)
	if len(b) < n {
		n = len(b)
	}
	i := 0
	for i < n && a[i] == b[i] {
		i++
	}
	return i
}

func benchPromptInputs() (Input, Input) {
	summary := "Files: 120 indexed; languages: Go(110), Markdown(10)\nGo module: example.com/service\nFrameworks: Cobra\nManifests: go.mod, Makefile\nEntry points: cmd/server/main.go\nTests: 45 files in internal/api, internal/store, internal/auth"
	constraints := []string{
		"Work only inside the project directory; do not modify files outside it.",
		"Never read, print or copy secrets (.env files, keys, tokens, credentials).",
		"Do not run destructive or remote-changing commands (git push, git reset --hard, rm -rf, publishing, deployments).",
	}
	conventions := []MemoryItem{
		{ID: "m-1", Text: "Use table-driven tests for all packages.", Source: "docs/adr/001.md"},
		{ID: "m-2", Text: "Return wrapped errors with context; never panic in library code.", Source: "docs/adr/002.md"},
		{ID: "m-3", Text: "Keep third-party dependencies minimal.", Source: "docs/adr/003.md"},
	}
	s := retrieval.Selection{Files: []retrieval.SelectedFile{
		{Path: "internal/api/handler.go", Mode: retrieval.ModeFull, Reasons: []string{"named in task"}, Chunks: []retrieval.Chunk{
			{Path: "internal/api/handler.go", StartLine: 1, EndLine: 25, Kind: "full", Content: body},
		}},
	}}
	in1 := Input{
		Task:           "Fix off-by-one pagination bug in internal/api/handler.go",
		Role:           RoleImplement,
		Constraints:    constraints,
		ProjectSummary: summary,
		Conventions:    conventions,
		Selection:      s,
		Verification:   []string{"go build ./...", "go vet ./...", "go test ./internal/api"},
		Dedup:          true,
		Compress:       true,
	}
	in2 := in1
	in2.Task = "Add request timeout validation in internal/api/handler.go"
	return in1, in2
}

// BenchmarkPromptConstructionLegacyV01 measures v0.1 task-first prompt building
// and shared prefix bytes across two consecutive distinct tasks.
func BenchmarkPromptConstructionLegacyV01(b *testing.B) {
	in1, in2 := benchPromptInputs()
	b.ReportAllocs()
	var shared int64
	for i := 0; i < b.N; i++ {
		p1 := buildLegacyV01(in1)
		p2 := buildLegacyV01(in2)
		shared += int64(commonPrefixLen(p1, p2))
	}
	b.ReportMetric(float64(shared)/float64(b.N), "shared_prefix_bytes/op")
}

// BenchmarkPromptConstructionStablePrefixV02 measures v0.2 stable-prefix prompt
// building and shared prefix bytes across two consecutive distinct tasks.
func BenchmarkPromptConstructionStablePrefixV02(b *testing.B) {
	in1, in2 := benchPromptInputs()
	b.ReportAllocs()
	var shared, prefixBytes int64
	for i := 0; i < b.N; i++ {
		o1 := Build(in1)
		o2 := Build(in2)
		shared += int64(commonPrefixLen(o1.Prompt, o2.Prompt))
		prefixBytes += int64(o1.Metrics.StablePrefixBytes)
	}
	b.ReportMetric(float64(shared)/float64(b.N), "shared_prefix_bytes/op")
	b.ReportMetric(float64(prefixBytes)/float64(b.N), "stable_prefix_bytes/op")
}
