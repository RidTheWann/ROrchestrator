package index

import (
	"bufio"
	"encoding/json"
	"fmt"
	"os"
	"path"
	"path/filepath"
	"regexp"
	"sort"
	"strings"
)

// ProjectMap is the compact, persistent summary of the project.
type ProjectMap struct {
	Languages    map[string]int      `json:"languages"`
	Frameworks   []string            `json:"frameworks,omitempty"`
	Dependencies []string            `json:"dependencies,omitempty"`
	Manifests    []string            `json:"manifests,omitempty"`
	EntryPoints  []string            `json:"entry_points,omitempty"`
	TestFiles    int                 `json:"test_files"`
	TestDirs     []string            `json:"test_dirs,omitempty"`
	APIContracts []string            `json:"api_contracts,omitempty"`
	SchemaFiles  []string            `json:"schema_files,omitempty"`
	Decisions    []string            `json:"decisions,omitempty"`
	Docs         []string            `json:"docs,omitempty"`
	Interfaces   []string            `json:"interfaces,omitempty"`
	GoModule     string              `json:"go_module,omitempty"`
	ModuleGraph  map[string][]string `json:"module_graph,omitempty"`
	TopDirs      map[string]int      `json:"top_dirs"`
	TotalFiles   int                 `json:"total_files"`
	TotalTokens  int                 `json:"total_tokens"` // estimated
}

var frameworkHints = map[string]string{
	"react": "React", "next": "Next.js", "vue": "Vue", "nuxt": "Nuxt", "svelte": "Svelte", "@angular/core": "Angular",
	"express": "Express", "fastify": "Fastify", "@nestjs/core": "NestJS", "electron": "Electron", "vite": "Vite",
	"jest": "Jest", "vitest": "Vitest", "mocha": "Mocha", "prisma": "Prisma", "typeorm": "TypeORM",
	"django": "Django", "flask": "Flask", "fastapi": "FastAPI", "pytest": "pytest", "sqlalchemy": "SQLAlchemy",
	"github.com/gin-gonic/gin": "Gin", "github.com/labstack/echo": "Echo", "github.com/gofiber/fiber": "Fiber",
	"github.com/spf13/cobra": "Cobra", "google.golang.org/grpc": "gRPC", "gorm.io/gorm": "GORM",
	"github.com/go-chi/chi": "chi", "actix-web": "Actix", "axum": "Axum", "tokio": "Tokio", "rocket": "Rocket",
	"spring-boot": "Spring Boot", "rails": "Rails",
}

// BuildProjectMap derives the project summary from indexed files plus a few
// well-known manifests.
func BuildProjectMap(idx *Index) ProjectMap {
	m := ProjectMap{Languages: map[string]int{}, TopDirs: map[string]int{}, ModuleGraph: map[string][]string{}}
	testDirs := map[string]bool{}
	deps := map[string]bool{}
	frameworks := map[string]bool{}
	for _, p := range idx.SortedPaths() {
		f := idx.Files[p]
		m.TotalFiles++
		m.TotalTokens += f.Tokens
		if f.Lang != "" {
			m.Languages[f.Lang]++
		}
		top := strings.SplitN(p, "/", 2)[0]
		if strings.Contains(p, "/") {
			m.TopDirs[top+"/"]++
		}
		base := path.Base(p)
		lower := strings.ToLower(p)
		switch {
		case f.IsTest:
			m.TestFiles++
			testDirs[path.Dir(p)] = true
		}
		switch base {
		case "go.mod", "package.json", "Cargo.toml", "pyproject.toml", "requirements.txt", "setup.py", "pom.xml",
			"build.gradle", "build.gradle.kts", "Gemfile", "composer.json", "Makefile", "Dockerfile", "docker-compose.yml",
			"CMakeLists.txt", "deno.json", "mix.exs":
			m.Manifests = append(m.Manifests, p)
		}
		if f.IsMain || isEntryName(p) {
			m.EntryPoints = append(m.EntryPoints, p)
		}
		if isAPIContract(lower, f.Lang) {
			m.APIContracts = append(m.APIContracts, p)
		}
		if f.Lang == "SQL" || f.Lang == "Prisma" || strings.Contains(lower, "migration") || strings.Contains(lower, "schema.rb") {
			m.SchemaFiles = append(m.SchemaFiles, p)
		}
		if strings.Contains(lower, "adr/") || strings.Contains(lower, "decisions/") || strings.Contains(base, "ARCHITECTURE") || strings.HasPrefix(strings.ToLower(base), "adr-") {
			m.Decisions = append(m.Decisions, p)
		}
		if f.Lang == "Markdown" && (!strings.Contains(p, "/") || strings.HasPrefix(lower, "docs/")) {
			m.Docs = append(m.Docs, p)
		}
		if !f.IsTest {
			for _, s := range f.Symbols {
				if (s.Kind == "interface" || s.Kind == "service") && s.Exported {
					m.Interfaces = append(m.Interfaces, fmt.Sprintf("%s (%s:%d)", s.Name, p, s.Line))
				}
			}
		}
	}
	readManifests(idx.Root, &m, deps, frameworks)
	// Go module relationship graph (internal packages only).
	if m.GoModule != "" {
		graph := map[string]map[string]bool{}
		for _, f := range idx.Files {
			if f.Lang != "Go" || f.IsTest {
				continue
			}
			for _, imp := range f.Imports {
				if strings.HasPrefix(imp, m.GoModule+"/") || imp == m.GoModule {
					target := strings.TrimPrefix(strings.TrimPrefix(imp, m.GoModule), "/")
					if target == "" {
						target = "."
					}
					if graph[f.Package] == nil {
						graph[f.Package] = map[string]bool{}
					}
					graph[f.Package][target] = true
				}
			}
		}
		for k, v := range graph {
			m.ModuleGraph[k] = sortedKeys(v)
		}
	}
	m.Dependencies = sortedKeys(deps)
	m.Frameworks = sortedKeys(frameworks)
	m.TestDirs = sortedKeys(testDirs)
	if len(m.TestDirs) > 20 {
		m.TestDirs = m.TestDirs[:20]
	}
	if len(m.Interfaces) > 60 {
		m.Interfaces = m.Interfaces[:60]
	}
	return m
}

func isEntryName(p string) bool {
	switch p {
	case "main.py", "app.py", "manage.py", "index.js", "index.ts", "server.js", "server.ts", "src/main.rs",
		"src/lib.rs", "src/index.ts", "src/index.js", "src/main.ts", "src/main.tsx", "src/App.tsx", "Program.cs":
		return true
	}
	return strings.HasSuffix(p, "/__main__.py")
}

func isAPIContract(lower, lang string) bool {
	base := path.Base(lower)
	return lang == "Protocol Buffers" || lang == "GraphQL" || strings.Contains(base, "openapi") ||
		strings.Contains(base, "swagger") || strings.HasSuffix(base, ".graphql")
}

var goRequireRe = regexp.MustCompile(`^\s*([\w./\-]+)\s+v[\w.\-+]+`)

func readManifests(root string, m *ProjectMap, deps, frameworks map[string]bool) {
	addDep := func(name string) {
		deps[name] = true
		if fw, ok := frameworkHints[name]; ok {
			frameworks[fw] = true
		}
		for prefix, fw := range frameworkHints {
			if strings.Contains(prefix, "/") && strings.HasPrefix(name, prefix) {
				frameworks[fw] = true
			}
		}
	}
	if f, err := os.Open(filepath.Join(root, "go.mod")); err == nil {
		sc := bufio.NewScanner(f)
		inReq := false
		for sc.Scan() {
			l := strings.TrimSpace(sc.Text())
			switch {
			case strings.HasPrefix(l, "module "):
				m.GoModule = strings.TrimSpace(strings.TrimPrefix(l, "module "))
			case l == "require (":
				inReq = true
			case inReq && l == ")":
				inReq = false
			case inReq || strings.HasPrefix(l, "require "):
				l = strings.TrimPrefix(l, "require ")
				if strings.Contains(l, "// indirect") {
					continue
				}
				if mm := goRequireRe.FindStringSubmatch(l); mm != nil {
					addDep(mm[1])
				}
			}
		}
		f.Close()
	}
	if b, err := os.ReadFile(filepath.Join(root, "package.json")); err == nil {
		var pj struct {
			Dependencies    map[string]string `json:"dependencies"`
			DevDependencies map[string]string `json:"devDependencies"`
		}
		if json.Unmarshal(b, &pj) == nil {
			for k := range pj.Dependencies {
				addDep(k)
			}
			for k := range pj.DevDependencies {
				addDep(k)
			}
		}
	}
	if b, err := os.ReadFile(filepath.Join(root, "requirements.txt")); err == nil {
		for _, l := range strings.Split(string(b), "\n") {
			l = strings.TrimSpace(l)
			if l == "" || strings.HasPrefix(l, "#") || strings.HasPrefix(l, "-") {
				continue
			}
			name := strings.ToLower(regexp.MustCompile(`[<>=!~\[; ]`).Split(l, 2)[0])
			addDep(name)
		}
	}
	if b, err := os.ReadFile(filepath.Join(root, "pyproject.toml")); err == nil {
		for _, l := range strings.Split(string(b), "\n") {
			l = strings.TrimSpace(strings.Trim(strings.TrimSpace(l), `",`))
			for hint := range frameworkHints {
				if strings.HasPrefix(strings.ToLower(l), hint) && !strings.Contains(hint, "/") {
					addDep(hint)
				}
			}
		}
	}
	if b, err := os.ReadFile(filepath.Join(root, "Cargo.toml")); err == nil {
		inDeps := false
		for _, l := range strings.Split(string(b), "\n") {
			l = strings.TrimSpace(l)
			if strings.HasPrefix(l, "[") {
				inDeps = strings.Contains(l, "dependencies")
				continue
			}
			if inDeps {
				if k, _, ok := strings.Cut(l, "="); ok {
					addDep(strings.TrimSpace(k))
				}
			}
		}
	}
	if len(deps) > 80 {
		// Keep the map compact; frameworks are already extracted.
		keys := sortedKeys(deps)
		for _, k := range keys[80:] {
			delete(deps, k)
		}
	}
}

func sortedKeys(m map[string]bool) []string {
	out := make([]string, 0, len(m))
	for k := range m {
		out = append(out, k)
	}
	sort.Strings(out)
	return out
}

// Summary renders the project map as compact text for prompts.
func (m ProjectMap) Summary(maxLines int) string {
	var lines []string
	langs := make([]string, 0, len(m.Languages))
	for l, n := range m.Languages {
		if IsCodeLanguage(l) {
			langs = append(langs, fmt.Sprintf("%s(%d)", l, n))
		}
	}
	sort.Slice(langs, func(i, j int) bool { return langs[i] < langs[j] })
	lines = append(lines, fmt.Sprintf("Files: %d indexed; languages: %s", m.TotalFiles, strings.Join(langs, ", ")))
	if m.GoModule != "" {
		lines = append(lines, "Go module: "+m.GoModule)
	}
	if len(m.Frameworks) > 0 {
		lines = append(lines, "Frameworks: "+strings.Join(m.Frameworks, ", "))
	}
	if len(m.Manifests) > 0 {
		lines = append(lines, "Manifests: "+joinMax(m.Manifests, 10))
	}
	if len(m.EntryPoints) > 0 {
		lines = append(lines, "Entry points: "+joinMax(m.EntryPoints, 10))
	}
	if m.TestFiles > 0 {
		lines = append(lines, fmt.Sprintf("Tests: %d files in %s", m.TestFiles, joinMax(m.TestDirs, 8)))
	}
	if len(m.APIContracts) > 0 {
		lines = append(lines, "API contracts: "+joinMax(m.APIContracts, 8))
	}
	if len(m.SchemaFiles) > 0 {
		lines = append(lines, "DB schema: "+joinMax(m.SchemaFiles, 8))
	}
	if len(m.Decisions) > 0 {
		lines = append(lines, "Architecture decisions: "+joinMax(m.Decisions, 8))
	}
	if maxLines > 0 && len(lines) > maxLines {
		lines = lines[:maxLines]
	}
	return strings.Join(lines, "\n")
}

func joinMax(s []string, n int) string {
	if len(s) <= n {
		return strings.Join(s, ", ")
	}
	return strings.Join(s[:n], ", ") + fmt.Sprintf(", … (+%d)", len(s)-n)
}
