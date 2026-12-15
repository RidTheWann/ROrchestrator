package security

import (
	"strings"
	"testing"
)

func TestCommandPolicyBlocksBypasses(t *testing.T) {
	var p CommandPolicy
	for _, argv := range [][]string{
		{"env", "rm", "-rf", "/"},
		{"env", "FOO=1", "rm", "-rf", "/"},
		{"/usr/bin/env", "-i", "curl", "http://x"},
		{"xargs", "rm"},
		{"xargs", "-0", "-n", "1", "rm", "-f"},
		{"nohup", "wget", "http://x"},
		{"timeout", "5", "rm", "-rf", "x"},
		{"nice", "-n", "10", "sh", "-c", "x"},
		{"find", ".", "-delete"},
		{"find", ".", "-name", "*.tmp", "-exec", "rm", "{}", ";"},
		{"rm.exe", "-rf", "x"},
		{"CURL.EXE", "http://x"},
		{`C:\Windows\System32\curl.exe`, "http://x"},
		{"git.exe", "push"},
		{"git", "-c", "alias.t=!rm -rf ~", "t"},
		{"git", "-c", "core.fsmonitor=touch x", "status"},
		{"git", "--config-env=core.pager=X", "log"},
		{"npm", "--tag", "beta", "publish"},
		{"npm", "--registry", "http://r", "publish"},
		{"kubectl", "-n", "prod", "delete", "pod", "x"},
		{"docker", "--context", "prod", "push", "img"},
		{"pwsh.exe", "-c", "x"},
		{"bash.exe", "-c", "x"},
	} {
		if err := p.Check(argv); err == nil {
			t.Errorf("allowed: %q", strings.Join(argv, " "))
		}
	}
}

// Verification commands ROrchestrator detects or users commonly configure
// must keep running.
func TestCommandPolicyAllowsVerificationCommands(t *testing.T) {
	var p CommandPolicy
	for _, argv := range [][]string{
		{"go", "build", "./..."},
		{"go", "test", "-run", "TestCleanup", "./internal/install"},
		{"go", "vet", "./..."},
		{"gofmt", "-l", "a.go"},
		{"npm", "run", "test"},
		{"pnpm", "run", "lint"},
		{"cargo", "test", "--quiet"},
		{"python3", "-m", "pytest", "-q"},
		{"/abs/path/gradlew", "--console=plain", "assemble"},
		{"mvn", "-B", "test"},
		{"dotnet", "format", "--verify-no-changes", "App.sln"},
		{"bundle", "exec", "rspec", "spec/a_spec.rb"},
		{"selene", "src"},
		{"stylua", "--check", "src/a.luau"},
		{"make", "test"},
		{"git", "diff", "--check"},
		{"env"},
		{"go.exe", "test", "./..."},
	} {
		if err := p.Check(argv); err != nil {
			t.Errorf("blocked %q: %v", strings.Join(argv, " "), err)
		}
	}
}
