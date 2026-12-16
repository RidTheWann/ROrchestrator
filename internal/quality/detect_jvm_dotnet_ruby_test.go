package quality

import (
	"context"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/config"
)

func detect(root string, changed []string) []Check {
	return Detect(root, config.Default().Quality, changed)
}

func find(t *testing.T, checks []Check, name string) Check {
	t.Helper()
	for _, c := range checks {
		if c.Name == name {
			return c
		}
	}
	var names []string
	for _, c := range checks {
		names = append(names, c.Name)
	}
	t.Fatalf("check %q not found in %v", name, names)
	return Check{}
}

func emptyPath(t *testing.T) { t.Helper(); t.Setenv("PATH", t.TempDir()) }

func TestDetectGradleUsesAbsoluteWrapper(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("unix wrapper")
	}
	emptyPath(t)
	root := t.TempDir()
	write(t, root, "build.gradle.kts", "")
	write(t, root, "gradlew", "#!/bin/sh\n")
	os.Chmod(filepath.Join(root, "gradlew"), 0o755)
	checks := detect(root, nil)
	b := find(t, checks, "gradle assemble")
	if b.Kind != KindBuild || b.Argv[0] != filepath.Join(root, "gradlew") || b.SkipReason != "" {
		t.Errorf("%+v", b)
	}
	if tc := find(t, checks, "gradle test"); tc.Kind != KindTest {
		t.Errorf("%+v", tc)
	}
}

func TestDetectGradleWrapperNotExecutableOrMissing(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("unix permissions")
	}
	emptyPath(t)
	root := t.TempDir()
	write(t, root, "build.gradle", "")
	if sr := find(t, detect(root, nil), "gradle test").SkipReason; !strings.Contains(sr, "no gradlew wrapper") {
		t.Errorf("missing wrapper: %q", sr)
	}
	write(t, root, "gradlew", "#!/bin/sh\n") // 0644: not executable
	if sr := find(t, detect(root, nil), "gradle test").SkipReason; !strings.Contains(sr, "chmod +x") {
		t.Errorf("non-executable wrapper: %q", sr)
	}
}

func TestDetectGradleBeatsMavenAndMavenAlone(t *testing.T) {
	emptyPath(t)
	root := t.TempDir()
	write(t, root, "pom.xml", "<project/>")
	mvn := detect(root, nil)
	if c := find(t, mvn, "mvn test"); c.Argv[0] != "mvn" || c.Argv[1] != "-B" || c.SkipReason == "" {
		t.Errorf("%+v", c)
	}
	write(t, root, "build.gradle", "")
	for _, c := range detect(root, nil) {
		if strings.HasPrefix(c.Name, "mvn") {
			t.Errorf("maven should not run alongside gradle: %v", c.Name)
		}
	}
}

func TestDetectJVMRelevanceFilter(t *testing.T) {
	root := t.TempDir()
	write(t, root, "pom.xml", "<project/>")
	if got := detect(root, []string{"README.md", "docs/guide.md"}); len(got) != 0 {
		t.Errorf("docs-only change triggered %v", got)
	}
	if got := detect(root, []string{"src/main/java/A.java"}); len(got) == 0 {
		t.Error("java change should trigger checks")
	}
	if got := detect(root, []string{"pom.xml"}); len(got) == 0 {
		t.Error("pom change should trigger checks")
	}
}

func TestDetectDotnetPicksSolutionDeterministically(t *testing.T) {
	root := t.TempDir()
	write(t, root, "b.csproj", "")
	write(t, root, "a.csproj", "")
	if c := find(t, detect(root, nil), "dotnet build"); c.Argv[len(c.Argv)-1] != "a.csproj" {
		t.Errorf("%v", c.Argv)
	}
	write(t, root, "z.sln", "")
	write(t, root, "m.sln", "")
	checks := detect(root, nil)
	for _, n := range []string{"dotnet build", "dotnet format", "dotnet test"} {
		if c := find(t, checks, n); c.Argv[len(c.Argv)-1] != "m.sln" {
			t.Errorf("%s: %v", n, c.Argv)
		}
	}
	if find(t, checks, "dotnet format").Kind != KindLint {
		t.Error("format should be lint")
	}
}

func TestDetectDotnetNoProjectOrDocsOnly(t *testing.T) {
	root := t.TempDir()
	if len(detect(root, nil)) != 0 {
		t.Error("empty dir should detect nothing")
	}
	write(t, root, "app.fsproj", "")
	if len(detect(root, []string{"README.md"})) != 0 {
		t.Error("docs-only change should not trigger dotnet")
	}
	if len(detect(root, []string{"Program.fs"})) == 0 {
		t.Error("F# change should trigger dotnet")
	}
}

func TestDetectRubyRSpecTargeted(t *testing.T) {
	root := t.TempDir()
	write(t, root, "Gemfile", "gem 'rspec'\ngem 'rubocop'\n")
	write(t, root, "spec/a_spec.rb", "")
	write(t, root, "lib/a.rb", "")
	// Only spec files changed: run just those (not the deleted one).
	rs := find(t, detect(root, []string{"spec/a_spec.rb", "spec/gone_spec.rb"}), "rspec")
	if got := strings.Join(rs.Argv, " "); got != "bundle exec rspec spec/a_spec.rb" || !rs.Targeted {
		t.Errorf("%q targeted=%v", got, rs.Targeted)
	}
	// An implementation file changed too: its specs are unknown, so the
	// whole suite runs (running only spec/a_spec.rb would be a false pass).
	checks := detect(root, []string{"spec/a_spec.rb", "lib/a.rb", "spec/gone_spec.rb"})
	rs = find(t, checks, "rspec")
	if got := strings.Join(rs.Argv, " "); got != "bundle exec rspec" || rs.Targeted {
		t.Errorf("impl change: %q targeted=%v", got, rs.Targeted)
	}
	rc := find(t, checks, "rubocop")
	if got := strings.Join(rc.Argv, " "); got != "bundle exec rubocop spec/a_spec.rb lib/a.rb" || rc.Kind != KindLint {
		t.Errorf("%q", got)
	}
	full := detect(root, nil)
	if got := strings.Join(find(t, full, "rspec").Argv, " "); got != "bundle exec rspec" {
		t.Errorf("full run: %q", got)
	}
	if got := strings.Join(find(t, full, "rubocop").Argv, " "); got != "bundle exec rubocop" {
		t.Errorf("full run: %q", got)
	}
}

func TestDetectRubyConfigChangeLintsEverything(t *testing.T) {
	root := t.TempDir()
	write(t, root, "Gemfile", "")
	write(t, root, ".rubocop.yml", "")
	write(t, root, "lib/a.rb", "")
	c := find(t, detect(root, []string{"lib/a.rb", ".rubocop.yml"}), "rubocop")
	if strings.Join(c.Argv, " ") != "bundle exec rubocop" || c.Targeted {
		t.Errorf("%+v", c)
	}
}

func TestDetectRubyMinitestAndFilters(t *testing.T) {
	root := t.TempDir()
	write(t, root, "Gemfile", "gem 'minitest'\n")
	write(t, root, "Rakefile", "")
	write(t, root, "test/a_test.rb", "")
	checks := detect(root, nil)
	if got := strings.Join(find(t, checks, "rake test").Argv, " "); got != "bundle exec rake test" {
		t.Errorf("%q", got)
	}
	for _, c := range checks {
		if c.Name == "rubocop" {
			t.Error("rubocop must not be assumed when not configured")
		}
	}
	if len(detect(root, []string{"README.md"})) != 0 {
		t.Error("docs-only change should not trigger Ruby checks")
	}
	if len(detect(t.TempDir(), nil)) != 0 {
		t.Error("no Gemfile should detect nothing")
	}
}

func TestDetectOverrideStillWinsForNewEcosystems(t *testing.T) {
	root := t.TempDir()
	write(t, root, "pom.xml", "<project/>")
	q := config.Default().Quality
	q.Commands.Test = [][]string{{"make", "verify"}}
	var tests []string
	for _, c := range Detect(root, q, nil) {
		if c.Kind == KindTest {
			tests = append(tests, c.String())
		}
	}
	if len(tests) != 1 || tests[0] != "make verify" {
		t.Errorf("%v", tests)
	}
}

// The wrapper must actually execute through Run: exec.LookPath resolves
// relative paths against ROrchestrator's own working directory, not the
// project's, so detection has to hand Run an absolute path.
func TestRunExecutesProjectWrapper(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("unix wrapper script")
	}
	root := t.TempDir()
	write(t, root, "build.gradle", "")
	write(t, root, "gradlew", "#!/bin/sh\necho \"ran: $@\"\n")
	os.Chmod(filepath.Join(root, "gradlew"), 0o755)
	rep := Run(context.Background(), detect(root, nil), RunOptions{Dir: root})
	if rep.Ran != 2 || rep.Failed != 0 || rep.Skipped != 0 {
		t.Fatalf("%+v", rep)
	}
	if !strings.Contains(rep.Results[0].Filtered, "ran: --console=plain assemble") {
		t.Errorf("wrapper output: %q", rep.Results[0].Filtered)
	}
}
