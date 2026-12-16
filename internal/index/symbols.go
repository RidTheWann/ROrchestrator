package index

import (
	"bytes"
	"fmt"
	"go/ast"
	"go/parser"
	"go/token"
	"regexp"
	"strconv"
	"strings"
	"unicode/utf8"
)

// Symbol is a named declaration in a source file.
type Symbol struct {
	Name      string `json:"n"`
	Kind      string `json:"k"` // func, method, type, interface, struct, class, const, var
	Line      int    `json:"l"`
	EndLine   int    `json:"e,omitempty"`
	Signature string `json:"s,omitempty"`
	Exported  bool   `json:"x,omitempty"`
}

// Extraction is the per-file structural information.
type Extraction struct {
	Package string
	Imports []string
	Symbols []Symbol
	IsMain  bool
}

// Extract parses a source file into symbols and imports.
func Extract(path, lang string, src []byte) Extraction {
	switch lang {
	case "Go":
		if ex, ok := extractGo(path, src); ok {
			return ex
		}
	}
	if rules, ok := regexRules[lang]; ok {
		return extractRegex(src, rules)
	}
	return Extraction{}
}

func extractGo(path string, src []byte) (Extraction, bool) {
	fset := token.NewFileSet()
	f, err := parser.ParseFile(fset, path, src, parser.SkipObjectResolution)
	if err != nil {
		// Fall back to imports only (partially written files still help).
		f, err = parser.ParseFile(fset, path, src, parser.ImportsOnly)
		if err != nil {
			return Extraction{}, false
		}
	}
	ex := Extraction{Package: f.Name.Name, IsMain: f.Name.Name == "main"}
	for _, imp := range f.Imports {
		if p, err := strconv.Unquote(imp.Path.Value); err == nil {
			ex.Imports = append(ex.Imports, p)
		}
	}
	lineOf := func(p token.Pos) int { return fset.Position(p).Line }
	sig := func(from, to token.Pos) string {
		s, e := fset.Position(from).Offset, fset.Position(to).Offset
		if s < 0 || e > len(src) || s >= e {
			return ""
		}
		return compactSig(string(src[s:e]))
	}
	for _, d := range f.Decls {
		switch d := d.(type) {
		case *ast.FuncDecl:
			kind, name := "func", d.Name.Name
			end := d.Type.End()
			if d.Recv != nil && len(d.Recv.List) > 0 {
				kind = "method"
				name = recvName(d.Recv.List[0].Type) + "." + name
			}
			if name == "main" && ex.IsMain {
				kind = "entrypoint"
			}
			ex.Symbols = append(ex.Symbols, Symbol{Name: name, Kind: kind, Line: lineOf(d.Pos()), EndLine: lineOf(d.End()),
				Signature: sig(d.Pos(), end), Exported: d.Name.IsExported()})
		case *ast.GenDecl:
			for _, sp := range d.Specs {
				switch s := sp.(type) {
				case *ast.TypeSpec:
					kind := "type"
					switch t := s.Type.(type) {
					case *ast.InterfaceType:
						kind = "interface"
						methods := []string{}
						for _, m := range t.Methods.List {
							for _, n := range m.Names {
								methods = append(methods, n.Name)
							}
						}
						ex.Symbols = append(ex.Symbols, Symbol{Name: s.Name.Name, Kind: kind, Line: lineOf(s.Pos()), EndLine: lineOf(s.End()),
							Signature: "type " + s.Name.Name + " interface{" + strings.Join(methods, "; ") + "}", Exported: s.Name.IsExported()})
						continue
					case *ast.StructType:
						kind = "struct"
					}
					ex.Symbols = append(ex.Symbols, Symbol{Name: s.Name.Name, Kind: kind, Line: lineOf(s.Pos()), EndLine: lineOf(s.End()),
						Signature: "type " + s.Name.Name + " " + kind, Exported: s.Name.IsExported()})
				case *ast.ValueSpec:
					if d.Tok != token.CONST && d.Tok != token.VAR {
						continue
					}
					for _, n := range s.Names {
						if n.Name == "_" || !n.IsExported() {
							continue
						}
						ex.Symbols = append(ex.Symbols, Symbol{Name: n.Name, Kind: d.Tok.String(), Line: lineOf(n.Pos()), Exported: true})
					}
				}
			}
		}
	}
	return ex, true
}

func recvName(e ast.Expr) string {
	switch t := e.(type) {
	case *ast.StarExpr:
		return recvName(t.X)
	case *ast.Ident:
		return t.Name
	case *ast.IndexExpr:
		return recvName(t.X)
	case *ast.IndexListExpr:
		return recvName(t.X)
	}
	return "?"
}

func compactSig(s string) string {
	s = strings.Join(strings.Fields(s), " ")
	if len(s) > 180 {
		cut := 180
		// Never cut a multi-byte UTF-8 rune in half.
		for cut > 0 && !utf8.RuneStart(s[cut]) {
			cut--
		}
		s = s[:cut] + "…"
	}
	return s
}

type symRule struct {
	re   *regexp.Regexp
	kind string
}

type langRules struct {
	symbols []symRule
	imports []*regexp.Regexp
	// private, when set, marks symbols declared on a matching line as not
	// exported (e.g. Lua's `local function`), overriding the name heuristic.
	private *regexp.Regexp
}

var regexRules = map[string]langRules{}

func init() {
	py := langRules{
		symbols: []symRule{
			{regexp.MustCompile(`^\s*(?:async\s+)?def\s+([A-Za-z_]\w*)\s*\(`), "func"},
			{regexp.MustCompile(`^\s*class\s+([A-Za-z_]\w*)`), "class"},
		},
		imports: []*regexp.Regexp{regexp.MustCompile(`^\s*from\s+([\w.]+)\s+import`), regexp.MustCompile(`^\s*import\s+([\w.]+)`)},
	}
	js := langRules{
		symbols: []symRule{
			{regexp.MustCompile(`^\s*(?:export\s+)?(?:default\s+)?(?:async\s+)?function\s*\*?\s*([A-Za-z_$][\w$]*)`), "func"},
			{regexp.MustCompile(`^\s*(?:export\s+)?(?:default\s+)?(?:abstract\s+)?class\s+([A-Za-z_$][\w$]*)`), "class"},
			{regexp.MustCompile(`^\s*(?:export\s+)?interface\s+([A-Za-z_$][\w$]*)`), "interface"},
			{regexp.MustCompile(`^\s*(?:export\s+)?type\s+([A-Za-z_$][\w$]*)\s*(?:<[^=]*>)?\s*=`), "type"},
			{regexp.MustCompile(`^\s*(?:export\s+)?enum\s+([A-Za-z_$][\w$]*)`), "type"},
			{regexp.MustCompile(`^\s*export\s+(?:const|let|var)\s+([A-Za-z_$][\w$]*)`), "const"},
			{regexp.MustCompile(`^\s*(?:const|let)\s+([A-Za-z_$][\w$]*)\s*=\s*(?:async\s*)?(?:\([^)]*\)|[A-Za-z_$][\w$]*)\s*=>`), "func"},
		},
		imports: []*regexp.Regexp{
			regexp.MustCompile(`^\s*import\s+(?:[^'"]*\s+from\s+)?['"]([^'"]+)['"]`),
			regexp.MustCompile(`require\(\s*['"]([^'"]+)['"]\s*\)`),
			regexp.MustCompile(`^\s*export\s+[^'"]*\s+from\s+['"]([^'"]+)['"]`),
		},
	}
	regexRules["Python"] = py
	regexRules["JavaScript"] = js
	regexRules["TypeScript"] = js
	regexRules["Vue"] = js
	regexRules["Svelte"] = js
	regexRules["Rust"] = langRules{
		symbols: []symRule{
			{regexp.MustCompile(`^\s*(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?(?:unsafe\s+)?fn\s+([A-Za-z_]\w*)`), "func"},
			{regexp.MustCompile(`^\s*(?:pub(?:\([^)]*\))?\s+)?struct\s+([A-Za-z_]\w*)`), "struct"},
			{regexp.MustCompile(`^\s*(?:pub(?:\([^)]*\))?\s+)?enum\s+([A-Za-z_]\w*)`), "type"},
			{regexp.MustCompile(`^\s*(?:pub(?:\([^)]*\))?\s+)?trait\s+([A-Za-z_]\w*)`), "interface"},
			{regexp.MustCompile(`^\s*impl(?:<[^>]*>)?\s+(?:[\w:]+\s+for\s+)?([A-Za-z_]\w*)`), "impl"},
		},
		imports: []*regexp.Regexp{regexp.MustCompile(`^\s*use\s+([\w:]+)`), regexp.MustCompile(`^\s*mod\s+(\w+)\s*;`)},
	}
	jvm := langRules{
		symbols: []symRule{
			{regexp.MustCompile(`^\s*(?:(?:public|private|protected|internal|abstract|final|sealed|static|open|data)\s+)*(?:class|record|object)\s+([A-Za-z_]\w*)`), "class"},
			{regexp.MustCompile(`^\s*(?:(?:public|private|protected|internal|sealed)\s+)*interface\s+([A-Za-z_]\w*)`), "interface"},
			{regexp.MustCompile(`^\s*(?:(?:public|private|protected|internal|static|final|abstract|override|suspend|async|virtual)\s+)+[\w<>\[\],.? ]+\s+([A-Za-z_]\w*)\s*\(`), "method"},
			{regexp.MustCompile(`^\s*(?:(?:private|public|internal|override|suspend)\s+)*fun\s+(?:<[^>]*>\s*)?(?:[\w.]+\.)?([A-Za-z_]\w*)\s*\(`), "func"},
		},
		imports: []*regexp.Regexp{regexp.MustCompile(`^\s*import\s+(?:static\s+)?([\w.]+)`), regexp.MustCompile(`^\s*using\s+([\w.]+)\s*;`)},
	}
	regexRules["Java"] = jvm
	regexRules["Kotlin"] = jvm
	regexRules["C#"] = jvm
	regexRules["Scala"] = jvm
	regexRules["Ruby"] = langRules{
		symbols: []symRule{
			{regexp.MustCompile(`^\s*def\s+(?:self\.)?([A-Za-z_]\w*[?!]?)`), "func"},
			{regexp.MustCompile(`^\s*class\s+([A-Z]\w*)`), "class"},
			{regexp.MustCompile(`^\s*module\s+([A-Z]\w*)`), "module"},
		},
		imports: []*regexp.Regexp{regexp.MustCompile(`^\s*require(?:_relative)?\s+['"]([^'"]+)['"]`)},
	}
	regexRules["PHP"] = langRules{
		symbols: []symRule{
			{regexp.MustCompile(`^\s*(?:(?:public|private|protected|static|abstract|final)\s+)*function\s+([A-Za-z_]\w*)`), "func"},
			{regexp.MustCompile(`^\s*(?:abstract\s+|final\s+)?class\s+([A-Za-z_]\w*)`), "class"},
			{regexp.MustCompile(`^\s*interface\s+([A-Za-z_]\w*)`), "interface"},
		},
		imports: []*regexp.Regexp{regexp.MustCompile(`^\s*use\s+([\w\\]+)`)},
	}
	cfam := langRules{
		symbols: []symRule{
			{regexp.MustCompile(`^(?:static\s+|inline\s+|extern\s+|virtual\s+)*[A-Za-z_][\w:<>*&\s]*?\s+\**([A-Za-z_][\w:]*)\s*\([^;]*$`), "func"},
			{regexp.MustCompile(`^\s*(?:typedef\s+)?(?:struct|class|union|enum)\s+([A-Za-z_]\w*)\s*[{:]?`), "type"},
		},
		imports: []*regexp.Regexp{regexp.MustCompile(`^\s*#\s*include\s+["<]([^">]+)[">]`)},
	}
	regexRules["C"] = cfam
	regexRules["C++"] = cfam
	regexRules["Swift"] = langRules{
		symbols: []symRule{
			{regexp.MustCompile(`^\s*(?:(?:public|private|internal|open|fileprivate|static|final|override)\s+)*func\s+([A-Za-z_]\w*)`), "func"},
			{regexp.MustCompile(`^\s*(?:(?:public|private|internal|open|final)\s+)*(?:class|struct|enum|actor)\s+([A-Za-z_]\w*)`), "type"},
			{regexp.MustCompile(`^\s*(?:(?:public|private|internal)\s+)*protocol\s+([A-Za-z_]\w*)`), "interface"},
		},
		imports: []*regexp.Regexp{regexp.MustCompile(`^\s*import\s+(\w+)`)},
	}
	regexRules["Shell"] = langRules{
		symbols: []symRule{{regexp.MustCompile(`^\s*(?:function\s+)?([A-Za-z_][\w-]*)\s*\(\)\s*\{?`), "func"}},
	}
	regexRules["SQL"] = langRules{
		symbols: []symRule{
			{regexp.MustCompile(`(?i)^\s*create\s+(?:or\s+replace\s+)?table\s+(?:if\s+not\s+exists\s+)?[` + "`" + `"\[]?([\w.]+)`), "table"},
			{regexp.MustCompile(`(?i)^\s*create\s+(?:or\s+replace\s+)?(?:materialized\s+)?view\s+[` + "`" + `"\[]?([\w.]+)`), "view"},
			{regexp.MustCompile(`(?i)^\s*alter\s+table\s+[` + "`" + `"\[]?([\w.]+)`), "alter"},
		},
	}
	regexRules["Protocol Buffers"] = langRules{
		symbols: []symRule{
			{regexp.MustCompile(`^\s*service\s+(\w+)`), "service"},
			{regexp.MustCompile(`^\s*rpc\s+(\w+)`), "rpc"},
			{regexp.MustCompile(`^\s*message\s+(\w+)`), "message"},
		},
		imports: []*regexp.Regexp{regexp.MustCompile(`^\s*import\s+"([^"]+)"`)},
	}
	regexRules["GraphQL"] = langRules{
		symbols: []symRule{{regexp.MustCompile(`^\s*(?:type|input|interface|enum|union|scalar)\s+(\w+)`), "type"}},
	}
	regexRules["Prisma"] = langRules{
		symbols: []symRule{{regexp.MustCompile(`^\s*(?:model|enum|type)\s+(\w+)\s*\{`), "table"}},
	}
	// Lua and Luau (Roblox). Luau adds generics (`function f<T>(`) and type
	// declarations; `local` functions and non-exported types are module-private.
	lua := langRules{
		symbols: []symRule{
			{regexp.MustCompile(`^\s*(?:local\s+)?function\s+[A-Za-z_]\w*(?:\.[A-Za-z_]\w*)*[.:]([A-Za-z_]\w*)\s*[(<]`), "method"},
			{regexp.MustCompile(`^\s*(?:local\s+)?function\s+([A-Za-z_]\w*)\s*[(<]`), "func"},
			{regexp.MustCompile(`^\s*[A-Za-z_]\w*(?:\.[A-Za-z_]\w*)*\.([A-Za-z_]\w*)\s*=\s*function\s*[(<]`), "method"},
			{regexp.MustCompile(`^\s*(?:local\s+)?([A-Za-z_]\w*)\s*(?::[^=]+)?=\s*function\s*[(<]`), "func"},
			{regexp.MustCompile(`^\s*(?:export\s+)?type\s+([A-Za-z_]\w*)\s*(?:<[^=]*>)?\s*=`), "type"},
			{regexp.MustCompile(`^\s*([A-Za-z_]\w*)\.__index\s*=`), "class"},
		},
		imports: []*regexp.Regexp{
			regexp.MustCompile(`require\(\s*["']([^"']+)["']\s*\)`),
			// Instance paths, including one level of calls:
			// require(game:GetService("ReplicatedStorage").Shared.Util)
			regexp.MustCompile(`require\(\s*((?:[^()'"\s]|\([^()]*\))+)\s*\)`),
		},
		private: regexp.MustCompile(`^\s*(?:local|type)\s`),
	}
	regexRules["Lua"] = lua
	regexRules["Luau"] = lua
	regexRules["Markdown"] = langRules{
		symbols: []symRule{{regexp.MustCompile(`^(#{1,3})\s+(.+)$`), "heading"}},
	}
}

var cKeywords = map[string]bool{"if": true, "for": true, "while": true, "switch": true, "return": true, "else": true, "sizeof": true}

func extractRegex(src []byte, rules langRules) Extraction {
	var ex Extraction
	seenImp := map[string]bool{}
	lines := bytes.Split(src, []byte("\n"))
	for i, raw := range lines {
		// Normalize CRLF (Windows) line endings: patterns anchored with `;`
		// or `$` at the end of a line (Rust `mod x;`, C# `using X;`, Markdown
		// headings) must not see the trailing carriage return.
		raw = bytes.TrimSuffix(raw, []byte("\r"))
		if len(raw) > 400 {
			continue
		}
		line := string(raw)
		for _, r := range rules.symbols {
			m := r.re.FindStringSubmatch(line)
			if m == nil {
				continue
			}
			name := m[len(m)-1]
			if r.kind == "heading" {
				name = strings.TrimSpace(m[2])
			}
			if cKeywords[name] {
				continue
			}
			exported := isExportedName(name, line)
			if rules.private != nil && rules.private.MatchString(line) {
				exported = false
			}
			ex.Symbols = append(ex.Symbols, Symbol{Name: name, Kind: r.kind, Line: i + 1,
				Signature: compactSig(strings.TrimRight(strings.TrimSpace(line), "{")), Exported: exported})
			break
		}
		for _, re := range rules.imports {
			for _, m := range re.FindAllStringSubmatch(line, -1) {
				if !seenImp[m[1]] {
					seenImp[m[1]] = true
					ex.Imports = append(ex.Imports, m[1])
				}
			}
		}
	}
	return ex
}

func isExportedName(name, line string) bool {
	if strings.Contains(line, "export ") || strings.Contains(line, "public ") || strings.Contains(line, "pub ") {
		return true
	}
	return name != "" && !strings.HasPrefix(name, "_")
}

// Outline renders symbols as a compact, line-referenced outline.
func Outline(syms []Symbol, max int) string {
	var b strings.Builder
	for i, s := range syms {
		if i >= max {
			fmt.Fprintf(&b, "… %d more symbols\n", len(syms)-max)
			break
		}
		sig := s.Signature
		if sig == "" {
			sig = s.Kind + " " + s.Name
		}
		fmt.Fprintf(&b, "L%d: %s\n", s.Line, sig)
	}
	return b.String()
}
