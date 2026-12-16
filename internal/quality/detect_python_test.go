package quality

import (
	"path/filepath"
	"runtime"
	"strings"
	"testing"
)

func TestDetectPythonUnittestWithoutPytest(t *testing.T) {
	emptyPath(t)
	root := t.TempDir()
	write(t, root, "tests/test_build.py", "import unittest\n")
	c := find(t, detect(root, nil), "unittest")
	if got := strings.Join(c.Argv[1:], " "); got != "-m unittest discover -s tests" || c.Kind != KindTest {
		t.Fatalf("argv %q", got)
	}
	if !strings.Contains(c.SkipReason, "python not found") {
		t.Fatalf("skip %q", c.SkipReason)
	}
	// A package needs no start directory.
	write(t, root, "tests/__init__.py", "")
	if got := strings.Join(find(t, detect(root, nil), "unittest").Argv[1:], " "); got != "-m unittest discover" {
		t.Fatalf("package argv %q", got)
	}
}

func TestDetectPythonPytestWhenConfigured(t *testing.T) {
	emptyPath(t)
	root := t.TempDir()
	write(t, root, "pyproject.toml", "[tool.pytest.ini_options]\n")
	write(t, root, "tests/test_a.py", "")
	c := find(t, detect(root, []string{"tests/test_a.py"}), "pytest")
	if got := strings.Join(c.Argv[1:], " "); got != "-m pytest -q tests/test_a.py" || !c.Targeted {
		t.Fatalf("argv %q", got)
	}
}

func TestDetectPythonNoTestsNoCheck(t *testing.T) {
	emptyPath(t)
	root := t.TempDir()
	write(t, root, "pyproject.toml", "[project]\nname = \"x\"\n")
	write(t, root, "tests/fixtures/data.json", "{}")
	for _, c := range detect(root, nil) {
		if c.Name == "pytest" || c.Name == "unittest" {
			t.Fatalf("no test files but %v", c.Argv)
		}
	}
}

func TestDetectPytestTargeting(t *testing.T) {
	emptyPath(t)
	root := t.TempDir()
	write(t, root, "pytest.ini", "[pytest]\n")
	write(t, root, "app/calc.py", "")
	write(t, root, "tests/test_calc.py", "")
	write(t, root, "tests/test_other.py", "")
	write(t, root, "-weird_test.py", "")
	cases := []struct {
		name     string
		changed  []string
		want     string
		targeted bool
	}{
		{"tests only", []string{"tests/test_calc.py"}, "-m pytest -q tests/test_calc.py", true},
		// The implementation's own tests are unknown: run everything.
		{"impl and one test", []string{"app/calc.py", "tests/test_other.py"}, "-m pytest -q", false},
		{"conftest", []string{"conftest.py", "tests/test_calc.py"}, "-m pytest -q", false},
		{"deleted test skipped", []string{"tests/test_calc.py", "tests/test_gone.py"}, "-m pytest -q tests/test_calc.py", true},
		{"only deleted tests", []string{"tests/test_gone.py"}, "-m pytest -q", false},
		{"dash file name", []string{"-weird_test.py"}, "-m pytest -q ./-weird_test.py", true},
	}
	for _, tc := range cases {
		c := find(t, detect(root, tc.changed), "pytest")
		if got := strings.Join(c.Argv[1:], " "); got != tc.want || c.Targeted != tc.targeted {
			t.Errorf("%s: argv %q targeted=%v, want %q targeted=%v", tc.name, got, c.Targeted, tc.want, tc.targeted)
		}
	}
	for _, changed := range [][]string{{"main.go"}, {"README.md"}} {
		for _, c := range detect(root, changed) {
			if c.Name == "pytest" {
				t.Errorf("%v: pytest ran for a change without Python files", changed)
			}
		}
	}
}

func TestDetectPythonPrefersVenv(t *testing.T) {
	emptyPath(t)
	root := t.TempDir()
	write(t, root, "tests/test_a.py", "")
	bin, exe := "bin", ""
	if runtime.GOOS == "windows" {
		bin, exe = "Scripts", ".exe"
	}
	write(t, root, filepath.Join(".venv", bin, "python"+exe), "")
	write(t, root, filepath.Join(".venv", bin, "pytest"+exe), "")
	c := find(t, detect(root, nil), "pytest")
	want, _ := filepath.Abs(filepath.Join(root, ".venv", bin, "python"+exe))
	if c.Argv[0] != want || c.SkipReason != "" {
		t.Fatalf("argv %q skip %q, want interpreter %q", c.Argv, c.SkipReason, want)
	}
}
