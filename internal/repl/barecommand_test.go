package repl

import "testing"

func TestBareSlashCommand(t *testing.T) {
	cases := map[string]string{
		"exit":        "/exit",
		"Exit":        "/exit",
		"QUIT":        "/quit",
		"Doctor":      "/doctor",
		"undo":        "/undo",
		"/doctor":     "",
		"exit now":    "", // a sentence is a task
		"fix the bug": "",
		"halo":        "",
		"refactor":    "",
		"":            "",
	}
	for in, want := range cases {
		if got := bareSlashCommand(in); got != want {
			t.Errorf("bareSlashCommand(%q) = %q, want %q", in, got, want)
		}
	}
}
