// Package providertest provides fake `claude` and `agy` executables for tests.
//
// A test binary becomes a fake CLI when it is invoked through a symlink named
// "claude" or "agy" (see Install). Behaviour is selected with environment
// variables so tests never need a real subscription or consume quota:
//
//	FAKE_SCENARIO  success (default) | error_result | auth_fail | garbage | slow | logged_out | edit | fail_then_fix
//	FAKE_RECORD    file that receives argv and stdin (JSON lines) for assertions
//	FAKE_WRITE     relative path the fake "edits" in scenario edit/fail_then_fix
//	FAKE_RATE_LIMIT  when set, claude emits a rate_limit_event (utilization 0.42)
//	FAKE_CLAUDE_CRASH when set, a claude task run prints a Bun runtime crash
//	                 report to stderr and exits 134 without a result
//	FAKE_AGY_USAGE   JSON printed by `agy usage --json` (default: a fixture)
//	FAKE_AGY_VERSION version printed by `agy --version` (default 1.5.9)
//	FAKE_AGY_MODELS  output of `agy models` (default: AgyModelsFixture)
//	FAKE_SCENARIO for agy also accepts usage_api_key, usage_slow,
//	               usage_unknown_command, models_fail, unverifiable_auth,
//	               mcp_add_fail
//	FAKE_AGY_STATE   JSON file holding agy's MCP servers and plugins for
//	                 `agy mcp list|add` and `agy plugin list|import`
//
// With CLAUDE_CONFIG_DIR set, the fake claude behaves like a real profile:
// `auth login` marks the directory signed in, and `auth status` reports
// configDirectory and authMethod "claude.ai" only for signed-in profiles.
package providertest

import (
	"encoding/json"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"runtime"
	"sort"
	"strings"
	"testing"
	"time"
)

// ClaudeHelp mirrors the relevant parts of `claude --help` (v2.1.x).
const ClaudeHelp = `Usage: claude [options] [command] [prompt]
Options:
  --allowedTools, --allowed-tools <tools...>  Comma or space-separated list of tool names to allow
  --chrome                 Turn on Claude in Chrome
  --disallowedTools, --disallowed-tools <tools...>
  --mcp-config <configs...>  Load MCP servers from JSON files or strings (space-separated)
  --input-format <format>  Input format (only works with --print): "text" (default), or "stream-json"
  --model <model>          Model for the current session.
  --effort <level>         Effort level for the current session
                           (low, medium, high, xhigh, max)
  --output-format <format> Output format (only works with --print): "text" (default), "json" (single result), or "stream-json" (realtime streaming)
  --permission-mode <mode> Permission mode to use for the session (choices: "acceptEdits", "auto", "bypassPermissions", "manual", "dontAsk", "plan")
  --permission-prompts <target>
  --plugin-dir <path>      Load a plugin from a directory or .zip for this session only (repeatable: --plugin-dir A --plugin-dir B.zip) (default: [])
  -p, --print              Print response and exit (useful for pipes).
  -r, --resume [value]     Resume a conversation by session ID
  --verbose                Override verbose mode setting from config
Commands:
  auth                     Manage authentication
`

// BunCrashReport is the shape of the stderr a Bun-based CLI prints when its
// runtime panics (as reported by a real Claude Code crash).
const BunCrashReport = `malloc: pointer is not the start of an allocated block: 0x76ec4d4b39
============================================================
Bun v1.5.0 (c7e9f9674) Linux arm64
panic: malloc: pointer is not the start of an allocated block
oh no: Bun has crashed. This indicates a bug in Bun, not your code.

 https://bun.report/1.5.0/La1c7e9f96kgggkwBugogCmgs30I
`

// AgyHelp mirrors the documented `agy` flags.
const AgyHelp = `Usage: agy [flags]
  -p, --print, --prompt <prompt>   Run headless
  --output-format <text|json|stream-json>
  --input-format <text|stream-json>
  --model <slug>
  --effort <low|medium|high|xhigh|max>
  --mode <accept-edits|auto|plan>
  --conversation <id>
  -c, --continue
  --dangerously-skip-permissions
  --print-timeout <duration>
Commands: login, logout, models, conversations, update, help
`

// AgyUsageFixture is a representative `agy usage --json` document used in
// tests. Its shape exercises the parser's recognized field names; it is test
// data, never shown to users as real quota.
const AgyUsageFixture = `{"quotas":[{"modelGroup":"Gemini Pro","models":["gemini-3-pro","gemini-3-pro-high"],"remainingFraction":0.25,"resetTime":"2030-01-01T05:00:00Z"},{"modelGroup":"Gemini Flash","models":["gemini-3-flash"],"remainingFraction":0.9,"resetTime":"2030-01-01T05:00:00Z"}]}`

// AgyModelsFixture is representative `agy models` output for tests. The
// identifiers are test data, never presented as a real model list.
const AgyModelsFixture = `Available models:
  gemini-3-pro        Gemini 3 Pro (default)
  gemini-3-flash      Gemini 3 Flash
  claude-sonnet-4-5   Claude Sonnet 4.5
`

// helpText returns help, without its --effort lines when env is set.
func helpText(help, env string) string {
	if os.Getenv(env) == "" {
		return help
	}
	var out []string
	skip := false
	for _, l := range strings.Split(help, "\n") {
		if strings.Contains(l, "--effort") {
			skip = true
			continue
		}
		if skip && strings.HasPrefix(strings.TrimSpace(l), "(") {
			continue
		}
		skip = false
		out = append(out, l)
	}
	return strings.Join(out, "\n")
}

// Run executes the fake CLI if the current process was invoked as one. It
// returns false when the process is a normal test binary invocation.
func Run() bool {
	switch filepath.Base(os.Args[0]) {
	case "claude", "claude.exe":
		os.Exit(fakeClaude(os.Args[1:]))
	case "agy", "agy.exe":
		os.Exit(fakeAgy(os.Args[1:]))
	}
	return false
}

// Install creates symlinks named claude and agy pointing at the running test
// binary inside a temp dir and returns their absolute paths.
func Install(t testing.TB) (claudePath, agyPath string) {
	t.Helper()
	if runtime.GOOS == "windows" {
		t.Skip("fake CLI symlinks are not supported on Windows")
	}
	dir := t.TempDir()
	self, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	claudePath = filepath.Join(dir, "claude")
	agyPath = filepath.Join(dir, "agy")
	for _, p := range []string{claudePath, agyPath} {
		if err := os.Symlink(self, p); err != nil {
			t.Fatal(err)
		}
	}
	return claudePath, agyPath
}

// Record is one recorded invocation.
type Record struct {
	Args  []string `json:"args"`
	Stdin string   `json:"stdin"`
	Dir   string   `json:"dir"`
	// ConfigDir is the CLAUDE_CONFIG_DIR the process received.
	ConfigDir string `json:"config_dir,omitempty"`
	// CredentialEnv lists credential variable names present (never values).
	CredentialEnv []string `json:"credential_env,omitempty"`
}

// ReadRecords loads recorded invocations.
func ReadRecords(t testing.TB, path string) []Record {
	t.Helper()
	b, err := os.ReadFile(path)
	if os.IsNotExist(err) {
		return nil // the fake was never invoked
	}
	if err != nil {
		t.Fatalf("read records: %v", err)
	}
	var out []Record
	for _, l := range strings.Split(strings.TrimSpace(string(b)), "\n") {
		if l == "" {
			continue
		}
		var r Record
		if err := json.Unmarshal([]byte(l), &r); err != nil {
			t.Fatal(err)
		}
		out = append(out, r)
	}
	return out
}

func record(args []string, stdin string) {
	p := os.Getenv("FAKE_RECORD")
	if p == "" {
		return
	}
	wd, _ := os.Getwd()
	rec := Record{Args: args, Stdin: stdin, Dir: wd, ConfigDir: os.Getenv("CLAUDE_CONFIG_DIR")}
	for _, k := range []string{"ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "CLAUDE_CODE_OAUTH_TOKEN", "ANTHROPIC_PROFILE"} {
		if _, ok := os.LookupEnv(k); ok {
			rec.CredentialEnv = append(rec.CredentialEnv, k)
		}
	}
	b, _ := json.Marshal(rec)
	f, err := os.OpenFile(p, os.O_APPEND|os.O_CREATE|os.O_WRONLY, 0o600)
	if err != nil {
		return
	}
	defer f.Close()
	f.Write(append(b, '\n'))
}

func has(args []string, s string) bool {
	for _, a := range args {
		if a == s {
			return true
		}
	}
	return false
}

func argAfter(args []string, flag string) string {
	for i, a := range args {
		if a == flag && i+1 < len(args) {
			return args[i+1]
		}
	}
	return ""
}

func emit(v any) {
	b, _ := json.Marshal(v)
	fmt.Println(string(b))
}

// counterNext increments a per-record-file counter to let scenarios behave
// differently across successive invocations.
func counterNext() int {
	p := os.Getenv("FAKE_RECORD")
	if p == "" {
		return 1
	}
	p += ".count"
	n := 0
	if b, err := os.ReadFile(p); err == nil {
		fmt.Sscanf(string(b), "%d", &n)
	}
	n++
	os.WriteFile(p, []byte(fmt.Sprint(n)), 0o600)
	return n
}

// writeEdit writes content to FAKE_WRITE, rewriting the leading
// "package main" clause to match the target directory so edits compile.
func writeEdit(content string) {
	if w := os.Getenv("FAKE_WRITE"); w != "" {
		if dir := filepath.Base(filepath.Dir(w)); dir != "." && strings.HasPrefix(content, "package main") {
			content = "package " + dir + strings.TrimPrefix(content, "package main")
		}
		os.MkdirAll(filepath.Dir(w), 0o755)
		os.WriteFile(w, []byte(content), 0o644)
	}
}

func fakeClaude(args []string) int {
	scenario := os.Getenv("FAKE_SCENARIO")
	switch {
	case has(args, "--version"):
		fmt.Println("2.1.346 (Claude Code)")
		return 0
	case has(args, "--help"):
		fmt.Print(helpText(ClaudeHelp, "FAKE_CLAUDE_NO_EFFORT"))
		return 0
	case len(args) >= 2 && args[0] == "auth" && args[1] == "login":
		record(args, "")
		if d := os.Getenv("CLAUDE_CONFIG_DIR"); d != "" {
			os.WriteFile(filepath.Join(d, ".fake-login"), []byte("ok"), 0o600)
		}
		fmt.Println("Login successful.")
		return 0
	case len(args) >= 2 && args[0] == "auth" && args[1] == "status" && os.Getenv("CLAUDE_CONFIG_DIR") != "":
		d := os.Getenv("CLAUDE_CONFIG_DIR")
		if _, err := os.Stat(filepath.Join(d, ".fake-login")); err != nil || scenario == "logged_out" {
			emit(map[string]any{"loggedIn": false, "authMethod": "none", "configDirectory": d})
			return 1
		}
		emit(map[string]any{"loggedIn": true, "authMethod": "claude.ai", "apiProvider": "firstParty", "configDirectory": d, "loginExpiresAt": nil, "email": "secret@example.com"})
		return 0
	case len(args) >= 2 && args[0] == "auth" && args[1] == "status":
		if scenario == "logged_out" {
			emit(map[string]any{"loggedIn": false, "authMethod": "none"})
			return 1
		}
		emit(map[string]any{"loggedIn": true, "authMethod": "oauth_token", "apiProvider": "firstParty", "email": "secret@example.com"})
		return 0
	}
	stdin, _ := io.ReadAll(os.Stdin)
	record(args, string(stdin))
	if os.Getenv("FAKE_CLAUDE_CRASH") != "" {
		fmt.Fprint(os.Stderr, BunCrashReport)
		return 134
	}
	sid := argAfter(args, "--resume")
	if sid != "" && os.Getenv("FAKE_RESUME_MISSING") != "" {
		// The native CLI no longer has the conversation being resumed.
		fmt.Fprintln(os.Stderr, "No conversation found with session ID: "+sid)
		return 1
	}
	if sid == "" {
		sid = "11111111-2222-3333-4444-555555555555"
	}
	switch scenario {
	case "auth_fail":
		fmt.Fprintln(os.Stderr, "Invalid API key · Please run /login")
		return 1
	case "garbage":
		fmt.Println("not json at all")
		return 0
	case "slow":
		time.Sleep(30 * time.Second)
		return 0
	}
	if d, err := time.ParseDuration(os.Getenv("FAKE_DELAY")); err == nil {
		time.Sleep(d)
	}
	emit(map[string]any{"type": "system", "subtype": "init", "session_id": sid, "model": "claude-test"})
	emit(map[string]any{"type": "stream_event", "session_id": sid, "event": map[string]any{"type": "message_start"}})
	if os.Getenv("FAKE_RATE_LIMIT") != "" {
		emit(map[string]any{"type": "rate_limit_event", "session_id": sid, "uuid": "u1", "rate_limit_info": map[string]any{
			"status": "allowed", "rateLimitType": "five_hour", "utilization": 0.42, "resetsAt": 1893456000}})
	}
	emit(map[string]any{"type": "assistant", "session_id": sid, "message": map[string]any{
		"content": []any{
			map[string]any{"type": "text", "text": "Working on it." + os.Getenv("FAKE_TEXT")},
			map[string]any{"type": "tool_use", "name": "Edit", "input": map[string]any{"file_path": "main.go"}},
		},
		"usage": map[string]any{"input_tokens": 10, "output_tokens": 5},
	}})
	emit(map[string]any{"type": "user", "session_id": sid, "message": map[string]any{
		"content": []any{map[string]any{"type": "tool_result", "tool_use_id": "t1", "is_error": false}}}})
	n := counterNext()
	switch scenario {
	case "edit":
		writeEdit("package main\n\nfunc Added() int { return 1 }\n")
	case "fail_then_fix":
		if n == 1 {
			writeEdit("package main\n\nfunc Broken() int { return \"x\" }\n")
		} else {
			writeEdit("package main\n\nfunc Fixed() int { return 1 }\n")
		}
	}
	isErr := scenario == "error_result"
	res := map[string]any{
		"type": "result", "subtype": "success", "is_error": isErr, "result": "Done: task complete.",
		"session_id": sid, "num_turns": 2, "duration_ms": 1234, "total_cost_usd": 0.0123,
		"usage":              map[string]any{"input_tokens": 100, "output_tokens": 50, "cache_read_input_tokens": 1000, "cache_creation_input_tokens": 200},
		"permission_denials": []any{},
	}
	if isErr {
		res["subtype"] = "error_during_execution"
		res["result"] = "API Error: 529 overloaded"
	}
	emit(res)
	return 0
}

func fakeAgy(args []string) int {
	scenario := os.Getenv("FAKE_SCENARIO")
	switch {
	case has(args, "--version"):
		v := os.Getenv("FAKE_AGY_VERSION")
		if v == "" {
			v = "1.5.9"
		}
		fmt.Println("agy " + v)
		return 0
	case len(args) >= 1 && args[0] == "usage":
		record(args, "")
		switch scenario {
		case "usage_api_key":
			fmt.Fprintln(os.Stderr, "Error: usage is not available when authenticated with a Gemini API key")
			return 1
		case "usage_slow":
			time.Sleep(10 * time.Second)
		case "usage_unknown_command":
			fmt.Fprintln(os.Stderr, "Error: unknown command \"usage\"")
			return 1
		}
		if u := os.Getenv("FAKE_AGY_USAGE"); u != "" {
			fmt.Println(u)
			return 0
		}
		fmt.Println(AgyUsageFixture)
		return 0
	case len(args) >= 1 && args[0] == "logout":
		record(args, "")
		return 0
	case len(args) >= 2 && (args[0] == "mcp" || args[0] == "plugin"):
		record(args, "")
		return fakeAgyConfig(args, scenario)
	case len(args) >= 1 && args[0] == "models":
		record(args, "")
		if scenario == "models_fail" {
			fmt.Fprintln(os.Stderr, "Error: could not load models")
			return 1
		}
		if m := os.Getenv("FAKE_AGY_MODELS"); m != "" {
			fmt.Println(m)
			return 0
		}
		fmt.Print(AgyModelsFixture)
		return 0
	case has(args, "--help"):
		fmt.Print(helpText(AgyHelp, "FAKE_AGY_NO_EFFORT"))
		return 0
	case len(args) >= 2 && args[0] == "login" && args[1] == "--status":
		switch scenario {
		case "logged_out":
			return 1
		case "unverifiable_auth":
			fmt.Fprintln(os.Stderr, "internal error")
			return 7
		}
		return 0
	case len(args) >= 1 && args[0] == "login":
		// Interactive sign-in: ROrchestrator must never start it.
		record(args, "")
		return 0
	}
	stdin, _ := io.ReadAll(os.Stdin)
	record(args, string(stdin))
	cid := argAfter(args, "--conversation")
	if cid == "" {
		cid = "055a398f-db14-4c5f-abbb-1bf03f8120a7"
	}
	switch scenario {
	case "auth_fail":
		fmt.Fprintln(os.Stderr, "Error: authentication required")
		return 1
	case "garbage":
		fmt.Println("{{{")
		return 0
	case "slow":
		time.Sleep(30 * time.Second)
		return 0
	case "denied":
		// A headless run in accept-edits mode: the only command the agent
		// needed was auto-denied, so it ends without output.
		emit(map[string]any{"event": "init", "conversation_id": cid, "init": map[string]any{"cwd": ".", "tools": []string{"run_command"}, "permission_mode": "accept-edits"}})
		fmt.Fprintln(os.Stderr, `jetski: no output produced — a tool required the "command" permission that headless mode cannot prompt for, so it was auto-denied. `+
			`Add an allow-rule under permissions.allow in settings.json (e.g. command(Get-ChildItem)) or run with --dangerously-skip-permissions.`)
		emit(map[string]any{"event": "result", "result": map[string]any{"conversation_id": cid, "status": "SUCCESS", "response": "", "duration_seconds": 1.0, "num_turns": 1,
			"usage": map[string]any{"input_tokens": 10450, "output_tokens": 167}}})
		return 0
	}
	emit(map[string]any{"event": "init", "conversation_id": cid, "init": map[string]any{"cwd": ".", "tools": []string{"run_command"}, "permission_mode": "request-review"}})
	emit(map[string]any{"event": "step_update", "step_update": map[string]any{"conversation_id": cid, "step_index": 0, "state": "DONE", "step_type": "user_input"}})
	emit(map[string]any{"event": "step_update", "step_update": map[string]any{"conversation_id": cid, "step_index": 1, "state": "ACTIVE", "step_type": "tool", "tool_name": "view_file", "tool_info": map[string]any{"name": "view_file", "parameters": map[string]any{"path": "main.go"}}}})
	emit(map[string]any{"event": "step_update", "step_update": map[string]any{"conversation_id": cid, "step_index": 1, "state": "DONE", "step_type": "tool", "tool_name": "view_file"}})
	emit(map[string]any{"event": "step_update", "step_update": map[string]any{"conversation_id": cid, "step_index": 2, "state": "ACTIVE", "step_type": "agent_response", "text_delta": "Reviewed "}})
	emit(map[string]any{"event": "step_update", "step_update": map[string]any{"conversation_id": cid, "step_index": 2, "state": "DONE", "step_type": "agent_response", "text_delta": "the code.\n"}})
	if scenario == "edit" && argAfter(args, "--mode") != "plan" {
		writeEdit("package main\n\nfunc AgyAdded() int { return 2 }\n")
	}
	fmt.Fprintln(os.Stderr, "Notice: permission denied for tool run_command (requires approval)")
	status, resp, errMsg := "SUCCESS", "Reviewed the code.\n", ""
	if r := os.Getenv("FAKE_AGY_RESPONSE"); r != "" {
		resp = r
	}
	if scenario == "error_result" {
		status, resp, errMsg = "ERROR", "", "invalid model selection"
	}
	r := map[string]any{"conversation_id": cid, "status": status, "response": resp, "duration_seconds": 7.16, "num_turns": 1,
		"usage": map[string]any{"input_tokens": 10415, "output_tokens": 657, "thinking_tokens": 616, "cache_read_tokens": 8113, "total_tokens": 11072}}
	if errMsg != "" {
		r["error"] = errMsg
	}
	emit(map[string]any{"event": "result", "result": r})
	if scenario == "error_result" {
		return 1
	}
	return 0
}

// AgyState is the fake agy's configuration (FAKE_AGY_STATE).
type AgyState struct {
	MCP     map[string][]string `json:"mcp"`     // name -> agy mcp add arguments after the name's flags
	Plugins []string            `json:"plugins"` // installed plugin names
	Imports []string            `json:"imports"` // agy plugin import sources, in order
}

// ReadAgyState reads the fake agy's configuration.
func ReadAgyState(t testing.TB, path string) AgyState {
	t.Helper()
	var st AgyState
	if b, err := os.ReadFile(path); err == nil {
		if err := json.Unmarshal(b, &st); err != nil {
			t.Fatal(err)
		}
	}
	return st
}

func fakeAgyConfig(args []string, scenario string) int {
	path := os.Getenv("FAKE_AGY_STATE")
	var st AgyState
	if b, err := os.ReadFile(path); err == nil {
		_ = json.Unmarshal(b, &st)
	}
	save := func() int {
		b, _ := json.Marshal(st)
		if err := os.WriteFile(path, b, 0o600); err != nil {
			fmt.Fprintln(os.Stderr, err)
			return 1
		}
		return 0
	}
	switch args[0] + " " + args[1] {
	case "mcp list":
		fmt.Println("NAME           TYPE   STATUS   COMMAND/URL")
		names := make([]string, 0, len(st.MCP))
		for n := range st.MCP {
			names = append(names, n)
		}
		sort.Strings(names)
		for _, n := range names {
			fmt.Printf("%-14s stdio  enabled  %s\n", n, strings.Join(st.MCP[n], " "))
		}
		return 0
	case "mcp add":
		if scenario == "mcp_add_fail" {
			fmt.Fprintln(os.Stderr, "Error: could not save MCP configuration")
			return 1
		}
		rest := args[2:]
		for len(rest) > 0 && strings.HasPrefix(rest[0], "-") && rest[0] != "--" {
			if len(rest) < 2 {
				fmt.Fprintln(os.Stderr, "Error: flag needs a value")
				return 2
			}
			rest = rest[2:]
		}
		if len(rest) < 2 {
			fmt.Fprintln(os.Stderr, "Error: usage: agy mcp add [flags] <name> <commandOrUrl> [args...]")
			return 2
		}
		if st.MCP == nil {
			st.MCP = map[string][]string{}
		}
		st.MCP[rest[0]] = args[2:]
		fmt.Println("Added MCP server " + rest[0])
		return save()
	case "plugin list":
		b, _ := json.Marshal(func() []map[string]string {
			out := []map[string]string{}
			for _, p := range st.Plugins {
				out = append(out, map[string]string{"name": p})
			}
			return out
		}())
		fmt.Println(string(b))
		return 0
	case "plugin import":
		if len(args) < 3 {
			fmt.Fprintln(os.Stderr, "Error: unknown import source or invalid path: ")
			return 1
		}
		src := args[2]
		st.Imports = append(st.Imports, src)
		if src == "claude" {
			// Like agy, import every plugin installed in Claude Code.
			var f struct {
				Plugins map[string]json.RawMessage `json:"plugins"`
			}
			b, _ := os.ReadFile(filepath.Join(os.Getenv("CLAUDE_CONFIG_DIR"), "plugins", "installed_plugins.json"))
			_ = json.Unmarshal(b, &f)
			for n := range f.Plugins {
				base, _, _ := strings.Cut(n, "@")
				st.Plugins = append(st.Plugins, base)
			}
			fmt.Printf("Imported %d plugins from Claude Code\n", len(f.Plugins))
			return save()
		}
		var m struct {
			Name string `json:"name"`
		}
		b, err := os.ReadFile(filepath.Join(src, ".claude-plugin", "plugin.json"))
		if err != nil || json.Unmarshal(b, &m) != nil || m.Name == "" {
			fmt.Fprintln(os.Stderr, "Error: unknown import source or invalid path: "+src)
			return 1
		}
		st.Plugins = append(st.Plugins, m.Name)
		fmt.Println("Imported " + m.Name)
		return save()
	}
	fmt.Fprintln(os.Stderr, "Error: unknown subcommand")
	return 2
}
