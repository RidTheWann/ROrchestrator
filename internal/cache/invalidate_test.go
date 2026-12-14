package cache

import (
	"os"
	"path/filepath"
	"testing"
)

func TestInvalidateByPathPreservesIndependentEntries(t *testing.T) {
	c, err := OpenDir(t.TempDir(), DefaultPolicy())
	if err != nil {
		t.Fatal(err)
	}

	kA, err := c.Put(KeySpec{
		ArtifactType:     ArtifactFileAnalysis,
		SchemaVersion:    1,
		GeneratorVersion: "2",
		Namespace:        "a.go",
		InputHash:        HashString("a"),
		Dependencies:     map[string]string{"a.go": HashString("a")},
	}, sampleArtifact{Name: "a"}, PutOptions{})
	if err != nil {
		t.Fatal(err)
	}

	kB, err := c.Put(KeySpec{
		ArtifactType:     ArtifactFileAnalysis,
		SchemaVersion:    1,
		GeneratorVersion: "2",
		Namespace:        "b.go",
		InputHash:        HashString("b"),
		Dependencies:     map[string]string{"b.go": HashString("b")},
	}, sampleArtifact{Name: "b"}, PutOptions{})
	if err != nil {
		t.Fatal(err)
	}

	kRet, err := c.Put(KeySpec{
		ArtifactType:     ArtifactRetrieval,
		SchemaVersion:    1,
		GeneratorVersion: "2",
		InputHash:        HashString("idx-fp"),
		ConfigHash:       HashString("query"),
	}, sampleArtifact{Name: "ret"}, PutOptions{
		TrackedDependencies: map[string]string{"a.go": HashString("a")},
	})
	if err != nil {
		t.Fatal(err)
	}

	removed, err := c.InvalidateByPath("a.go")
	if err != nil || removed != 2 {
		t.Fatalf("InvalidateByPath(a.go) = %d, %v; want 2", removed, err)
	}

	var out sampleArtifact
	if hit, _, _ := c.Get(kA, ArtifactFileAnalysis, &out); hit {
		t.Fatal("kA should have been invalidated")
	}
	if hit, _, _ := c.Get(kRet, ArtifactRetrieval, &out); hit {
		t.Fatal("kRet depending on a.go should have been invalidated")
	}
	if hit, _, _ := c.Get(kB, ArtifactFileAnalysis, &out); !hit {
		t.Fatal("independent kB must remain reusable")
	}
}

func TestGetValidatedRejectsStaleSourceOnDisk(t *testing.T) {
	proj := t.TempDir()
	src := filepath.Join(proj, "foo.go")
	orig := []byte("package foo\nfunc A() {}\n")
	if err := os.WriteFile(src, orig, 0o644); err != nil {
		t.Fatal(err)
	}

	c, err := Open(proj, DefaultPolicy())
	if err != nil {
		t.Fatal(err)
	}
	spec := KeySpec{
		ArtifactType:     ArtifactRetrieval,
		SchemaVersion:    1,
		GeneratorVersion: "2",
		InputHash:        HashString("proj-fp"),
		ConfigHash:       HashString("task-q"),
	}
	key, err := c.Put(spec, sampleArtifact{Name: "cached"}, PutOptions{
		TrackedDependencies: map[string]string{"foo.go": HashBytes(orig)},
	})
	if err != nil {
		t.Fatal(err)
	}

	var out sampleArtifact
	hit, _, err := c.GetValidated(key, ArtifactRetrieval, &out, func(meta Metadata) bool {
		return ValidateDepsOnDisk(proj, meta.Dependencies)
	})
	if err != nil || !hit {
		t.Fatalf("expected valid hit: hit=%v err=%v", hit, err)
	}

	// Modify file on disk (even with same size!).
	if err := os.WriteFile(src, []byte("package foo\nfunc B() {}\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	hit, _, err = c.GetValidated(key, ArtifactRetrieval, &out, func(meta Metadata) bool {
		return ValidateDepsOnDisk(proj, meta.Dependencies)
	})
	if err != nil || hit {
		t.Fatalf("stale entry must be rejected after source edit: hit=%v err=%v", hit, err)
	}

	// Deleted file also invalidates.
	key2, _ := c.Put(spec, sampleArtifact{Name: "cached2"}, PutOptions{
		TrackedDependencies: map[string]string{"foo.go": HashString("package foo\nfunc B() {}\n")},
	})
	_ = os.Remove(src)
	hit, _, err = c.GetValidated(key2, ArtifactRetrieval, &out, func(meta Metadata) bool {
		return ValidateDepsOnDisk(proj, meta.Dependencies)
	})
	if err != nil || hit {
		t.Fatalf("deleted source must invalidate entry: hit=%v err=%v", hit, err)
	}
}
