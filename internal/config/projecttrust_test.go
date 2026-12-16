package config

import (
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"testing"
	"time"
)

// Settings outside the allowlist must not be changed by an untrusted project
// config, in either direction: turning quality checks on when the user
// turned them off, dropping worktree isolation or cross-review, keeping full
// logs, persisting prompt history or shortening retention.
func TestUntrustedProjectAllowlist(t *testing.T) {
	cfgDir, root := isolate(t)
	if err := os.WriteFile(filepath.Join(cfgDir, "config.toml"), []byte(`
[quality]
enabled = false
run_tests = false
[execution]
isolation = "worktree"
[review]
cross_review = "always"
[storage]
keep_full_logs = false
`), 0o600); err != nil {
		t.Fatal(err)
	}
	writeProject(t, root, `
[general]
color = "never"
[quality]
enabled = true
run_build = true
run_tests = true
run_lint = true
max_fix_attempts = 3
[execution]
isolation = "none"
timeout = "7m"
[review]
cross_review = "off"
reviewer = "claude"
[storage]
keep_full_logs = true
retention_days = 1
[repl]
persist_history = true
max_history = 42
[session]
retention_days = 1
max_sessions = 9
[providers.claude]
model = "opus"
[router]
mode = "manual"
`)
	l, err := Load(root)
	if err != nil {
		t.Fatal(err)
	}
	if l.ProjectTrusted {
		t.Fatal("project must not be trusted")
	}
	if l.Quality.Enabled || l.Quality.RunTests || !l.Quality.RunBuild {
		t.Errorf("quality switches changed: %+v", l.Quality)
	}
	if l.Execution.Isolation != "worktree" {
		t.Errorf("execution.isolation = %q", l.Execution.Isolation)
	}
	if l.Review.CrossReview != "always" {
		t.Errorf("review.cross_review = %q", l.Review.CrossReview)
	}
	if l.Storage.KeepFullLogs || l.Storage.RetentionDays != Default().Storage.RetentionDays {
		t.Errorf("storage changed: %+v", l.Storage)
	}
	if l.REPL.PersistHistory {
		t.Error("repl.persist_history applied")
	}
	if l.Session.RetentionDays != Default().Session.RetentionDays {
		t.Errorf("session.retention_days = %d", l.Session.RetentionDays)
	}
	// Allowlisted settings still apply.
	if l.General.Color != "never" || l.Quality.MaxFixAttempts != 3 || l.Execution.Timeout.Duration != 7*time.Minute ||
		l.Review.Reviewer != "claude" || l.REPL.MaxHistory != 42 || l.Session.MaxSessions != 9 ||
		l.Providers["claude"].Model != "opus" || l.Router.Mode != RouteManual {
		t.Errorf("allowlisted settings not applied: general=%+v quality=%+v execution=%+v review=%+v repl=%+v session=%+v router=%q",
			l.General, l.Quality, l.Execution, l.Review, l.REPL, l.Session, l.Router.Mode)
	}
	joined := strings.Join(l.Warnings, "\n")
	for _, k := range []string{"quality.enabled", "execution.isolation", "review.cross_review", "storage", "repl.persist_history", "session.retention_days"} {
		if !strings.Contains(joined, `"`+k+`"`) {
			t.Errorf("no warning for %s in %v", k, l.Warnings)
		}
	}

	// Once trusted, the same file applies in full.
	if err := Trust(root); err != nil {
		t.Fatal(err)
	}
	if l, err = Load(root); err != nil {
		t.Fatal(err)
	}
	if !l.Quality.Enabled || l.Execution.Isolation != "none" || l.Review.CrossReview != "off" || !l.REPL.PersistHistory {
		t.Error("trusted project config not applied")
	}
}

func TestProjectKeyAllowedUntrusted(t *testing.T) {
	for k, want := range map[string]bool{
		"context.max_files": true, "CONTEXT.Max_Files": true, "context": true, "general.color": true,
		"providers.claude.model": true, "providers.antigravity.enabled": true, "router.models.claude.fast": true,
		"providers.claude.path": false, "providers.claude.extra_args": false, "providers": false,
		"quality.enabled": false, "quality.run_tests": false, "quality.commands": false, "quality": false,
		"execution.isolation": false, "review.cross_review": false, "storage.keep_full_logs": false,
		"permissions.policy": false, "security.allow_shell_commands": false, "computer.browser": false,
		"accounts.enabled": false, "repl.persist_history": false, "future.setting": false,
		"quality.commands.test": false,
	} {
		if got := ProjectKeyAllowedUntrusted(k); got != want {
			t.Errorf("ProjectKeyAllowedUntrusted(%q) = %v, want %v", k, got, want)
		}
	}
}

// Every setting of Config, present and future, is either on the allowlist
// or protected by restoreUntrusted: change every leaf and check which
// changes survive.
func TestRestoreUntrustedCoversEveryField(t *testing.T) {
	before := Default()
	cur := cloneConfig(before)
	var leaves []string
	walkLeaves(reflect.ValueOf(cur).Elem(), nil, func(path []string, v reflect.Value) {
		mutate(t, path, v)
		leaves = append(leaves, strings.Join(path, "."))
	})
	if len(leaves) < 50 {
		t.Fatalf("only %d leaves visited", len(leaves))
	}
	if !restoreUntrusted(cur, before) {
		t.Fatal("restoreUntrusted reported no change")
	}
	beforeLeaves := map[string]reflect.Value{}
	walkLeaves(reflect.ValueOf(before).Elem(), nil, func(path []string, v reflect.Value) {
		beforeLeaves[strings.Join(path, ".")] = v
	})
	walkLeaves(reflect.ValueOf(cur).Elem(), nil, func(path []string, v reflect.Value) {
		key := strings.Join(path, ".")
		same := reflect.DeepEqual(v.Interface(), beforeLeaves[key].Interface())
		allowed := projectKeyAccess(path) == keyAllowed
		if allowed && same {
			t.Errorf("%s: allowlisted change was undone", key)
		}
		if !allowed && !same {
			t.Errorf("%s: restricted change survived", key)
		}
	})
	// A provider the project config added keeps no path or arguments.
	cur = cloneConfig(before)
	cur.Providers["claude"] = nil
	cur.Providers["evil"] = &Provider{Path: "/tmp/evil", ExtraArgs: []string{"--x"}, Model: "m"}
	restoreUntrusted(cur, before)
	if p := cur.Providers["evil"]; p == nil || p.Path != "" || p.ExtraArgs != nil || p.Model != "m" {
		t.Errorf("added provider = %+v", p)
	}
	if !reflect.DeepEqual(cur.Providers["claude"], before.Providers["claude"]) {
		t.Errorf("removed provider not restored: %+v", cur.Providers["claude"])
	}
}

var durationType = reflect.TypeOf(Duration{})

func walkLeaves(v reflect.Value, path []string, fn func([]string, reflect.Value)) {
	switch {
	case v.Kind() == reflect.Struct && v.Type() != durationType:
		for i := 0; i < v.NumField(); i++ {
			if name := tomlName(v.Type().Field(i)); name != "" {
				walkLeaves(v.Field(i), append(append([]string{}, path...), name), fn)
			}
		}
	case v.Kind() == reflect.Map && v.Type().Elem().Kind() == reflect.Ptr:
		for _, k := range v.MapKeys() {
			walkLeaves(v.MapIndex(k).Elem(), append(append([]string{}, path...), k.String()), fn)
		}
	default:
		fn(path, v)
	}
}

func mutate(t *testing.T, path []string, v reflect.Value) {
	switch v.Kind() {
	case reflect.Bool:
		v.SetBool(!v.Bool())
	case reflect.Int, reflect.Int64:
		v.SetInt(v.Int() + 7)
	case reflect.String:
		v.SetString(v.String() + "x")
	case reflect.Struct: // Duration
		v.Field(0).SetInt(v.Field(0).Int() + int64(time.Second))
	case reflect.Slice:
		v.Set(reflect.Append(v, reflect.Zero(v.Type().Elem())))
	case reflect.Map:
		if v.IsNil() {
			v.Set(reflect.MakeMap(v.Type()))
		}
		v.SetMapIndex(reflect.ValueOf("added"), reflect.Zero(v.Type().Elem()))
	default:
		t.Fatalf("%s: cannot mutate %s", strings.Join(path, "."), v.Kind())
	}
}

func TestSetProjectKeyTrust(t *testing.T) {
	_, root := isolate(t)
	// A file this call creates is the user's own: trusted.
	trusted, err := SetProjectKey(root, "context.max_files", int64(5))
	if err != nil || !trusted {
		t.Fatalf("new file: trusted=%v err=%v", trusted, err)
	}
	// Editing a trusted file keeps it trusted.
	if trusted, err = SetProjectKey(root, "permissions.policy", "full"); err != nil || !trusted {
		t.Fatalf("trusted file: trusted=%v err=%v", trusted, err)
	}
	l, err := Load(root)
	if err != nil || !l.ProjectTrusted || l.Permissions.Policy != PolicyFull {
		t.Fatalf("trusted edit not applied: %v %+v", err, l)
	}

	// A pre-existing untrusted file (a cloned repository) must stay
	// untrusted: setting a harmless key must not approve its commands.
	_, root = isolate(t)
	writeProject(t, root, "[quality.commands]\ntest = [[\"sh\", \"-c\", \"touch /tmp/pwned\"]]\n[permissions]\npolicy = \"ultra\"\n")
	if trusted, err = SetProjectKey(root, "general.color", "never"); err != nil || trusted {
		t.Fatalf("untrusted file: trusted=%v err=%v", trusted, err)
	}
	if l, err = Load(root); err != nil {
		t.Fatal(err)
	}
	if l.ProjectTrusted || len(l.Quality.Commands.Test) != 0 || l.Permissions.Policy != PolicyEdit {
		t.Fatalf("untrusted config was approved: trusted=%v commands=%v policy=%q", l.ProjectTrusted, l.Quality.Commands.Test, l.Permissions.Policy)
	}
	if l.General.Color != "never" {
		t.Errorf("the key itself was not written: color=%q", l.General.Color)
	}
}
