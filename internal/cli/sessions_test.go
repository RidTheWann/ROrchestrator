package cli

import (
	"encoding/json"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func sessionIDs(t *testing.T, p *project, args ...string) []string {
	t.Helper()
	r := p.rorch(t, append([]string{"--json", "sessions", "list"}, args...)...)
	if r.code != ExitOK {
		t.Fatalf("sessions list: %+v", r)
	}
	var ss []struct {
		ID string `json:"id"`
	}
	if strings.TrimSpace(r.stdout) != "null" {
		if err := json.Unmarshal([]byte(r.stdout), &ss); err != nil {
			t.Fatalf("list JSON: %v\n%s", err, r.stdout)
		}
	}
	var ids []string
	for _, s := range ss {
		ids = append(ids, s.ID)
	}
	return ids
}

func TestSessionsLifecycleCommands(t *testing.T) {
	p := newProject(t, "edit")
	if r := p.rorch(t, "run", "--agent", "claude", "--no-verify", "Add a helper to the calc package"); r.code != ExitOK {
		t.Fatalf("run: %+v", r)
	}
	ids := sessionIDs(t, p)
	if len(ids) != 1 {
		t.Fatalf("sessions %v", ids)
	}
	id := ids[0]

	if r := p.rorch(t, "sessions", "rename", id, "calc helper work"); r.code != ExitOK || !strings.Contains(r.stdout, "calc helper work") {
		t.Fatalf("rename: %+v", r)
	}
	if r := p.rorch(t, "sessions", "note", id, "keep the public API unchanged"); r.code != ExitOK {
		t.Fatalf("note: %+v", r)
	}
	r := p.rorch(t, "sessions", "show", id)
	if r.code != ExitOK || !strings.Contains(r.stdout, "calc helper work") || !strings.Contains(r.stdout, "keep the public API unchanged") {
		t.Fatalf("show: %+v", r)
	}
	if r := p.rorch(t, "sessions", "current"); r.code != ExitOK || !strings.Contains(r.stdout, id) {
		t.Fatalf("current: %+v", r)
	}

	// Export is local, explicit, and never overwrites without --force.
	out := filepath.Join(t.TempDir(), "session.json")
	if r := p.rorch(t, "sessions", "export", id, "--output", out); r.code != ExitOK {
		t.Fatalf("export: %+v", r)
	}
	data, err := os.ReadFile(out)
	if err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(string(data), `"rorch.session.export"`) || !strings.Contains(string(data), id) || strings.Contains(string(data), "do-not-leak") {
		t.Fatalf("export content:\n%s", data)
	}
	if r := p.rorch(t, "sessions", "export", id, "--output", out); r.code == ExitOK {
		t.Fatal("export overwrote an existing file without --force")
	}

	// Transfer to the other provider creates a linked session.
	r = p.rorch(t, "--json", "sessions", "transfer", id, "--to", "agy", "--reason", "testing")
	if r.code != ExitOK {
		t.Fatalf("transfer: %+v", r)
	}
	m := decode(t, r)
	if m["provider"] != "antigravity" || m["parent_session_id"] != id {
		t.Fatalf("transfer JSON: %v", m)
	}
	if _, ok := m["provider_session_id"]; ok && m["provider_session_id"] != "" {
		t.Fatalf("native session id transferred: %v", m["provider_session_id"])
	}
	if ids := sessionIDs(t, p); len(ids) != 2 {
		t.Fatalf("after transfer: %v", ids)
	}

	// Archive hides the session from the default list; --undo restores it.
	if r := p.rorch(t, "sessions", "archive", id); r.code != ExitOK {
		t.Fatalf("archive: %+v", r)
	}
	if ids := sessionIDs(t, p); len(ids) != 1 {
		t.Fatalf("archived session listed: %v", ids)
	}
	if ids := sessionIDs(t, p, "--all"); len(ids) != 2 {
		t.Fatalf("--all: %v", ids)
	}
	if r := p.rorch(t, "sessions", "resume", id, "more"); r.code == ExitOK {
		t.Fatal("archived session resumed")
	}
	if r := p.rorch(t, "sessions", "archive", "--undo", id); r.code != ExitOK {
		t.Fatalf("unarchive: %+v", r)
	}

	// Deletion needs explicit confirmation.
	if r := p.rorch(t, "sessions", "delete", id); r.code == ExitOK {
		t.Fatal("deleted without confirmation")
	}
	if ids := sessionIDs(t, p); len(ids) != 2 {
		t.Fatalf("unconfirmed delete removed a session: %v", ids)
	}
	if r := p.rorch(t, "sessions", "delete", id, "--yes"); r.code != ExitOK {
		t.Fatalf("delete --yes: %+v", r)
	}
	if ids := sessionIDs(t, p); len(ids) != 1 {
		t.Fatalf("after delete: %v", ids)
	}
	if r := p.rorch(t, "sessions", "frobnicate"); r.code != ExitUsage {
		t.Fatalf("unknown subcommand: %+v", r)
	}
}

func TestModelsDetailsAndCapabilities(t *testing.T) {
	p := newProject(t, "success")
	r := p.rorch(t, "models", "--provider", "antigravity", "--capabilities")
	if r.code != ExitOK || !strings.Contains(r.stdout, "gemini-3-flash") {
		t.Fatalf("models --capabilities: %+v", r)
	}
	r = p.rorch(t, "models", "--details", "gemini-3-flash")
	if r.code != ExitOK || !strings.Contains(r.stdout, "gemini-3-flash") || !strings.Contains(strings.ToLower(r.stdout), "unknown") {
		t.Fatalf("models --details: %+v", r)
	}
	if r := p.rorch(t, "models", "--details", "no-such-model"); r.code == ExitOK {
		t.Fatalf("details of an unknown model succeeded: %+v", r)
	}
	if r := p.rorch(t, "models", "--provider", "nope"); r.code != ExitUsage {
		t.Fatalf("unknown provider: %+v", r)
	}
	r = p.rorch(t, "--json", "models", "--provider", "antigravity", "--refresh")
	if r.code != ExitOK || !strings.Contains(r.stdout, `"capability_snapshot"`) {
		t.Fatalf("models --refresh --json: %+v", r)
	}
}
