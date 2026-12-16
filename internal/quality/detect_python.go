package quality

import (
	"io/fs"
	"os"
	"path"
	"path/filepath"
	"runtime"
	"strings"
)

// pythonConfigs are files whose change can affect every Python test, so
// they force a whole-suite run (and count as Python changes).
var pythonConfigs = []string{
	"pyproject.toml", "setup.cfg", "setup.py", "tox.ini", "pytest.ini", "conftest.py",
	"requirements.txt", "requirements-dev.txt", "Pipfile", "Pipfile.lock", "poetry.lock", "uv.lock", ".python-version",
}

// pythonChecks runs the project's Python tests: pytest when the project
// configures it or it is installed, otherwise the standard library's
// unittest. A project without test files gets no check (pytest would fail
// with "no tests collected"), and neither does a change set without Python
// files. The project's virtual environment (.venv or venv) is preferred
// over the interpreter on PATH.
func pythonChecks(root string, changed []string) []Check {
	configured := exists(root, "pytest.ini") || exists(root, "conftest.py") ||
		fileContains(root, "pyproject.toml", "[tool.pytest") || fileContains(root, "setup.cfg", "[tool:pytest]") ||
		fileContains(root, "tox.ini", "[pytest]")
	testDir, found := pythonTests(root)
	if !configured && !found {
		return nil
	}
	if !touches(changed, []string{".py", ".pyi"}, pythonConfigs) {
		return nil
	}
	py, venvPytest := venvPython(root)
	skip := ""
	if py == "" {
		py = "python3"
		if !onPath(py) {
			py = "python"
		}
		if !onPath(py) {
			skip = "python not found on PATH"
		}
	}
	if configured || venvPytest || onPath("pytest") {
		targets, targeted := pytestTargets(root, changed)
		argv := []string{py, "-m", "pytest", "-q"}
		if targeted {
			argv = append(argv, targets...)
		}
		return []Check{{Kind: KindTest, Name: "pytest", Argv: argv, Targeted: targeted, SkipReason: skip}}
	}
	argv := []string{py, "-m", "unittest", "discover"}
	if testDir != "" && !exists(root, filepath.Join(testDir, "__init__.py")) {
		// Not a package: discovery from the project root would not enter it.
		argv = append(argv, "-s", testDir)
	}
	return []Check{{Kind: KindTest, Name: "unittest", Argv: argv, SkipReason: skip}}
}

// pytestTargets returns the changed test files to run on their own. Only a
// change set whose Python changes are all test files is targeted: a changed
// implementation file (or conftest.py, or a config file) can break tests
// anywhere, and which ones is not known, so the whole suite runs. Deleted
// test files are not passed (pytest would fail on the missing path).
func pytestTargets(root string, changed []string) (targets []string, targeted bool) {
	if changed == nil {
		return nil, false
	}
	for _, c := range changed {
		base := path.Base(c)
		for _, n := range pythonConfigs {
			if base == n {
				return nil, false
			}
		}
		if !strings.HasSuffix(base, ".py") && !strings.HasSuffix(base, ".pyi") {
			continue
		}
		if !strings.HasSuffix(base, ".py") || !(strings.HasPrefix(base, "test_") || strings.HasSuffix(base, "_test.py")) {
			return nil, false // implementation file: mapping to tests unknown
		}
		if _, err := os.Stat(filepath.Join(root, c)); err == nil {
			targets = append(targets, fileArg(c))
		}
	}
	return targets, len(targets) > 0
}

// venvPython returns the absolute path of the interpreter in the project's
// virtual environment (.venv or venv), or "" when there is none, and
// whether pytest is installed in it. The path is absolute because checks run
// in the project directory, not ROrchestrator's working directory.
func venvPython(root string) (py string, hasPytest bool) {
	bin, exe := "bin", ""
	if runtime.GOOS == "windows" {
		bin, exe = "Scripts", ".exe"
	}
	for _, env := range []string{".venv", "venv"} {
		p := filepath.Join(root, env, bin, "python"+exe)
		if fi, err := os.Stat(p); err == nil && !fi.IsDir() {
			abs, err := filepath.Abs(p)
			if err != nil {
				abs = p
			}
			return abs, exists(root, filepath.Join(env, bin, "pytest"+exe))
		}
	}
	return "", false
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
