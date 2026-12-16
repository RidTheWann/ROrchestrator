package index

import (
	"strings"
	"testing"
	"unicode/utf8"
)

func TestRegexExtractionCRLF(t *testing.T) {
	cases := []struct {
		name, path, lang, src string
		wantImports           []string
		wantSymbol            string
	}{
		{"rust mod", "lib.rs", "Rust", "mod config;\r\nuse std::io;\r\npub fn load() {}\r\n", []string{"config", "std::io"}, "load"},
		{"csharp using", "A.cs", "C#", "using System.Text;\r\npublic class Repo {\r\n}\r\n", []string{"System.Text"}, "Repo"},
		{"markdown heading", "README.md", "Markdown", "# Title\r\nbody\r\n", nil, "Title"},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			ex := Extract(c.path, c.lang, []byte(c.src))
			if strings.Join(ex.Imports, ",") != strings.Join(c.wantImports, ",") {
				t.Fatalf("imports = %q, want %q", ex.Imports, c.wantImports)
			}
			if len(ex.Symbols) == 0 || ex.Symbols[0].Name != c.wantSymbol {
				t.Fatalf("symbols = %+v, want first %q", ex.Symbols, c.wantSymbol)
			}
			for _, s := range ex.Symbols {
				if strings.ContainsRune(s.Name+s.Signature, '\r') {
					t.Fatalf("carriage return leaked into symbol %+v", s)
				}
			}
		})
	}
}

func TestCompactSigKeepsUTF8Valid(t *testing.T) {
	s := compactSig(strings.Repeat("a", 179) + "é" + strings.Repeat("b", 10))
	if !utf8.ValidString(s) {
		t.Fatalf("compactSig produced invalid UTF-8: %q", s)
	}
}
