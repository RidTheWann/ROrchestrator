package cli

import (
	"bytes"
	"context"
	"errors"
	"flag"
	"os/exec"
	"reflect"
	"regexp"
	"sort"
	"strconv"
	"strings"
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/ui"
)

func TestCommandSpecsCoverEveryCommand(t *testing.T) {
	names := map[string]bool{}
	for _, c := range commands() {
		names[c.name] = true
		if _, ok := commandSpecs[c.name]; !ok {
			t.Errorf("command %q has no entry in commandSpecs", c.name)
		}
	}
	for n := range commandSpecs {
		if !names[n] {
			t.Errorf("commandSpecs has %q, which is not a registered command", n)
		}
	}
}

// specFlags maps flag name -> takes a value.
func specFlags(flags []flagSpec) map[string]bool {
	m := map[string]bool{}
	for _, f := range flags {
		m[f.name] = f.value
	}
	return m
}

func flagSetFlags(fs *flag.FlagSet) map[string]bool {
	m := map[string]bool{}
	fs.VisitAll(func(f *flag.Flag) {
		b, ok := f.Value.(interface{ IsBoolFlag() bool })
		m[f.Name] = !(ok && b.IsBoolFlag())
	})
	return m
}

// TestCommandSpecMatchesFlagSets asks every command and subcommand for
// --help and compares the flag set it defines with commandSpecs, so the
// completion scripts and flag hoisting cannot fall behind the commands.
func TestCommandSpecMatchesFlagSets(t *testing.T) {
	t.Setenv("RORCH_CONFIG_DIR", t.TempDir())
	t.Setenv("RORCH_STATE_DIR", t.TempDir())
	t.Setenv("NO_COLOR", "1")
	root := t.TempDir()

	var got *flag.FlagSet
	onNewFlags = func(fs *flag.FlagSet) { got = fs }
	defer func() { onNewFlags = nil }()

	run := func(label string, c command, args []string, want []flagSpec) {
		t.Helper()
		got = nil
		var out, errb bytes.Buffer
		a := &App{Stdout: &out, Stderr: &errb, project: root, color: "never"}
		a.out, a.errOut = ui.New(&out, "never"), ui.New(&errb, "never")
		err := c.run(a, context.Background(), append(args, "--help"))
		a.closeEngines()
		if !errors.Is(err, flag.ErrHelp) {
			t.Errorf("%s --help: err = %v, want flag.ErrHelp (stderr %q)", label, err, errb.String())
			return
		}
		if got == nil {
			t.Errorf("%s: no flag set was created", label)
			return
		}
		if g, w := flagSetFlags(got), specFlags(want); !reflect.DeepEqual(g, w) {
			t.Errorf("%s: flag set %v, commandSpecs says %v", label, g, w)
		}
	}
	for _, c := range commands() {
		spec := commandSpecs[c.name]
		if len(spec.subs) == 0 {
			if !spec.noFlagParse {
				run(c.name, c, nil, spec.flags)
			}
			continue
		}
		if !spec.noFlagParse {
			want := spec.flags
			if d, ok := spec.sub(spec.defaultSub); ok {
				want = append(append([]flagSpec{}, want...), d.flags...)
			}
			run(c.name, c, nil, want)
		}
		for _, s := range spec.subs {
			if !s.noFlagParse {
				run(c.name+" "+s.name, c, []string{s.name}, s.flags)
			}
		}
	}

	a := &App{}
	fs, _, _, _ := a.globalFlagSet()
	if g, w := flagSetFlags(fs), specFlags(globalFlagSpecs); !reflect.DeepEqual(g, w) {
		t.Errorf("global flags %v, globalFlagSpecs says %v", g, w)
	}
}

func TestHoistGlobalFlags(t *testing.T) {
	cases := []struct {
		ro    bool
		in    []string
		want  []string
		json  bool
		quiet bool
	}{
		{in: []string{"doctor", "--json"}, want: []string{"doctor"}, json: true},
		{in: []string{"--no-color", "-q", "doctor"}, want: []string{"doctor"}, quiet: true},
		// A required value that looks like a global flag is the value.
		{in: []string{"config", "set", "k", "--json"}, want: []string{"config", "set", "k", "--", "--json"}},
		{in: []string{"config", "set", "--project", "k", "--json"}, want: []string{"config", "set", "--project", "k", "--", "--json"}},
		{in: []string{"config", "set", "k", "--json", "--project"}, want: []string{"config", "set", "k", "--project", "--", "--json"}},
		{in: []string{"config", "set", "k", "v", "--json"}, want: []string{"config", "set", "k", "v"}, json: true},
		{in: []string{"accounts", "rename", "acc", "-q"}, want: []string{"accounts", "rename", "acc", "--", "-q"}},
		// Verbatim subcommands keep the value in place.
		{in: []string{"sessions", "note", "abc", "--json"}, want: []string{"sessions", "note", "abc", "--json"}},
		{in: []string{"sessions", "note", "abc", "use", "--json"}, want: []string{"sessions", "note", "abc", "use"}, json: true},
		// The value of a flag is never hoisted.
		{in: []string{"memory", "add", "--source", "--json", "text"}, want: []string{"memory", "add", "--source", "--json", "text"}},
		{in: []string{"run", "--model", "-q", "task"}, want: []string{"run", "--model", "-q", "task"}},
		{in: []string{"run", "--model=x", "-q", "task"}, want: []string{"run", "--model=x", "task"}, quiet: true},
		{in: []string{"-C", "--json", "doctor"}, want: []string{"-C", "--json", "doctor"}},
		{in: []string{"--agent", "claude", "--json", "run", "task"}, want: []string{"--agent", "claude", "run", "task"}, json: true},
		// Single-target subcommands still accept a trailing --json.
		{in: []string{"accounts", "remove", "acc", "--json"}, want: []string{"accounts", "remove", "acc"}, json: true},
		{in: []string{"accounts", "--json"}, want: []string{"accounts"}, json: true},
		// "--" ends hoisting.
		{in: []string{"run", "task", "--", "--json"}, want: []string{"run", "task", "--", "--json"}},
		// RO one-shot tasks use run's flags.
		{ro: true, in: []string{"fix", "it", "--json", "--dry-run"}, want: []string{"fix", "it", "--dry-run"}, json: true},
		{ro: true, in: []string{"fix", "--model", "--json"}, want: []string{"fix", "--model", "--json"}},
	}
	for _, tc := range cases {
		a := &App{ROMode: tc.ro}
		got := a.hoistGlobalFlags(append([]string{}, tc.in...))
		if !reflect.DeepEqual(got, tc.want) || a.jsonOut != tc.json || a.quiet != tc.quiet {
			t.Errorf("hoist(%q) = %q json=%v quiet=%v, want %q json=%v quiet=%v", tc.in, got, a.jsonOut, a.quiet, tc.want, tc.json, tc.quiet)
		}
	}
}

// A flag value that looks like a global flag reaches the command intact.
func TestHoistKeepsFlagValueEndToEnd(t *testing.T) {
	p := newProject(t, "success")
	r := p.rorch(t, "memory", "add", "--source", "--json", "keep the API stable")
	if r.code != ExitOK || !strings.HasPrefix(r.stdout, "added ") {
		t.Fatalf("memory add: %+v", r)
	}
	r = p.rorch(t, "--json", "memory", "list")
	if r.code != ExitOK || !strings.Contains(r.stdout, `"source": "--json"`) {
		t.Fatalf("memory list: %+v", r)
	}
}

var wordRE = regexp.MustCompile(`[A-Za-z0-9_.-]+`)

func scriptWords(s string) map[string]bool {
	m := map[string]bool{}
	for _, w := range wordRE.FindAllString(s, -1) {
		m[w] = true
	}
	return m
}

// TestCompletionScriptsInSync checks that all four completion scripts offer
// every registered command, subcommand, flag and known flag value.
func TestCompletionScriptsInSync(t *testing.T) {
	want := map[string]bool{"help": true}
	for _, c := range commands() {
		want[c.name] = true
		spec := commandSpecs[c.name]
		for _, w := range spec.args {
			want[w] = true
		}
		addFlags := func(flags []flagSpec) {
			for _, f := range flags {
				want[flagToken(f.name)] = true
				for _, v := range f.values {
					want[v] = true
				}
			}
		}
		addFlags(spec.flags)
		for _, s := range spec.subs {
			want[s.name] = true
			for _, w := range s.args {
				want[w] = true
			}
			addFlags(s.flags)
		}
	}
	for _, f := range globalFlagSpecs {
		want[flagToken(f.name)] = true
	}
	// Words the old hand-written scripts were missing.
	for _, w := range []string{"compete", "plan", "checkpoint", "rules", "sync-agy", "bypass", "ultra", "--browser", "restore", "transfer"} {
		if !want[w] {
			t.Fatalf("expected %q to be part of the command spec", w)
		}
	}
	for _, shell := range shellValues {
		script, ok := completionScript(shell)
		if !ok {
			t.Fatalf("no %s script", shell)
		}
		have := scriptWords(script)
		var missing []string
		for w := range want {
			if shell == "fish" {
				// fish names flags without dashes: complete -l json / -s q.
				w = strings.TrimLeft(w, "-")
			}
			if !have[w] {
				missing = append(missing, w)
			}
		}
		sort.Strings(missing)
		if len(missing) > 0 {
			t.Errorf("%s completion is missing %v", shell, missing)
		}
		if !strings.Contains(script, "RO") || !strings.Contains(script, "rorch") {
			t.Errorf("%s completion does not register both binaries", shell)
		}
	}
	if _, ok := completionScript("tcsh"); ok {
		t.Error("tcsh should be unsupported")
	}
}

// The bash script must be valid bash and complete real command lines.
func TestBashCompletionBehaviour(t *testing.T) {
	bash, err := exec.LookPath("bash")
	if err != nil {
		t.Skip("bash not installed")
	}
	script, _ := completionScript("bash")
	complete := func(words ...string) []string {
		t.Helper()
		// The script is inlined rather than sourced from a temp file: a
		// Windows path is not a valid bash path.
		var b strings.Builder
		b.WriteString(script + "\nCOMP_WORDS=(")
		for _, w := range words {
			b.WriteString(" '" + w + "'")
		}
		b.WriteString(" )\n")
		b.WriteString("COMP_CWORD=" + strconv.Itoa(len(words)-1) + "\n_rorch_complete\nprintf '%s\\n' \"${COMPREPLY[@]}\"\n")
		// Fed on stdin: Windows command-line quoting mangles a long
		// multi-line -c argument for MSYS bash.
		cmd := exec.Command(bash, "--norc", "--noprofile", "-s")
		cmd.Stdin = strings.NewReader(b.String())
		out, err := cmd.CombinedOutput()
		if err != nil {
			t.Fatalf("bash: %v\n%s", err, out)
		}
		return strings.Fields(string(out))
	}
	has := func(list []string, w string) bool {
		for _, x := range list {
			if x == w {
				return true
			}
		}
		return false
	}
	if got := complete("RO", "comp"); !has(got, "compete") || !has(got, "completion") {
		t.Errorf("RO comp<TAB> = %v", got)
	}
	if got := complete("RO", "accounts", "sy"); !has(got, "sync-agy") {
		t.Errorf("RO accounts sy<TAB> = %v", got)
	}
	if got := complete("RO", "--agent", "claude", "run", "--permission", ""); !has(got, "ultra") || !has(got, "bypass") {
		t.Errorf("RO run --permission <TAB> = %v", got)
	}
	if got := complete("RO", "checkpoint", ""); !has(got, "restore") {
		t.Errorf("RO checkpoint <TAB> = %v", got)
	}
	if got := complete("RO", "accounts", "add", ""); !has(got, "antigravity") {
		t.Errorf("RO accounts add <TAB> = %v", got)
	}
	if got := complete("RO", "sessions", "export", "--"); !has(got, "--output") {
		t.Errorf("RO sessions export --<TAB> = %v", got)
	}
}
