package quality

import (
	"os"
	"path"
	"path/filepath"
	"strings"
)

// luauConfigs are files whose change can alter lint or format results for
// every Lua/Luau file, so they force a whole-project run.
var luauConfigs = map[string]bool{
	"selene.toml": true, "stylua.toml": true, ".stylua.toml": true, ".styluaignore": true,
	"roblox.yml": true, ".luaurc": true,
}

// luauChecks detects Lua/Luau (Roblox) lint and format checks from their
// tool configs: selene (selene.toml) and StyLua (stylua.toml/.stylua.toml).
// A tool runs only when the project configures it, since selene needs a
// project-chosen standard library (e.g. std = "roblox") to lint Roblox code.
// No build or test check is inferred: Roblox tests need the engine runtime.
func luauChecks(root string, changed []string) []Check {
	selene := exists(root, "selene.toml")
	stylua := exists(root, "stylua.toml") || exists(root, ".stylua.toml")
	if !selene && !stylua {
		return nil
	}
	whole := changed == nil
	var files []string
	for _, c := range changed {
		base := path.Base(c)
		switch {
		case luauConfigs[base]:
			whole = true
		case strings.HasSuffix(base, ".lua") || strings.HasSuffix(base, ".luau"):
			if _, err := os.Stat(filepath.Join(root, c)); err == nil { // deleted files cannot be linted
				files = append(files, fileArg(c))
			}
		}
	}
	if !whole && len(files) == 0 {
		return nil
	}
	targets := files
	if whole {
		targets = []string{"."}
	}
	var out []Check
	if selene {
		out = append(out, Check{Kind: KindLint, Name: "selene", Argv: append([]string{"selene"}, targets...),
			Targeted: !whole, SkipReason: skipIf(!onPath("selene"), "selene not found on PATH")})
	}
	if stylua {
		out = append(out, Check{Kind: KindLint, Name: "stylua --check", Argv: append([]string{"stylua", "--check"}, targets...),
			Targeted: !whole, SkipReason: skipIf(!onPath("stylua"), "stylua not found on PATH")})
	}
	return out
}
