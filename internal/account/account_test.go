package account

import (
	"context"
	"errors"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"sync"
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/provider/providertest"
)

func TestMain(m *testing.M) {
	if providertest.Run() {
		return
	}
	os.Exit(m.Run())
}

func openTemp(t *testing.T) *Registry {
	t.Helper()
	r, w, err := Open(filepath.Join(t.TempDir(), "accounts"))
	if err != nil || len(w) != 0 {
		t.Fatalf("open: %v %v", err, w)
	}
	return r
}

func mustAdd(t *testing.T, r *Registry, o AddOptions) *Account {
	t.Helper()
	a, err := r.Add(o)
	if err != nil {
		t.Fatalf("add %s: %v", o.ID, err)
	}
	return a
}

func TestRegistryCRUDDefaultsAndPersistence(t *testing.T) {
	r := openTemp(t)
	a := mustAdd(t, r, AddOptions{Provider: "claude", ID: "claude-max-1", PlanLabel: "Max"})
	mustAdd(t, r, AddOptions{Provider: "claude", ID: "claude-max-2", PlanLabel: "Max"})
	mustAdd(t, r, AddOptions{Provider: "claude", ID: "claude-pro-1", PlanLabel: "Pro"})
	g1 := mustAdd(t, r, AddOptions{Provider: "antigravity", PlanLabel: "Pro"})
	// Antigravity supports one native account: no second profile, no other ID.
	if _, err := r.Add(AddOptions{Provider: "antigravity", ID: "agy-pro-2"}); !errors.Is(err, ErrSingleProfile) {
		t.Fatalf("second Antigravity profile: %v", err)
	}
	if _, err := r.Add(AddOptions{Provider: "antigravity"}); !errors.Is(err, ErrSingleProfile) {
		t.Fatalf("duplicate default Antigravity profile: %v", err)
	}

	if a.Isolation != IsolationConfigDir {
		t.Fatalf("claude account isolation = %s", a.Isolation)
	}
	if g1.ID != AntigravityProfileID || g1.Isolation != IsolationNative {
		t.Fatalf("antigravity profile: %+v", g1)
	}
	if r.DefaultID("claude") != "claude-max-1" || r.DefaultID("antigravity") != AntigravityProfileID {
		t.Fatalf("first account of each provider should be default: %v %v", r.DefaultID("claude"), r.DefaultID("antigravity"))
	}
	if _, err := r.Add(AddOptions{Provider: "claude", ID: "claude-max-1"}); !errors.Is(err, ErrDuplicate) {
		t.Fatalf("duplicate add: %v", err)
	}
	if _, err := r.Add(AddOptions{Provider: "gemini", ID: "g1"}); err == nil {
		t.Fatal("unknown provider must be rejected")
	}
	for _, bad := range []string{"", "../x", "a/b", "UPPER", ".hidden", strings.Repeat("a", 49)} {
		if _, err := r.Add(AddOptions{Provider: "claude", ID: bad}); err == nil {
			t.Fatalf("invalid id %q accepted", bad)
		}
	}
	if _, err := r.Rename("claude-max-1", "Claude Max 1"); err != nil {
		t.Fatal(err)
	}
	if _, err := r.SetDefault("claude-max-2"); err != nil {
		t.Fatal(err)
	}
	if _, err := r.SetEnabled("claude-pro-1", false); err != nil {
		t.Fatal(err)
	}
	if _, err := r.Use("claude-pro-1"); err == nil {
		t.Fatal("using a disabled account must fail")
	}

	// Reload from disk.
	r2, w, err := Open(r.Dir())
	if err != nil || len(w) != 0 {
		t.Fatalf("reopen: %v %v", err, w)
	}
	if r2.Len() != 4 || r2.DefaultID("claude") != "claude-max-2" {
		t.Fatalf("not persisted: len=%d default=%s", r2.Len(), r2.DefaultID("claude"))
	}
	got, _ := r2.Get("claude-max-1")
	if got.Name != "Claude Max 1" || got.PlanLabel != "Max" {
		t.Fatalf("rename/plan lost: %+v", got)
	}
	if p, _ := r2.Get("claude-pro-1"); p.Enabled {
		t.Fatal("disabled state lost")
	}
	b, _ := os.ReadFile(r2.Path())
	for _, forbidden := range []string{"token", "password", "secret"} {
		if strings.Contains(strings.ToLower(string(b)), forbidden) {
			t.Fatalf("registry must hold metadata only, found %q", forbidden)
		}
	}

	// Remove keeps the profile directory unless deletion is requested.
	dir, err := r2.ProfileDir(got)
	if err != nil {
		t.Fatal(err)
	}
	os.WriteFile(filepath.Join(dir, ".credentials.json"), []byte("{}"), 0o600)
	res, err := r2.Remove("claude-max-1", false)
	if err != nil || res.ProfileDeleted {
		t.Fatalf("remove: %v %+v", err, res)
	}
	if _, err := os.Stat(dir); err != nil {
		t.Fatal("profile directory must survive unregistering")
	}
	if _, err := r2.Get("claude-max-1"); !errors.Is(err, ErrNotFound) {
		t.Fatal("account still registered")
	}
	mustAdd(t, r2, AddOptions{Provider: "claude", ID: "claude-max-1"})
	res, err = r2.Remove("claude-max-1", true)
	if err != nil || !res.ProfileDeleted {
		t.Fatalf("remove with delete: %v %+v", err, res)
	}
	if _, err := os.Stat(dir); !os.IsNotExist(err) {
		t.Fatal("profile directory should be deleted on explicit request")
	}
	// Removing the default picks another enabled account.
	if _, err := r2.Remove("claude-max-2", false); err != nil {
		t.Fatal(err)
	}
	if d := r2.DefaultID("claude"); d != "" {
		t.Fatalf("only a disabled account remains; default should be empty, got %q", d)
	}
}

func TestNativeAccountRules(t *testing.T) {
	r := openTemp(t)
	n := mustAdd(t, r, AddOptions{Provider: "claude", ID: "claude-native", Native: true})
	if n.Isolation != IsolationNative {
		t.Fatal(n.Isolation)
	}
	if _, err := r.Add(AddOptions{Provider: "claude", ID: "claude-native-2", Native: true}); err == nil {
		t.Fatal("two native claude accounts must be refused")
	}
	if !SessionBelongs("", n) || !SessionBelongs("claude-native", n) || SessionBelongs("other", n) {
		t.Fatal("native account session affinity wrong")
	}
	iso := mustAdd(t, r, AddOptions{Provider: "claude", ID: "claude-max-1"})
	if SessionBelongs("", iso) {
		t.Fatal("legacy sessions belong to the native login, never to an isolated profile")
	}
	if !SessionBelongs("", nil) || SessionBelongs("claude-max-1", nil) {
		t.Fatal("nil account = native login without registry")
	}
}

func TestCorruptRegistryRecovery(t *testing.T) {
	dir := filepath.Join(t.TempDir(), "accounts")
	os.MkdirAll(dir, 0o700)
	os.WriteFile(filepath.Join(dir, "registry.json"), []byte("{not json"), 0o600)
	r, w, err := Open(dir)
	if err != nil {
		t.Fatal(err)
	}
	if len(w) != 1 || !strings.Contains(w[0], "moved to") || r.Len() != 0 {
		t.Fatalf("expected recovery warning, got %v len=%d", w, r.Len())
	}
	matches, _ := filepath.Glob(filepath.Join(dir, "registry.json.corrupt-*"))
	if len(matches) != 1 {
		t.Fatalf("corrupt file should be kept aside: %v", matches)
	}
	mustAdd(t, r, AddOptions{Provider: "claude", ID: "c1"})

	// A newer schema is loaded read-only and never overwritten.
	os.WriteFile(filepath.Join(dir, "registry.json"), []byte(`{"schema":"rorch.accounts","version":99,"data":{"accounts":[]}}`), 0o600)
	r2, w2, err := Open(dir)
	if err != nil || len(w2) == 0 {
		t.Fatalf("newer schema: %v %v", err, w2)
	}
	if _, err := r2.Add(AddOptions{Provider: "claude", ID: "c2"}); err == nil {
		t.Fatal("must not overwrite a newer registry")
	}
}

func TestPermissionsAndSymlinkProtection(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("POSIX permissions")
	}
	r := openTemp(t)
	a := mustAdd(t, r, AddOptions{Provider: "claude", ID: "claude-max-1"})
	dir, err := r.ProfileDir(a)
	if err != nil {
		t.Fatal(err)
	}
	for _, d := range []string{r.Dir(), filepath.Dir(dir), dir} {
		fi, err := os.Stat(d)
		if err != nil || fi.Mode().Perm() != 0o700 {
			t.Fatalf("%s mode %v err %v", d, fi.Mode().Perm(), err)
		}
	}
	fi, _ := os.Stat(r.Path())
	if fi.Mode().Perm() != 0o600 {
		t.Fatalf("registry mode %v", fi.Mode().Perm())
	}
	// A symlinked profile directory is refused.
	target := t.TempDir()
	evil := AddOptions{Provider: "claude", ID: "evil"}
	os.Symlink(target, filepath.Join(r.Dir(), "claude", "evil"))
	if _, err := r.Add(evil); err == nil || !strings.Contains(err.Error(), "symbolic link") {
		t.Fatalf("symlinked profile dir must be refused, got %v", err)
	}
}

func TestEnvIsolationNoLeakage(t *testing.T) {
	base := []string{"PATH=/bin", "ANTHROPIC_API_KEY=sk-ant-x", "CLAUDE_CODE_OAUTH_TOKEN=t", "CLAUDE_CONFIG_DIR=/old", "HOME=/h"}
	a := &Account{ID: "claude-max-1", Provider: "claude", Isolation: IsolationConfigDir}
	dir := filepath.Join(t.TempDir(), "p")
	env, err := Env(a, dir, base)
	if err != nil {
		t.Fatal(err)
	}
	joined := strings.Join(env, "\n")
	if strings.Contains(joined, "sk-ant-x") || strings.Contains(joined, "OAUTH_TOKEN") || strings.Contains(joined, "/old") {
		t.Fatalf("credential env leaked: %v", env)
	}
	if env[len(env)-1] != "CLAUDE_CONFIG_DIR="+dir || !strings.Contains(joined, "PATH=/bin") {
		t.Fatalf("bad env: %v", env)
	}
	if base[1] != "ANTHROPIC_API_KEY=sk-ant-x" {
		t.Fatal("base slice was modified")
	}
	if _, err := Env(a, "relative/dir", base); err == nil {
		t.Fatal("relative profile dir must be refused")
	}
	if e, err := Env(&Account{Provider: "claude", Isolation: IsolationNative}, "", base); err != nil || e != nil {
		t.Fatal("native accounts inherit the environment unchanged")
	}
	if _, err := Env(&Account{ID: "g", Provider: "antigravity", Isolation: "unsupported"}, "", base); !errors.Is(err, provider.ErrNotIsolated) {
		t.Fatalf("unsupported isolation must fail: %v", err)
	}
	if os.Getenv("CLAUDE_CONFIG_DIR") == dir {
		t.Fatal("parent environment mutated")
	}
}

// Backend-redirect variables would send an isolated account's requests to
// Bedrock, Vertex AI or another endpoint instead of its own login.
func TestEnvStripsBackendRedirects(t *testing.T) {
	base := []string{"PATH=/bin", "CLAUDE_CODE_USE_BEDROCK=1", "claude_code_use_vertex=1", "CLAUDE_CODE_USE_FOUNDRY=1",
		"ANTHROPIC_BASE_URL=https://proxy.example", "ANTHROPIC_AUTH_TOKEN=t", "ANTHROPIC_CUSTOM_HEADERS=X-Key: k",
		"ANTHROPIC_MODEL=opus", "CLAUDE_CODE_MAX_OUTPUT_TOKENS=100"}
	a := &Account{ID: "claude-max-1", Provider: "claude", Isolation: IsolationConfigDir}
	dir := filepath.Join(t.TempDir(), "p")
	env, err := Env(a, dir, base)
	if err != nil {
		t.Fatal(err)
	}
	want := []string{"PATH=/bin", "ANTHROPIC_MODEL=opus", "CLAUDE_CODE_MAX_OUTPUT_TOKENS=100", "CLAUDE_CONFIG_DIR=" + dir}
	if strings.Join(env, "\n") != strings.Join(want, "\n") {
		t.Fatalf("env %v, want %v", env, want)
	}
}

func TestSelect(t *testing.T) {
	r := openTemp(t)
	if s, err := r.Select(SelectInput{Provider: "claude"}); err != nil || s.Account != nil {
		t.Fatalf("no accounts -> native: %+v %v", s, err)
	}
	mustAdd(t, r, AddOptions{Provider: "claude", ID: "claude-max-1"})
	mustAdd(t, r, AddOptions{Provider: "claude", ID: "claude-max-2"})
	mustAdd(t, r, AddOptions{Provider: "antigravity"})

	s, _ := r.Select(SelectInput{Provider: "claude"})
	if s.Account.ID != "claude-max-1" {
		t.Fatalf("default: %+v", s)
	}
	s, _ = r.Select(SelectInput{Provider: "claude", Explicit: "claude-max-2"})
	if s.Account.ID != "claude-max-2" {
		t.Fatal("explicit")
	}
	if _, err := r.Select(SelectInput{Provider: "claude", Explicit: "default"}); err == nil {
		t.Fatal("cross-provider explicit selection must fail")
	}
	if s, err := r.Select(SelectInput{Provider: "antigravity"}); err != nil || s.Account.ID != AntigravityProfileID {
		t.Fatalf("antigravity default profile: %+v %v", s, err)
	}
	r.Use("claude-max-2")
	if s, _ = r.Select(SelectInput{Provider: "claude"}); s.Account.ID != "claude-max-2" {
		t.Fatal("active account should win over default")
	}
	if s, _ = r.Select(SelectInput{Provider: "claude", Interactive: "claude-max-1"}); s.Account.ID != "claude-max-1" {
		t.Fatal("interactive selection should win")
	}
	// Without auto selection an exhausted account is still used: the user
	// decides when to switch.
	quota := func(id string) QuotaState {
		if id == "claude-max-2" {
			return QuotaExhausted
		}
		return QuotaUnknown
	}
	if s, _ = r.Select(SelectInput{Provider: "claude", Quota: quota}); s.Account.ID != "claude-max-2" {
		t.Fatal("no silent switching without auto selection")
	}
	s, err := r.Select(SelectInput{Provider: "claude", Auto: true, Quota: quota})
	if err != nil || s.Account.ID != "claude-max-1" || !strings.Contains(s.Reason, "automatic") {
		t.Fatalf("auto selection: %+v %v", s, err)
	}
	r.SetEnabled("claude-max-1", false)
	if _, err := r.Select(SelectInput{Provider: "claude", Auto: true, Quota: quota}); !errors.Is(err, ErrNoEligible) {
		t.Fatalf("expected no eligible account, got %v", err)
	}
}

func TestCheckerAndLoginWithFakeCLI(t *testing.T) {
	claudePath, agyPath := providertest.Install(t)
	t.Setenv("ANTHROPIC_API_KEY", "sk-ant-should-be-stripped")
	rec := filepath.Join(t.TempDir(), "rec.jsonl")
	t.Setenv("FAKE_RECORD", rec)
	r := openTemp(t)
	c := &Checker{Registry: r, ClaudePath: claudePath, AgyPath: agyPath}
	m1 := mustAdd(t, r, AddOptions{Provider: "claude", ID: "claude-max-1"})
	m2 := mustAdd(t, r, AddOptions{Provider: "claude", ID: "claude-max-2"})
	g1 := mustAdd(t, r, AddOptions{Provider: "antigravity"})

	st := c.CheckAll(context.Background(), []*Account{m1, m2, g1})
	if st["claude-max-1"].State != provider.AuthMissing || st["claude-max-2"].State != provider.AuthMissing {
		t.Fatalf("fresh profiles must be unauthenticated: %+v", st)
	}
	if st["default"].State != provider.AuthOK {
		t.Fatalf("native agy login: %+v", st["default"])
	}

	if _, err := c.Login(context.Background(), m1, LoginIO{}); err != nil {
		t.Fatal(err)
	}
	// ROrchestrator never starts the Antigravity sign-in itself.
	if _, err := c.Login(context.Background(), g1, LoginIO{}); !errors.Is(err, ErrManualLogin) {
		t.Fatalf("antigravity login must be manual: %v", err)
	}
	st = c.CheckAll(context.Background(), []*Account{m1, m2})
	if st["claude-max-1"].State != provider.AuthOK || !st["claude-max-1"].DirVerified {
		t.Fatalf("after login: %+v", st["claude-max-1"])
	}
	if st["claude-max-2"].State != provider.AuthMissing {
		t.Fatalf("login of one profile must not sign in another: %+v", st["claude-max-2"])
	}
	cached, _ := r.Get("claude-max-1")
	if cached.State() != provider.AuthOK {
		t.Fatal("status not recorded")
	}
	for _, x := range providertest.ReadRecords(t, rec) {
		if len(x.CredentialEnv) != 0 {
			t.Fatalf("credential env reached an isolated profile: %+v", x)
		}
		if x.Args[0] == "logout" {
			t.Fatal("never log out")
		}
	}
}

func TestConcurrentEnvNoCrossTalk(t *testing.T) {
	r := openTemp(t)
	var wg sync.WaitGroup
	envs := make([][]string, 8)
	ids := []string{"c0", "c1", "c2", "c3", "c4", "c5", "c6", "c7"}
	for _, id := range ids {
		mustAdd(t, r, AddOptions{Provider: "claude", ID: id})
	}
	for i, id := range ids {
		wg.Add(1)
		go func(i int, id string) {
			defer wg.Done()
			a, _ := r.Get(id)
			envs[i], _ = r.EnvFor(a)
		}(i, id)
	}
	wg.Wait()
	for i, e := range envs {
		want := string(filepath.Separator) + filepath.Join("claude", ids[i])
		if !strings.HasSuffix(e[len(e)-1], want) {
			t.Fatalf("env %d has %s", i, e[len(e)-1])
		}
	}
}

func TestUnsupportedAntigravityConfigIgnoredOnLoad(t *testing.T) {
	dir := t.TempDir()
	doc := `{"schema":"rorch.accounts","version":1,"data":{"accounts":[
{"id":"default","provider":"antigravity","isolation":"native","enabled":true},
{"id":"agy-pro-2","provider":"antigravity","isolation":"unsupported","enabled":true},
{"id":"agy-flash-1","provider":"antigravity","isolation":"native","enabled":true}],"defaults":{},"active":{}}}`
	if err := os.WriteFile(filepath.Join(dir, "registry.json"), []byte(doc), 0o600); err != nil {
		t.Fatal(err)
	}
	r, warns, err := Open(dir)
	if err != nil {
		t.Fatal(err)
	}
	if got := r.ForProvider("antigravity"); len(got) != 1 || got[0].ID != AntigravityProfileID {
		t.Fatalf("antigravity accounts after load: %+v", got)
	}
	if len(warns) != 2 {
		t.Fatalf("expected two warnings about ignored entries, got %v", warns)
	}
}

func TestProviderCapabilities(t *testing.T) {
	c := StaticCapabilities("claude")
	if !c.SupportsMultipleAccounts || !c.SupportsManagedLogin {
		t.Fatalf("claude caps %+v", c)
	}
	g := StaticCapabilities("antigravity")
	if g.SupportsMultipleAccounts || g.SupportsAccountSwitching || g.SupportsManagedLogin || g.SupportsQuotaMonitoring {
		t.Fatalf("antigravity static caps %+v", g)
	}
	old := DetectCapabilities("antigravity", provider.Installation{Path: "/x/agy", Version: "1.5.9"})
	if old.SupportsQuotaMonitoring || !old.Detected {
		t.Fatalf("old agy must not claim quota monitoring: %+v", old)
	}
	cur := DetectCapabilities("antigravity", provider.Installation{Path: "/x/agy", Version: "1.5.22", Capabilities: provider.Capabilities{Resume: true}})
	if !cur.SupportsQuotaMonitoring || !cur.SupportsNativeSessionResume || cur.SupportsMultipleAccounts {
		t.Fatalf("agy 1.5.22 caps %+v", cur)
	}
}

func TestAntigravityAuthStates(t *testing.T) {
	_, agyPath := providertest.Install(t)
	prof := &Account{ID: AntigravityProfileID, Provider: ProviderAntigravity, Isolation: IsolationNative, Enabled: true}
	c := &Checker{AgyPath: agyPath}
	if st := c.Check(context.Background(), prof); st.State != provider.AuthOK {
		t.Fatalf("signed in: %+v", st)
	}
	t.Setenv("FAKE_SCENARIO", "logged_out")
	if st := c.Check(context.Background(), prof); st.State != provider.AuthMissing || !strings.Contains(st.Detail, "agy login") {
		t.Fatalf("logged out: %+v", st)
	}
	t.Setenv("FAKE_SCENARIO", "unverifiable_auth")
	if st := c.Check(context.Background(), prof); st.State != provider.AuthUnknown {
		t.Fatalf("unverifiable auth must be UNKNOWN, not AUTHENTICATED: %+v", st)
	}
	missing := &Checker{AgyPath: filepath.Join(t.TempDir(), "agy")}
	if st := missing.Check(context.Background(), prof); st.State != provider.AuthNotInstalled {
		t.Fatalf("missing CLI: %+v", st)
	}
}
