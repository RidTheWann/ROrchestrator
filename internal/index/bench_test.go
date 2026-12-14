package index

import (
	"context"
	"fmt"
	"os"
	"path/filepath"
	"testing"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/cache"
)

// buildBenchRepo creates a deterministic synthetic Go repository with nPkg
// packages and 2 files per package, backdated outside the racy-mtime window so
// warm-cache runs accurately reflect real repositories.
func buildBenchRepo(b *testing.B, nPkg int) string {
	b.Helper()
	root := b.TempDir()
	old := time.Now().Add(-30 * time.Minute).Truncate(time.Second)

	writeOld := func(rel, content string) {
		p := filepath.Join(root, rel)
		if err := os.MkdirAll(filepath.Dir(p), 0o755); err != nil {
			b.Fatal(err)
		}
		if err := os.WriteFile(p, []byte(content), 0o644); err != nil {
			b.Fatal(err)
		}
		_ = os.Chtimes(p, old, old)
	}

	writeOld("go.mod", "module example.com/bench\n\ngo 1.22\n")
	for i := 0; i < nPkg; i++ {
		pkg := fmt.Sprintf("pkg%02d", i)
		imp := ""
		if i > 0 {
			imp = fmt.Sprintf("import \"example.com/bench/internal/pkg%02d\"\n\nvar _ = pkg%02d.Compute0\n", i-1, i-1)
		}
		src := fmt.Sprintf("package %s\n\n%s\ntype Service%d interface {\n\tHandle(input string) (int, error)\n}\n\ntype Impl%d struct { Value int }\n\nfunc Compute%d(a, b int) int { return a + b + %d }\n\nfunc (s *Impl%d) Handle(input string) (int, error) { return len(input) + s.Value, nil }\n",
			pkg, imp, i, i, i, i, i)
		writeOld(filepath.Join("internal", pkg, "service.go"), src)
		testSrc := fmt.Sprintf("package %s\n\nimport \"testing\"\n\nfunc TestCompute%d(t *testing.T) { _ = Compute%d(1, 2) }\n", pkg, i, i)
		writeOld(filepath.Join("internal", pkg, "service_test.go"), testSrc)
	}
	return root
}

func reportBenchStats(b *testing.B, filesRead, filesParsed, hits, misses int64, bytesReused int64) {
	n := float64(b.N)
	b.ReportMetric(float64(filesRead)/n, "files_read/op")
	b.ReportMetric(float64(filesParsed)/n, "files_parsed/op")
	b.ReportMetric(float64(hits)/n, "cache_hits/op")
	b.ReportMetric(float64(misses)/n, "cache_misses/op")
	b.ReportMetric(float64(bytesReused)/n, "bytes_reused/op")
}

// BenchmarkCacheCold measures cold indexing with an empty index and empty cache.
func BenchmarkCacheCold(b *testing.B) {
	b.ReportAllocs()
	var filesRead, filesParsed, hits, misses, bytesReused int64
	for i := 0; i < b.N; i++ {
		b.StopTimer()
		root := buildBenchRepo(b, 25)
		c, _ := cache.Open(root, cache.DefaultPolicy())
		idx := Load(root)
		b.StartTimer()

		st, err := idx.Update(context.Background(), Options{Cache: c})
		if err != nil {
			b.Fatal(err)
		}
		filesRead += int64(st.FilesRead)
		filesParsed += int64(st.FilesParsed)
		hits += int64(st.CacheHits)
		misses += int64(st.CacheMisses)
		bytesReused += st.BytesReused
	}
	reportBenchStats(b, filesRead, filesParsed, hits, misses, bytesReused)
}

// BenchmarkCacheWarm measures incremental update when all files are unchanged.
func BenchmarkCacheWarm(b *testing.B) {
	root := buildBenchRepo(b, 25)
	c, _ := cache.Open(root, cache.DefaultPolicy())
	idx := Load(root)
	if _, err := idx.Update(context.Background(), Options{Cache: c}); err != nil {
		b.Fatal(err)
	}
	if err := idx.Save(); err != nil {
		b.Fatal(err)
	}

	b.ReportAllocs()
	b.ResetTimer()
	var filesRead, filesParsed, hits, misses, bytesReused int64
	for i := 0; i < b.N; i++ {
		st, err := idx.Update(context.Background(), Options{Cache: c})
		if err != nil {
			b.Fatal(err)
		}
		filesRead += int64(st.FilesRead)
		filesParsed += int64(st.FilesParsed)
		hits += int64(st.CacheHits)
		misses += int64(st.CacheMisses)
		bytesReused += st.BytesReused
	}
	reportBenchStats(b, filesRead, filesParsed, hits, misses, bytesReused)
}

// BenchmarkCacheWarmRebuild measures rebuilding index from scratch when the
// content-addressed local artifact cache is warm.
func BenchmarkCacheWarmRebuild(b *testing.B) {
	root := buildBenchRepo(b, 25)
	c, _ := cache.Open(root, cache.DefaultPolicy())
	seed := Load(root)
	if _, err := seed.Update(context.Background(), Options{Cache: c}); err != nil {
		b.Fatal(err)
	}

	b.ReportAllocs()
	b.ResetTimer()
	var filesRead, filesParsed, hits, misses, bytesReused int64
	for i := 0; i < b.N; i++ {
		fresh := &Index{Root: root, Files: map[string]*FileEntry{}, Excluded: Excluded{}}
		st, err := fresh.Update(context.Background(), Options{Cache: c})
		if err != nil {
			b.Fatal(err)
		}
		filesRead += int64(st.FilesRead)
		filesParsed += int64(st.FilesParsed)
		hits += int64(st.CacheHits)
		misses += int64(st.CacheMisses)
		bytesReused += st.BytesReused
	}
	reportBenchStats(b, filesRead, filesParsed, hits, misses, bytesReused)
}

// BenchmarkCacheSingleFileChange measures updating after modifying 1 file.
func BenchmarkCacheSingleFileChange(b *testing.B) {
	root := buildBenchRepo(b, 25)
	c, _ := cache.Open(root, cache.DefaultPolicy())
	idx := Load(root)
	if _, err := idx.Update(context.Background(), Options{Cache: c}); err != nil {
		b.Fatal(err)
	}
	target := filepath.Join(root, "internal", "pkg10", "service.go")
	old := time.Now().Add(-10 * time.Minute).Truncate(time.Second)

	b.ReportAllocs()
	b.ResetTimer()
	var filesRead, filesParsed, hits, misses, bytesReused int64
	for i := 0; i < b.N; i++ {
		b.StopTimer()
		content := fmt.Sprintf("package pkg10\n\nfunc Compute10(a, b int) int { return a + b + %d }\n", i+100)
		_ = os.WriteFile(target, []byte(content), 0o644)
		_ = os.Chtimes(target, old.Add(time.Duration(i+1)*time.Second), old.Add(time.Duration(i+1)*time.Second))
		b.StartTimer()

		st, err := idx.Update(context.Background(), Options{Cache: c})
		if err != nil {
			b.Fatal(err)
		}
		filesRead += int64(st.FilesRead)
		filesParsed += int64(st.FilesParsed)
		hits += int64(st.CacheHits)
		misses += int64(st.CacheMisses)
		bytesReused += st.BytesReused
	}
	reportBenchStats(b, filesRead, filesParsed, hits, misses, bytesReused)
}

// BenchmarkCacheMultipleRelatedChanges measures updating after modifying 5 related files.
func BenchmarkCacheMultipleRelatedChanges(b *testing.B) {
	root := buildBenchRepo(b, 25)
	c, _ := cache.Open(root, cache.DefaultPolicy())
	idx := Load(root)
	if _, err := idx.Update(context.Background(), Options{Cache: c}); err != nil {
		b.Fatal(err)
	}
	old := time.Now().Add(-10 * time.Minute).Truncate(time.Second)

	b.ReportAllocs()
	b.ResetTimer()
	var filesRead, filesParsed, hits, misses, bytesReused int64
	for i := 0; i < b.N; i++ {
		b.StopTimer()
		for k := 0; k < 5; k++ {
			target := filepath.Join(root, "internal", fmt.Sprintf("pkg%02d", k), "service.go")
			content := fmt.Sprintf("package pkg%02d\n\nfunc Compute%d(a, b int) int { return a + b + %d }\n", k, k, i*10+k)
			_ = os.WriteFile(target, []byte(content), 0o644)
			ts := old.Add(time.Duration(i+1) * time.Second)
			_ = os.Chtimes(target, ts, ts)
		}
		b.StartTimer()

		st, err := idx.Update(context.Background(), Options{Cache: c})
		if err != nil {
			b.Fatal(err)
		}
		filesRead += int64(st.FilesRead)
		filesParsed += int64(st.FilesParsed)
		hits += int64(st.CacheHits)
		misses += int64(st.CacheMisses)
		bytesReused += st.BytesReused
	}
	reportBenchStats(b, filesRead, filesParsed, hits, misses, bytesReused)
}

// BenchmarkCacheUnrelatedFileChange measures adding/editing an unrelated markdown doc
// while all Go packages remain untouched.
func BenchmarkCacheUnrelatedFileChange(b *testing.B) {
	root := buildBenchRepo(b, 25)
	c, _ := cache.Open(root, cache.DefaultPolicy())
	idx := Load(root)
	if _, err := idx.Update(context.Background(), Options{Cache: c}); err != nil {
		b.Fatal(err)
	}
	doc := filepath.Join(root, "NOTES.md")
	old := time.Now().Add(-10 * time.Minute).Truncate(time.Second)

	b.ReportAllocs()
	b.ResetTimer()
	var filesRead, filesParsed, hits, misses, bytesReused int64
	for i := 0; i < b.N; i++ {
		b.StopTimer()
		_ = os.WriteFile(doc, []byte(fmt.Sprintf("# Notes\nRevision %d\n", i)), 0o644)
		ts := old.Add(time.Duration(i+1) * time.Second)
		_ = os.Chtimes(doc, ts, ts)
		b.StartTimer()

		st, err := idx.Update(context.Background(), Options{Cache: c})
		if err != nil {
			b.Fatal(err)
		}
		filesRead += int64(st.FilesRead)
		filesParsed += int64(st.FilesParsed)
		hits += int64(st.CacheHits)
		misses += int64(st.CacheMisses)
		bytesReused += st.BytesReused
	}
	reportBenchStats(b, filesRead, filesParsed, hits, misses, bytesReused)
}

// BenchmarkCacheCorruptionRecovery measures recovery when cached object files
// are corrupted on disk.
func BenchmarkCacheCorruptionRecovery(b *testing.B) {
	root := buildBenchRepo(b, 25)
	c, _ := cache.Open(root, cache.DefaultPolicy())
	seed := Load(root)
	if _, err := seed.Update(context.Background(), Options{Cache: c}); err != nil {
		b.Fatal(err)
	}

	b.ReportAllocs()
	b.ResetTimer()
	var filesRead, filesParsed, hits, misses, bytesReused int64
	for i := 0; i < b.N; i++ {
		b.StopTimer()
		// Corrupt 5 cached object files.
		objDir := filepath.Join(c.Dir(), "objects")
		corrupted := 0
		_ = filepath.WalkDir(objDir, func(p string, d os.DirEntry, err error) error {
			if err == nil && !d.IsDir() && filepath.Ext(p) == ".json" && corrupted < 5 {
				_ = os.WriteFile(p, []byte("{corrupt"), 0o600)
				corrupted++
			}
			return nil
		})
		fresh := &Index{Root: root, Files: map[string]*FileEntry{}, Excluded: Excluded{}}
		b.StartTimer()

		st, err := fresh.Update(context.Background(), Options{Cache: c})
		if err != nil {
			b.Fatal(err)
		}
		filesRead += int64(st.FilesRead)
		filesParsed += int64(st.FilesParsed)
		hits += int64(st.CacheHits)
		misses += int64(st.CacheMisses)
		bytesReused += st.BytesReused
	}
	reportBenchStats(b, filesRead, filesParsed, hits, misses, bytesReused)
}
