package cli

import (
	"bytes"
	"os"
	"strings"
	"testing"
)

func TestCommandFold(t *testing.T) {
	cases := []struct {
		args []string
		want string
	}{
		{[]string{"Doctor"}, "doctor"},
		{[]string{"DOCTOR", "--json"}, "doctor"},
		{[]string{"Repl"}, "repl"},
		{[]string{"Stats"}, "stats"},
		{[]string{"Help"}, "help"},
		{[]string{"doctor"}, ""},                 // exact names are dispatched normally
		{[]string{"Doctor", "the", "tests"}, ""}, // a sentence is a task
		{[]string{"Doctor the tests"}, ""},
		{[]string{"Halo"}, ""}, // not a command, no fuzzy matching
		{[]string{"Helo"}, ""},
		{nil, ""},
	}
	for _, c := range cases {
		if got := commandFold(c.args); got != c.want {
			t.Errorf("commandFold(%q) = %q, want %q", c.args, got, c.want)
		}
	}
}

// TestROModeMiscasedCommandIsNotATask checks that `RO Doctor` stops with a
// hint instead of sending "Doctor" to a provider as a coding task.
func TestROModeMiscasedCommandIsNotATask(t *testing.T) {
	t.Setenv("RORCH_CONFIG_DIR", t.TempDir())
	t.Setenv("RORCH_STATE_DIR", t.TempDir())
	t.Setenv("PATH", t.TempDir()) // no provider CLI could run even by mistake
	devnull, err := os.Open(os.DevNull)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = devnull.Close() }()
	var out, errb bytes.Buffer
	a := &App{Stdout: &out, Stderr: &errb, Stdin: devnull, ROMode: true}
	code := a.Run([]string{"-C", t.TempDir(), "Doctor"})
	if code != ExitUsage {
		t.Fatalf("code = %d, want %d; stderr: %s", code, ExitUsage, errb.String())
	}
	if !strings.Contains(errb.String(), "did you mean `RO doctor`?") {
		t.Fatalf("missing hint: %s", errb.String())
	}
}
