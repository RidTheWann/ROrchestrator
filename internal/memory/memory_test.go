package memory

import (
	"context"
	"fmt"
	"os"
	"path/filepath"
	"sync"
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/fsutil"
)

func TestMemory(t *testing.T) {
	root := t.TempDir()
	m, err := Load(root)
	if err != nil {
		t.Fatal(err)
	}
	m.Add(KindDecision, "Payments use idempotency keys stored in Redis", "docs/adr/001.md", false)
	m.Add(KindSummary, "Refactored catalog listing pagination", "run-1", true)
	it := m.Add(KindNote, "password=hunter22secret in staging", "", false)
	if it.Text == "password=hunter22secret in staging" {
		t.Fatal("secret not redacted")
	}
	if err := m.Save(); err != nil {
		t.Fatal(err)
	}
	m2, _ := Load(root)
	if len(m2.Items) != 3 {
		t.Fatal("not persisted")
	}
	rel := m2.Relevant("add idempotency to payment charge", 5)
	if len(rel) != 1 || rel[0].Kind != KindDecision {
		t.Fatalf("%+v", rel)
	}
	if !m2.Remove(rel[0].ID) || len(m2.Items) != 2 {
		t.Fatal("remove")
	}
}

// Concurrent writers (separate processes in practice) each load, add and
// save; the read-modify-write runs under a shared lock, so no item is lost.
func TestConcurrentSavesKeepAllItems(t *testing.T) {
	root := t.TempDir()
	const n = 16
	var wg sync.WaitGroup
	errs := make(chan error, n)
	for i := 0; i < n; i++ {
		wg.Add(1)
		go func(i int) {
			defer wg.Done()
			m, err := Load(root)
			if err != nil {
				errs <- err
				return
			}
			m.Add(KindNote, fmt.Sprintf("note number %d", i), "", false)
			errs <- m.Save()
		}(i)
	}
	wg.Wait()
	close(errs)
	for err := range errs {
		if err != nil {
			t.Fatal(err)
		}
	}
	m, err := Load(root)
	if err != nil {
		t.Fatal(err)
	}
	if len(m.Items) != n {
		t.Fatalf("%d items stored, want %d", len(m.Items), n)
	}
	// The lock file may stay on disk (OS advisory lock); it must be free.
	unlock, err := fsutil.Lock(context.Background(), path(root)+".lock", 0, 0)
	if err != nil {
		t.Fatalf("memory lock still held: %v", err)
	}
	unlock()
}

// A stale copy saving its removal must not drop items saved meanwhile.
func TestSaveMergesWithNewerCopy(t *testing.T) {
	root := t.TempDir()
	a, _ := Load(root)
	keep := a.Add(KindDecision, "keep me", "", false)
	gone := a.Add(KindNote, "remove me", "", false)
	if err := a.Save(); err != nil {
		t.Fatal(err)
	}
	stale, _ := Load(root)
	other, _ := Load(root)
	added := other.Add(KindNote, "added elsewhere", "", false)
	if err := other.Save(); err != nil {
		t.Fatal(err)
	}
	if !stale.Remove(gone.ID) {
		t.Fatal("remove")
	}
	if err := stale.Save(); err != nil {
		t.Fatal(err)
	}
	got, _ := Load(root)
	ids := map[string]bool{}
	for _, it := range got.Items {
		ids[it.ID] = true
	}
	if len(got.Items) != 2 || !ids[keep.ID] || !ids[added.ID] || ids[gone.ID] {
		t.Fatalf("merged items: %+v", got.Items)
	}
	if len(stale.Items) != 2 {
		t.Fatalf("Items not refreshed after Save: %+v", stale.Items)
	}
	if _, err := os.Stat(filepath.Join(root, ".rorch", ".gitignore")); err != nil {
		t.Fatalf(".rorch/.gitignore not ensured: %v", err)
	}
}
