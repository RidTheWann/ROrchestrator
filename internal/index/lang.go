package index

import (
	"path"
	"strings"
)

var extLang = map[string]string{
	".go": "Go", ".py": "Python", ".js": "JavaScript", ".jsx": "JavaScript", ".mjs": "JavaScript", ".cjs": "JavaScript",
	".ts": "TypeScript", ".tsx": "TypeScript", ".mts": "TypeScript", ".rs": "Rust", ".java": "Java", ".kt": "Kotlin",
	".kts": "Kotlin", ".scala": "Scala", ".cs": "C#", ".c": "C", ".h": "C", ".cc": "C++", ".cpp": "C++", ".cxx": "C++",
	".hpp": "C++", ".hh": "C++", ".rb": "Ruby", ".php": "PHP", ".swift": "Swift", ".m": "Objective-C", ".dart": "Dart",
	".lua": "Lua", ".luau": "Luau", ".sh": "Shell", ".bash": "Shell", ".zsh": "Shell", ".ps1": "PowerShell", ".sql": "SQL",
	".proto": "Protocol Buffers", ".graphql": "GraphQL", ".gql": "GraphQL", ".vue": "Vue", ".svelte": "Svelte",
	".html": "HTML", ".css": "CSS", ".scss": "SCSS", ".md": "Markdown", ".rst": "reStructuredText",
	".yaml": "YAML", ".yml": "YAML", ".toml": "TOML", ".json": "JSON", ".xml": "XML", ".tf": "Terraform",
	".ex": "Elixir", ".exs": "Elixir", ".erl": "Erlang", ".hs": "Haskell", ".ml": "OCaml", ".clj": "Clojure",
	".r": "R", ".jl": "Julia", ".zig": "Zig", ".nim": "Nim", ".prisma": "Prisma",
}

var nameLang = map[string]string{
	"Makefile": "Make", "Dockerfile": "Dockerfile", "CMakeLists.txt": "CMake", "Rakefile": "Ruby", "Gemfile": "Ruby",
	"go.mod": "Go Module", "Justfile": "Just", "justfile": "Just",
}

// Language returns the language name for a path, or "" if unknown.
func Language(p string) string {
	base := path.Base(p)
	if l, ok := nameLang[base]; ok {
		return l
	}
	return extLang[strings.ToLower(path.Ext(p))]
}

// IsCodeLanguage reports whether lang is a programming language (rather than
// documentation or data).
func IsCodeLanguage(lang string) bool {
	switch lang {
	case "", "Markdown", "reStructuredText", "YAML", "TOML", "JSON", "XML", "HTML", "CSS", "SCSS", "Go Module", "Make", "Dockerfile", "CMake", "Just":
		return false
	}
	return true
}

// IsTestPath reports whether p looks like a test file.
func IsTestPath(p string) bool {
	l := strings.ToLower(p)
	base := path.Base(l)
	switch {
	case strings.HasSuffix(base, "_test.go"), strings.HasPrefix(base, "test_") && strings.HasSuffix(base, ".py"),
		strings.HasSuffix(base, "_test.py"), strings.Contains(base, ".test."), strings.Contains(base, ".spec."),
		strings.HasSuffix(base, "test.java"), strings.HasSuffix(base, "tests.cs"), strings.HasSuffix(base, "_spec.rb"),
		strings.HasSuffix(base, "_test.rb"), strings.HasSuffix(base, "test.kt"):
		return true
	}
	for _, seg := range strings.Split(path.Dir(l), "/") {
		if seg == "test" || seg == "tests" || seg == "__tests__" || seg == "spec" {
			return true
		}
	}
	return false
}

// defaultExcludedDirs are never indexed even when not git-ignored.
var defaultExcludedDirs = map[string]bool{
	".git": true, ".rorch": true, "node_modules": true, "vendor": true, "dist": true, "build": true, "out": true,
	"target": true, "__pycache__": true, ".venv": true, "venv": true, ".tox": true, ".mypy_cache": true,
	".pytest_cache": true, ".next": true, ".nuxt": true, ".gradle": true, ".idea": true, ".vscode": true,
	"coverage": true, ".terraform": true, "bower_components": true, ".cache": true, ".turbo": true, "Pods": true,
}

// defaultExcludedNames are generated/lock/minified files that waste context.
var defaultExcludedNames = []string{
	"*.min.js", "*.min.css", "*.map", "*.lock", "package-lock.json", "pnpm-lock.yaml", "yarn.lock", "go.sum",
	"Cargo.lock", "poetry.lock", "composer.lock", "Gemfile.lock", "*.pb.go", "*_pb2.py", "*.snap",
	"*.png", "*.jpg", "*.jpeg", "*.gif", "*.ico", "*.pdf", "*.zip", "*.gz", "*.tar", "*.woff", "*.woff2", "*.ttf",
	"*.exe", "*.dll", "*.so", "*.dylib", "*.a", "*.o", "*.class", "*.jar", "*.wasm", "*.svg", "*.mp4", "*.mp3",
}

// ExcludeReason returns why a path is excluded from the index, or "".
func ExcludeReason(p string, extra []string) string {
	for _, seg := range strings.Split(path.Dir(p), "/") {
		if defaultExcludedDirs[seg] {
			return "excluded directory " + seg
		}
	}
	base := path.Base(p)
	for _, pat := range defaultExcludedNames {
		if m, _ := path.Match(pat, base); m {
			return "generated, lock or binary file"
		}
	}
	for _, pat := range extra {
		if m, _ := path.Match(pat, base); m {
			return "excluded by context.exclude"
		}
		if m, _ := path.Match(pat, p); m {
			return "excluded by context.exclude"
		}
		if strings.HasSuffix(pat, "/") && strings.HasPrefix(p, pat) {
			return "excluded by context.exclude"
		}
	}
	return ""
}
