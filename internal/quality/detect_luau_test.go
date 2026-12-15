package quality

import (
	"strings"
	"testing"
)

func TestDetectLuauRequiresToolConfig(t *testing.T) {
	root := t.TempDir()
	write(t, root, "src/a.luau", "")
	if got := detect(root, nil); len(got) != 0 {
		t.Errorf("no selene/stylua config should detect nothing: %v", got)
	}
}

func TestDetectLuauTargetedAndWhole(t *testing.T) {
	emptyPath(t)
	root := t.TempDir()
	write(t, root, "selene.toml", "std = \"roblox\"\n")
	write(t, root, "stylua.toml", "")
	write(t, root, "src/a.luau", "")
	write(t, root, "src/b.lua", "")

	checks := detect(root, []string{"src/a.luau", "src/b.lua", "src/gone.luau", "README.md"})
	sel := find(t, checks, "selene")
	if got := strings.Join(sel.Argv, " "); got != "selene src/a.luau src/b.lua" || !sel.Targeted || sel.Kind != KindLint {
		t.Errorf("selene: %q %+v", got, sel)
	}
	if !strings.Contains(sel.SkipReason, "selene not found") {
		t.Errorf("skip reason: %q", sel.SkipReason)
	}
	sty := find(t, checks, "stylua --check")
	if got := strings.Join(sty.Argv, " "); got != "stylua --check src/a.luau src/b.lua" || sty.Kind != KindLint {
		t.Errorf("stylua: %q", got)
	}

	for _, changed := range [][]string{nil, {"src/a.luau", "selene.toml"}, {".styluaignore"}} {
		for _, c := range detect(root, changed) {
			if c.Argv[len(c.Argv)-1] != "." || c.Targeted {
				t.Errorf("changed=%v should lint everything: %v", changed, c.Argv)
			}
		}
	}
	if got := detect(root, []string{"README.md", "src/gone.luau"}); len(got) != 0 {
		t.Errorf("docs or deleted-only change triggered %v", got)
	}
}

func TestDetectLuauSingleTool(t *testing.T) {
	root := t.TempDir()
	write(t, root, ".stylua.toml", "")
	checks := detect(root, nil)
	if len(checks) != 1 || checks[0].Name != "stylua --check" {
		t.Errorf("%v", checks)
	}
	for _, c := range checks {
		if c.Kind == KindTest || c.Kind == KindBuild {
			t.Errorf("no build/test check may be inferred for Luau: %v", c)
		}
	}
}
