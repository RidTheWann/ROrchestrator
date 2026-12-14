package index

import (
	"context"
	"os"
	"path/filepath"
	"testing"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/cache"
)

func TestStaleSourceProtectionSameSizeSameMtime(t *testing.T) {
	root := t.TempDir()
	origContent := "package calc\n\nfunc CalcA(x int) int { return x + 1 }\n"
	editContent := "package calc\n\nfunc CalcB(x int) int { return x + 2 }\n"
	if len(origContent) != len(editContent) {
		t.Fatalf("test fixture requires identical lengths: %d vs %d", len(origContent), len(editContent))
	}

	filePath := filepath.Join(root, "calc.go")
	if err := os.WriteFile(filePath, []byte(origContent), 0o644); err != nil {
		t.Fatal(err)
	}
	// Backdate mtime outside the racy window to simulate an existing repo file.
	oldTime := time.Now().Add(-10 * time.Minute).Truncate(time.Second)
	if err := os.Chtimes(filePath, oldTime, oldTime); err != nil {
		t.Fatal(err)
	}

	c, err := cache.Open(root, cache.DefaultPolicy())
	if err != nil {
		t.Fatal(err)
	}

	idx := Load(root)
	st, err := idx.Update(context.Background(), Options{Cache: c})
	if err != nil {
		t.Fatal(err)
	}
	if st.FilesParsed != 1 || idx.Files["calc.go"].Symbols[0].Name != "CalcA" {
		t.Fatalf("initial index unexpected: st=%+v sym=%+v", st, idx.Files["calc.go"].Symbols)
	}
	if err := idx.Save(); err != nil {
		t.Fatal(err)
	}

	// Warm update on an old, unchanged file: must reuse via stat fast path without reading.
	idx2 := Load(root)
	st, err = idx2.Update(context.Background(), Options{Cache: c})
	if err != nil {
		t.Fatal(err)
	}
	if st.Reused != 1 || st.FilesRead != 0 || st.FilesParsed != 0 {
		t.Fatalf("warm fast-path should not read unchanged old file: %+v", st)
	}

	// Overwrite with exact same size and restore exact same mtime!
	if err := os.WriteFile(filePath, []byte(editContent), 0o644); err != nil {
		t.Fatal(err)
	}
	if err := os.Chtimes(filePath, oldTime, oldTime); err != nil {
		t.Fatal(err)
	}

	st, err = idx2.Update(context.Background(), Options{Cache: c})
	if err != nil {
		t.Fatal(err)
	}
	if st.Updated != 1 || idx2.Files["calc.go"].Symbols[0].Name != "CalcB" {
		t.Fatalf("same-size same-mtime edit was missed (stale result!): st=%+v sym=%+v", st, idx2.Files["calc.go"].Symbols)
	}
}

func TestStaleSourceRacyWindowImmediateEdit(t *testing.T) {
	root := t.TempDir()
	origContent := "package p\n\nfunc Alpha() int { return 1 }\n"
	editContent := "package p\n\nfunc Bravo() int { return 2 }\n"
	if len(origContent) != len(editContent) {
		t.Fatalf("lengths differ")
	}

	filePath := filepath.Join(root, "p.go")
	if err := os.WriteFile(filePath, []byte(origContent), 0o644); err != nil {
		t.Fatal(err)
	}
	info1, _ := os.Stat(filePath)
	idx := Load(root)
	if _, err := idx.Update(context.Background(), Options{}); err != nil {
		t.Fatal(err)
	}

	// Edit immediately within the racy window and preserve exact mtime.
	if err := os.WriteFile(filePath, []byte(editContent), 0o644); err != nil {
		t.Fatal(err)
	}
	_ = os.Chtimes(filePath, info1.ModTime(), info1.ModTime())

	st, err := idx.Update(context.Background(), Options{})
	if err != nil {
		t.Fatal(err)
	}
	if st.Updated != 1 || idx.Files["p.go"].Symbols[0].Name != "Bravo" {
		t.Fatalf("racy-window edit produced stale symbol: st=%+v sym=%+v", st, idx.Files["p.go"].Symbols)
	}
}

func TestCacheReuseAcrossIndexRebuildAndManifestInvalidation(t *testing.T) {
	root := fixture(t)
	c, err := cache.Open(root, cache.DefaultPolicy())
	if err != nil {
		t.Fatal(err)
	}

	// First build populates both index and local artifact cache.
	idx := Load(root)
	st1, err := idx.Update(context.Background(), Options{Cache: c})
	if err != nil {
		t.Fatal(err)
	}
	if st1.FilesParsed != 6 || st1.CacheHits != 0 {
		t.Fatalf("cold build stats unexpected: %+v", st1)
	}

	// Rebuild from an empty Index (as if index.json was removed or branch switched)
	// while the content-addressed local cache is warm: 0 files should be re-parsed!
	fresh := &Index{Root: root, Files: map[string]*FileEntry{}, Excluded: Excluded{}}
	st2, err := fresh.Update(context.Background(), Options{Cache: c})
	if err != nil {
		t.Fatal(err)
	}
	if st2.FilesParsed != 0 || st2.CacheHits < 6 || !st2.MapCacheHit {
		t.Fatalf("warm artifact cache should avoid reparsing: %+v", st2)
	}
	if fresh.Files["internal/auth/auth.go"] == nil || len(fresh.Files["internal/auth/auth.go"].Symbols) < 4 {
		t.Fatalf("cached symbols incomplete: %+v", fresh.Files["internal/auth/auth.go"])
	}

	// Modify go.mod manifest -> ProjectMap cache must invalidate and reflect new framework.
	write(t, root, "go.mod", "module example.com/app\n\ngo 1.22\n\nrequire github.com/gin-gonic/gin v1.10.0\n")
	st3, err := fresh.Update(context.Background(), Options{Cache: c})
	if err != nil {
		t.Fatal(err)
	}
	if st3.MapCacheHit {
		t.Fatalf("manifest change must invalidate ProjectMap cache: %+v", st3)
	}
	foundGin := false
	for _, fw := range fresh.Map.Frameworks {
		if fw == "Gin" {
			foundGin = true
		}
	}
	if !foundGin {
		t.Fatalf("updated framework Gin missing from ProjectMap: %+v", fresh.Map.Frameworks)
	}
}

func TestParserVersionInvalidatesIndexEntry(t *testing.T) {
	root := t.TempDir()
	p := filepath.Join(root, "a.go")
	if err := os.WriteFile(p, []byte("package a\nfunc Hello() {}\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	oldTime := time.Now().Add(-10 * time.Minute)
	_ = os.Chtimes(p, oldTime, oldTime)

	idx := Load(root)
	if _, err := idx.Update(context.Background(), Options{}); err != nil {
		t.Fatal(err)
	}
	// Simulate an older parser version stored in index.json.
	idx.Files["a.go"].ParserVersion = "1"
	idx.Files["a.go"].Symbols = nil
	if err := idx.Save(); err != nil {
		t.Fatal(err)
	}

	idx2 := Load(root)
	st, err := idx2.Update(context.Background(), Options{})
	if err != nil {
		t.Fatal(err)
	}
	if st.FilesParsed != 1 || len(idx2.Files["a.go"].Symbols) != 1 {
		t.Fatalf("older parser version entry was not reparsed: st=%+v syms=%+v", st, idx2.Files["a.go"].Symbols)
	}
}
