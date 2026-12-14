package index

import (
	"context"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

func write(t *testing.T, root, rel, content string) {
	t.Helper()
	p := filepath.Join(root, rel)
	os.MkdirAll(filepath.Dir(p), 0o755)
	if err := os.WriteFile(p, []byte(content), 0o644); err != nil {
		t.Fatal(err)
	}
}

func fixture(t *testing.T) string {
	root := t.TempDir()
	write(t, root, "go.mod", "module example.com/app\n\ngo 1.22\n\nrequire github.com/spf13/cobra v1.8.0\n")
	write(t, root, "cmd/app/main.go", "package main\n\nimport \"example.com/app/internal/auth\"\n\nfunc main() { auth.Login() }\n")
	write(t, root, "internal/auth/auth.go", `package auth

// Authenticator validates credentials.
type Authenticator interface {
	Authenticate(user, pass string) error
}

type Session struct{ ID string }

// Login performs a login.
func Login() error { return nil }

func (s *Session) Refresh() error { return nil }
`)
	write(t, root, "internal/auth/auth_test.go", "package auth\n\nimport \"testing\"\n\nfunc TestLogin(t *testing.T) {}\n")
	write(t, root, ".env", "API_KEY=abcdefghijklmnop\n")
	write(t, root, "keys/server.txt", "-----BEGIN RSA PRIVATE KEY-----\nMIIabc\n-----END RSA PRIVATE KEY-----\n")
	write(t, root, "node_modules/x/index.js", "module.exports = 1\n")
	write(t, root, "web/app.ts", "import { api } from './api'\nexport interface User { id: string }\nexport function loadUser(id: string) {}\n")
	write(t, root, "db/schema.sql", "CREATE TABLE users (id int);\n")
	write(t, root, "image.bin", "abc\x00def")
	return root
}

func TestUpdateIncremental(t *testing.T) {
	root := fixture(t)
	idx := Load(root)
	st, err := idx.Update(context.Background(), Options{})
	if err != nil {
		t.Fatal(err)
	}
	for _, bad := range []string{".env", "keys/server.txt", "node_modules/x/index.js", "image.bin"} {
		if idx.Files[bad] != nil {
			t.Errorf("%s should be excluded", bad)
		}
	}
	if st.Added != 6 || st.Total != 6 {
		t.Fatalf("stats %+v files %v", st, idx.SortedPaths())
	}
	auth := idx.Files["internal/auth/auth.go"]
	names := []string{}
	for _, s := range auth.Symbols {
		names = append(names, s.Kind+":"+s.Name)
	}
	got := strings.Join(names, ",")
	for _, want := range []string{"interface:Authenticator", "struct:Session", "func:Login", "method:Session.Refresh"} {
		if !strings.Contains(got, want) {
			t.Errorf("symbols %s missing %s", got, want)
		}
	}
	if !idx.Files["cmd/app/main.go"].IsMain || !idx.Files["internal/auth/auth_test.go"].IsTest {
		t.Error("main/test detection failed")
	}
	m := idx.Map
	if m.GoModule != "example.com/app" || len(m.Frameworks) != 1 || m.Frameworks[0] != "Cobra" {
		t.Errorf("map %+v", m)
	}
	if deps := m.ModuleGraph["cmd/app"]; len(deps) != 1 || deps[0] != "internal/auth" {
		t.Errorf("graph %v", m.ModuleGraph)
	}
	if len(m.SchemaFiles) != 1 || len(m.Interfaces) < 2 {
		t.Errorf("schema %v interfaces %v", m.SchemaFiles, m.Interfaces)
	}
	if err := idx.Save(); err != nil {
		t.Fatal(err)
	}

	// Second run: nothing re-read.
	idx2 := Load(root)
	st, _ = idx2.Update(context.Background(), Options{})
	if st.Reused != 6 || st.Added+st.Updated+st.Removed != 0 {
		t.Fatalf("second run %+v", st)
	}
	// Touch without change: reused via hash. Modify one, delete one.
	future := time.Now().Add(2 * time.Second)
	os.Chtimes(filepath.Join(root, "db/schema.sql"), future, future)
	write(t, root, "web/app.ts", "export function loadUsers() {}\n")
	os.Remove(filepath.Join(root, "internal/auth/auth_test.go"))
	st, _ = idx2.Update(context.Background(), Options{})
	if st.Updated != 1 || st.Removed != 1 || st.Reused != 4 {
		t.Fatalf("third run %+v", st)
	}
	if idx2.Files["web/app.ts"].Symbols[0].Name != "loadUsers" {
		t.Fatal("changed file not re-parsed")
	}
}

func TestGitignoreRespected(t *testing.T) {
	if _, err := exec.LookPath("git"); err != nil {
		t.Skip("git missing")
	}
	root := fixture(t)
	write(t, root, ".gitignore", "web/\n")
	cmd := exec.Command("git", "init", "-q")
	cmd.Dir = root
	if out, err := cmd.CombinedOutput(); err != nil {
		t.Fatal(string(out))
	}
	idx := Load(root)
	if _, err := idx.Update(context.Background(), Options{}); err != nil {
		t.Fatal(err)
	}
	if !idx.GitRepo || idx.Files["web/app.ts"] != nil {
		t.Fatalf("gitignored file indexed (git=%v)", idx.GitRepo)
	}
	if idx.Files["internal/auth/auth.go"] == nil {
		t.Fatal("tracked file missing")
	}
}

func TestTermsAndSplit(t *testing.T) {
	if got := strings.Join(SplitIdentifier("parseHTTPResponse_v2"), " "); got != "parse http response v 2" {
		t.Fatalf("split = %q", got)
	}
	terms := Terms("func handleUserLogin(ctx) { return nil }")
	if terms["handleuserlogin"] != 1 || terms["handl"] != 1 || terms["login"] != 1 || terms["return"] != 0 {
		t.Fatalf("terms %v", terms)
	}
	groups := [][]string{{"handlers", "handling", "handle", "handled"}, {"resume", "resumes", "resumed"}, {"tests", "testing", "test"}, {"matches", "match"}}
	for _, g := range groups {
		for _, w := range g[1:] {
			if Stem(w) != Stem(g[0]) {
				t.Errorf("Stem(%q)=%q != Stem(%q)=%q", w, Stem(w), g[0], Stem(g[0]))
			}
		}
	}
	for _, w := range []string{"across", "never", "status"} {
		if Stem(w) != w {
			t.Errorf("Stem(%q) = %q, want unchanged", w, Stem(w))
		}
	}
}

func TestRegexExtraction(t *testing.T) {
	ex := Extract("a.py", "Python", []byte("import os\nfrom app.models import User\n\nclass Repo:\n    def save(self):\n        pass\n"))
	if len(ex.Symbols) != 2 || ex.Symbols[0].Name != "Repo" || ex.Symbols[1].Name != "save" || len(ex.Imports) != 2 {
		t.Fatalf("%+v", ex)
	}
	ex = Extract("lib.rs", "Rust", []byte("use std::io;\npub struct Config {}\nimpl Config {\n  pub fn load() {}\n}\n"))
	if len(ex.Symbols) != 3 {
		t.Fatalf("%+v", ex)
	}
}
