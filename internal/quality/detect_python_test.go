package quality

import (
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
