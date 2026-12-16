package quality

import (
	"os"
	"path"
	"path/filepath"
	"runtime"
	"sort"
	"strings"
)

// touches reports whether the change set can affect an ecosystem. A nil
// changed set means "everything" and always matches. Matching is by file
// extension or by base name (e.g. "pom.xml").
func touches(changed []string, exts []string, names []string) bool {
	if changed == nil {
		return true
	}
	for _, c := range changed {
		base := path.Base(c)
		for _, n := range names {
			if base == n {
				return true
			}
		}
		for _, e := range exts {
			if strings.HasSuffix(base, e) {
				return true
			}
		}
	}
	return false
}

// wrapperOrTool picks the project's build wrapper (gradlew, mvnw) when it is
// usable, otherwise the globally installed tool. The wrapper is returned as an
// absolute path because checks run with a different working directory than
// ROrchestrator itself, and exec.LookPath resolves relative paths against the
// latter. skip is non-empty when neither can run.
func wrapperOrTool(root, unixWrapper, winWrapper, tool string) (argv0, skip string) {
	wrapper := unixWrapper
	if runtime.GOOS == "windows" {
		wrapper = winWrapper
	}
	wrapperNote := ""
	if exists(root, wrapper) {
		p := filepath.Join(root, wrapper)
		if runtime.GOOS == "windows" || isExecutable(p) {
			return p, ""
		}
		wrapperNote = wrapper + " is not executable (run: chmod +x " + wrapper + ")"
	}
	if onPath(tool) {
		return tool, ""
	}
	if wrapperNote != "" {
		return tool, wrapperNote + " and " + tool + " not found on PATH"
	}
	return tool, tool + " not found on PATH and no " + wrapper + " wrapper in the project"
}

func isExecutable(p string) bool {
	fi, err := os.Stat(p)
	return err == nil && fi.Mode().IsRegular() && fi.Mode().Perm()&0o111 != 0
}

// jvmChecks detects Gradle (including Kotlin DSL) and Maven projects. Gradle
// wins when both are present so the build is not run twice.
func jvmChecks(root string, changed []string) []Check {
	gradle := exists(root, "build.gradle") || exists(root, "build.gradle.kts") ||
		exists(root, "settings.gradle") || exists(root, "settings.gradle.kts")
	maven := exists(root, "pom.xml")
	if !gradle && !maven {
		return nil
	}
	if !touches(changed,
		[]string{".java", ".kt", ".kts", ".scala", ".groovy", ".gradle", ".properties", ".xml"},
		[]string{"gradlew", "mvnw", "gradle.properties", "libs.versions.toml"}) {
		return nil
	}
	if gradle {
		bin, skip := wrapperOrTool(root, "gradlew", "gradlew.bat", "gradle")
		return []Check{
			{Kind: KindBuild, Name: "gradle assemble", Argv: []string{bin, "--console=plain", "assemble"}, SkipReason: skip},
			{Kind: KindTest, Name: "gradle test", Argv: []string{bin, "--console=plain", "test"}, SkipReason: skip},
		}
	}
	bin, skip := wrapperOrTool(root, "mvnw", "mvnw.cmd", "mvn")
	return []Check{
		{Kind: KindBuild, Name: "mvn test-compile", Argv: []string{bin, "-B", "test-compile"}, SkipReason: skip},
		{Kind: KindTest, Name: "mvn test", Argv: []string{bin, "-B", "test"}, SkipReason: skip},
	}
}

// dotnetTarget returns the solution or project file `dotnet` should operate
// on. It is passed explicitly because `dotnet build` fails with MSB1011 when a
// directory holds more than one solution or project file. Solutions are
// preferred over projects; ties resolve alphabetically so the choice is
// deterministic.
func dotnetTarget(root string) string {
	entries, err := os.ReadDir(root)
	if err != nil {
		return ""
	}
	var sln, proj []string
	for _, e := range entries {
		if e.IsDir() {
			continue
		}
		switch strings.ToLower(filepath.Ext(e.Name())) {
		case ".sln", ".slnx":
			sln = append(sln, e.Name())
		case ".csproj", ".fsproj", ".vbproj":
			proj = append(proj, e.Name())
		}
	}
	sort.Strings(sln)
	sort.Strings(proj)
	switch {
	case len(sln) > 0:
		return sln[0]
	case len(proj) > 0:
		return proj[0]
	}
	return ""
}

func dotnetChecks(root string, changed []string) []Check {
	target := dotnetTarget(root)
	if target == "" {
		return nil
	}
	if !touches(changed,
		[]string{".cs", ".fs", ".vb", ".csproj", ".fsproj", ".vbproj", ".sln", ".slnx", ".props", ".targets", ".razor", ".cshtml"},
		[]string{"global.json", "nuget.config", "NuGet.Config", ".editorconfig"}) {
		return nil
	}
	skip := skipIf(!onPath("dotnet"), "dotnet not found on PATH")
	return []Check{
		{Kind: KindBuild, Name: "dotnet build", Argv: []string{"dotnet", "build", "--nologo", "-v", "q", target}, SkipReason: skip},
		{Kind: KindLint, Name: "dotnet format", Argv: []string{"dotnet", "format", "--verify-no-changes", target}, SkipReason: skip},
		{Kind: KindTest, Name: "dotnet test", Argv: []string{"dotnet", "test", "--nologo", "-v", "q", target}, SkipReason: skip},
	}
}

// fileMentions reports whether a file under root contains substr.
func fileMentions(root, rel, substr string) bool {
	b, err := os.ReadFile(filepath.Join(root, rel))
	return err == nil && strings.Contains(string(b), substr)
}

func rubyChecks(root string, changed []string) []Check {
	if !exists(root, "Gemfile") {
		return nil
	}
	if !touches(changed,
		[]string{".rb", ".rake", ".gemspec", ".ru", ".erb"},
		[]string{"Gemfile", "Gemfile.lock", "Rakefile", ".rspec", ".rubocop.yml"}) {
		return nil
	}
	skip := skipIf(!onPath("bundle"), "bundle not found on PATH")
	var out []Check

	if exists(root, ".rubocop.yml") || fileMentions(root, "Gemfile", "rubocop") {
		argv := []string{"bundle", "exec", "rubocop"}
		var rb []string
		for _, c := range changed {
			if strings.HasSuffix(c, ".rb") || strings.HasSuffix(c, ".rake") {
				if _, err := os.Stat(filepath.Join(root, c)); err == nil { // skip deleted files
					rb = append(rb, fileArg(c))
				}
			}
		}
		// Only target files when every Ruby-relevant change is a plain source
		// file; a config change (.rubocop.yml, Gemfile) must lint everything.
		targeted := changed != nil && len(rb) > 0 && onlyRubySources(changed)
		if targeted {
			argv = append(argv, rb...)
		}
		out = append(out, Check{Kind: KindLint, Name: "rubocop", Argv: argv, Targeted: targeted, SkipReason: skip})
	}

	switch {
	case exists(root, "spec") && (exists(root, ".rspec") || fileMentions(root, "Gemfile", "rspec")):
		argv := []string{"bundle", "exec", "rspec"}
		specs, targeted := rspecTargets(root, changed)
		if targeted {
			argv = append(argv, specs...)
		}
		out = append(out, Check{Kind: KindTest, Name: "rspec", Argv: argv, Targeted: targeted, SkipReason: skip})
	case exists(root, "Rakefile") || exists(root, "test"):
		out = append(out, Check{Kind: KindTest, Name: "rake test", Argv: []string{"bundle", "exec", "rake", "test"}, SkipReason: skip})
	}
	return out
}

// rspecTargets returns the changed spec files to run on their own. Only a
// change set whose Ruby changes are all spec files is targeted: a changed
// implementation file, spec helper or config can break specs anywhere, and
// which ones is not known, so the whole suite runs. Deleted spec files are
// not passed.
func rspecTargets(root string, changed []string) (specs []string, targeted bool) {
	if changed == nil {
		return nil, false
	}
	for _, c := range changed {
		base := path.Base(c)
		switch {
		case strings.HasSuffix(base, "_spec.rb"):
			if _, err := os.Stat(filepath.Join(root, c)); err == nil {
				specs = append(specs, fileArg(c))
			}
		case touches([]string{c}, []string{".rb", ".rake", ".gemspec", ".ru", ".erb"},
			[]string{"Gemfile", "Gemfile.lock", "Rakefile", ".rspec"}):
			return nil, false
		}
	}
	return specs, len(specs) > 0
}

// onlyRubySources reports whether every Ruby-relevant change is a .rb/.rake
// file (as opposed to Gemfile, .rubocop.yml, ...), which is what makes
// per-file linting safe.
func onlyRubySources(changed []string) bool {
	for _, c := range changed {
		base := path.Base(c)
		switch {
		case strings.HasSuffix(base, ".rb"), strings.HasSuffix(base, ".rake"):
		case base == "Gemfile", base == "Gemfile.lock", base == "Rakefile", base == ".rubocop.yml", base == ".rspec", strings.HasSuffix(base, ".gemspec"):
			return false
		}
	}
	return true
}
