package rules

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestLoadUnifiedRulesOrderRedactionAndInjection(t *testing.T) {
	root := t.TempDir()
	if err := os.WriteFile(filepath.Join(root, "CLAUDE.md"), []byte("Always run go test.\nToken sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(root, "RO.md"), []byte("Use table-driven Go tests.\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	if err := os.MkdirAll(filepath.Join(root, ".rorch"), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(root, ".rorch", "rules.md"), []byte("Keep packages small.\n"), 0o644); err != nil {
		t.Fatal(err)
	}

	loaded := Load(root)
	if len(loaded) != 3 {
		t.Fatalf("loaded %d rules, want 3", len(loaded))
	}
	// Deterministic priority order: RO.md -> CLAUDE.md -> .rorch/rules.md
	if loaded[0].Path != "RO.md" || loaded[1].Path != "CLAUDE.md" || loaded[2].Path != ".rorch/rules.md" {
		t.Fatalf("unexpected order: %+v", loaded)
	}
	if !loaded[1].Redacted || strings.Contains(loaded[1].Content, "sk-ant-") {
		t.Fatalf("secret was not redacted in CLAUDE.md: %+v", loaded[1])
	}

	convs := ToConventions(loaded)
	if len(convs) != 3 || convs[0].Source != "RO.md" {
		t.Fatalf("unexpected conventions: %+v", convs)
	}
}
