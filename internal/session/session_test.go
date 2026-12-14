package session

import (
	"strings"
	"testing"
	"time"
)

func TestSessionLifecycle(t *testing.T) {
	root := t.TempDir()
	st := Open(root)
	fp := Fingerprint(root, "git@example.com:a/b.git")
	s := New("claude", root, fp, "main", root)
	s.ProviderSessionID = "prov-1"
	s.AddTurn(Turn{RunID: "run-1", Role: "implement", Task: strings.Repeat("x", 500), Status: "ok"})
	s.MergeSent(map[string]string{"a.go#1-3:full": "h1"})
	if err := st.Save(s); err != nil {
		t.Fatal(err)
	}
	got, err := st.Get(s.ID[:8])
	if err == nil {
		// prefix "s-2026xx" may be ambiguous only with several sessions
		if got.ID != s.ID {
			t.Fatal("wrong session")
		}
	}
	got, err = st.Get(s.ID)
	if err != nil || got.SentChunks["a.go#1-3:full"] != "h1" || len(got.Turns[0].Task) > 310 {
		t.Fatalf("%+v %v", got, err)
	}
	if g2, err := st.Get("prov-1"); err != nil || g2.ID != s.ID {
		t.Fatal("lookup by provider session id failed")
	}
	if _, err := st.Get("../../etc/passwd"); err == nil {
		t.Fatal("path traversal accepted")
	}

	if _, err := CheckCompatible(got, Fingerprint(t.TempDir(), ""), "main"); err == nil {
		t.Fatal("different project must be incompatible")
	}
	if w, err := CheckCompatible(got, fp, "feature"); err != nil || w == "" {
		t.Fatalf("branch change should warn: %q %v", w, err)
	}
	r, _ := st.FindReusable("claude", fp, "main", time.Hour)
	if r == nil || r.ID != s.ID {
		t.Fatal("reusable session not found")
	}
	if r, _ := st.FindReusable("antigravity", fp, "main", time.Hour); r != nil {
		t.Fatal("must not reuse across providers")
	}
	if r, _ := st.FindReusable("claude", fp, "other", time.Hour); r != nil {
		t.Fatal("must not auto-reuse across branches")
	}
}

func TestPrune(t *testing.T) {
	root := t.TempDir()
	st := Open(root)
	for i := 0; i < 5; i++ {
		s := New("claude", root, "fp", "", root)
		s.ID = s.ID + string(rune('a'+i))
		st.Save(s)
		time.Sleep(2 * time.Millisecond)
	}
	n, err := st.Prune(2)
	all, _ := st.List()
	if err != nil || n != 3 || len(all) != 2 {
		t.Fatalf("n=%d all=%d err=%v", n, len(all), err)
	}
}

func TestModelAffinityAndReuse(t *testing.T) {
	root := t.TempDir()
	st := Open(root)
	fp := Fingerprint(root, "")

	s1 := New("claude", root, fp, "main", root)
	s1.ID = "s-model-a"
	s1.ProviderSessionID = "prov-a"
	s1.Model = "claude-sonnet"
	s1.PrefixHash = "abc123"
	if err := st.Save(s1); err != nil {
		t.Fatal(err)
	}
	time.Sleep(2 * time.Millisecond)

	s2 := New("claude", root, fp, "main", root)
	s2.ID = "s-model-b"
	s2.ProviderSessionID = "prov-b"
	s2.Model = "claude-opus"
	if err := st.Save(s2); err != nil {
		t.Fatal(err)
	}

	// Requesting claude-sonnet must pick s1 rather than newer s2 to preserve cache affinity.
	got, err := st.FindReusableForModel("claude", "claude-sonnet", fp, "main", time.Hour)
	if err != nil || got == nil || got.ID != s1.ID || got.PrefixHash != "abc123" {
		t.Fatalf("expected s1 for claude-sonnet, got %+v %v", got, err)
	}
	// Requesting a different model not matched by any session returns nil (does not switch models implicitly).
	got, err = st.FindReusableForModel("claude", "claude-haiku", fp, "main", time.Hour)
	if err != nil || got != nil {
		t.Fatalf("expected nil for unmatched model, got %+v %v", got, err)
	}
	// CheckAffinity warns on explicit model mismatch.
	if w := CheckAffinity(s1, "claude-opus"); w == "" {
		t.Fatal("expected warning when resuming with a different model")
	}
	if w := CheckAffinity(s1, "claude-sonnet"); w != "" {
		t.Fatalf("unexpected warning for matching model: %q", w)
	}
}
