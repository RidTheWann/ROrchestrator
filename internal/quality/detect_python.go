package quality

import (
	"io/fs"
	"os"
	"path"
	"path/filepath"
	"strings"
)

// pythonChecks runs the project's Python tests: pytest when the project
// configures it or it is installed, otherwise the standard library's
// unittest. A project without test files gets no check (pytest would fail
// with "no tests collected").
func pythonChecks(root string, changed []string) []Check {
	configured := exists(root, "pytest.ini") || exists(root, "conftest.py") ||
		fileContains(root, "pyproject.toml", "[tool.pytest") || fileContains(root, "setup.cfg", "[tool:pytest]") ||
		fileContains(root, "tox.ini", "[pytest]")
	testDir, found := pythonTests(root)
	if !configured && !found {
		return nil
	}
	py := "python3"
	if !onPath(py) {
		py = "python"
	}
	skip := ""
	if !onPath(py) {
		skip = "python not found on PATH"
	}
	if configured || onPath("pytest") {
		var targets []string
		for _, c := range changed {
			if strings.HasSuffix(c, ".py") && (strings.HasPrefix(path.Base(c), "test_") || strings.HasSuffix(c, "_test.py")) {
				targets = append(targets, c)
			}
		}
		argv := append([]string{py, "-m", "pytest", "-q"}, targets...)
		return []Check{{Kind: KindTest, Name: "pytest", Argv: argv, Targeted: len(targets) > 0, SkipReason: skip}}
	}
	argv := []string{py, "-m", "unittest", "discover"}
	if testDir != "" && !exists(root, filepath.Join(testDir, "__init__.py")) {
		// Not a package: discovery from the project root would not enter it.
		argv = append(argv, "-s", testDir)
	}
	return []Check{{Kind: KindTest, Name: "unittest", Argv: argv, SkipReason: skip}}
}

// pythonTests reports whether the project has Python test files: test_*.py
// or *_test.py in the root, or any .py file under tests/ or test/ (which it
// returns).
func pythonTests(root string) (dir string, found bool) {
	entries, _ := os.ReadDir(root)
	for _, e := range entries {
		n := e.Name()
		if !e.IsDir() && strings.HasSuffix(n, ".py") && (strings.HasPrefix(n, "test_") || strings.HasSuffix(n, "_test.py")) {
			found = true
		}
	}
	for _, d := range []string{"tests", "test"} {
		if hasPyFile(filepath.Join(root, d), 3) {
			return d, true
		}
	}
	return "", found
}

// hasPyFile reports whether dir holds a .py file within depth levels.
func hasPyFile(dir string, depth int) bool {
	hit := false
	base := strings.Count(filepath.Clean(dir), string(filepath.Separator))
	_ = filepath.WalkDir(dir, func(p string, d fs.DirEntry, err error) error {
		if err != nil || hit {
			return filepath.SkipDir
		}
		if d.IsDir() {
			if strings.Count(filepath.Clean(p), string(filepath.Separator))-base >= depth {
				return filepath.SkipDir
			}
			return nil
		}
		if strings.HasSuffix(d.Name(), ".py") {
			hit = true
			return filepath.SkipAll
		}
		return nil
	})
	return hit
}

// fileContains reports whether the file rel in root contains s.
func fileContains(root, rel, s string) bool {
	b, err := os.ReadFile(filepath.Join(root, rel))
	return err == nil && strings.Contains(string(b), s)
}
