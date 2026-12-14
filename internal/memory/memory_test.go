package memory

import "testing"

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
