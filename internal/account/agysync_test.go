package account

import (
	"encoding/json"
	"path/filepath"
	"reflect"
	"strings"
	"testing"
)

// agyMCPListOutput is real `agy mcp list` output.
const agyMCPListOutput = `NAME           TYPE   STATUS   COMMAND/URL
Roblox_Studio  stdio  enabled  cmd.exe /c cd /d %LOCALAPPDATA%\Roblox && .\mcp.bat
blender        stdio  enabled  C:\Users\someone\AppData\Local\Programs\Python\Python313\Scripts\uvx.EXE mcp-for-blender
`

func TestParseAgyMCPList(t *testing.T) {
	if got, want := ParseAgyMCPList(strings.ReplaceAll(agyMCPListOutput, "\n", "\r\n")), []string{"Roblox_Studio", "blender"}; !reflect.DeepEqual(got, want) {
		t.Fatalf("%v, want %v", got, want)
	}
	if got := ParseAgyMCPList("No MCP servers configured.\n"); len(got) != 0 {
		t.Fatalf("%v", got)
	}
}

func TestParseAgyPluginList(t *testing.T) {
	for in, want := range map[string][]string{
		"[]\n":                                   nil,
		`[{"name":"superpowers","version":"7"}]`: {"superpowers"},
		`["personal"]`:                           {"personal"},
	} {
		got, err := ParseAgyPluginList([]byte(in))
		if err != nil || !reflect.DeepEqual(got, want) {
			t.Fatalf("%s: %v %v", in, got, err)
		}
	}
	if _, err := ParseAgyPluginList([]byte("Installed plugins: none")); err == nil {
		t.Fatal("text output accepted")
	}
}

func TestAgyMCPAddArgs(t *testing.T) {
	cases := []struct {
		name, def string
		args      []string
		display   string
	}{
		{"exa", `{"type":"stdio","command":"npx","args":["-y","exa-mcp-server"],"env":{"EXA_API_KEY":"s3cret","B":"x"}}`,
			[]string{"mcp", "add", "--env", "B=x", "--env", "EXA_API_KEY=s3cret", "exa", "--", "npx", "-y", "exa-mcp-server"},
			"agy mcp add --env B=*** --env EXA_API_KEY=*** exa -- npx -y exa-mcp-server"},
		{"Roblox_Studio", `{"command":"cmd.exe","args":["/c","cd /d %LOCALAPPDATA%\\Roblox && .\\mcp.bat"]}`,
			[]string{"mcp", "add", "Roblox_Studio", "--", "cmd.exe", "/c", `cd /d %LOCALAPPDATA%\Roblox && .\mcp.bat`},
			`agy mcp add Roblox_Studio -- cmd.exe /c "cd /d %LOCALAPPDATA%\\Roblox && .\\mcp.bat"`},
		{"api", `{"type":"http","url":"https://example.com/mcp","headers":{"Authorization":"Bearer t0ken"}}`,
			[]string{"mcp", "add", "--type", "http", "--header", "Authorization: Bearer t0ken", "api", "https://example.com/mcp"},
			`agy mcp add --type http --header "Authorization: ***" api https://example.com/mcp`},
	}
	for _, c := range cases {
		args, display, err := AgyMCPAddArgs(c.name, json.RawMessage(c.def))
		if err != nil || !reflect.DeepEqual(args, c.args) || display != c.display {
			t.Errorf("%s:\n args %q\n want %q\n display %s\n want    %s\n err %v", c.name, args, c.args, display, c.display, err)
		}
		if strings.Contains(display, "s3cret") || strings.Contains(display, "t0ken") {
			t.Errorf("%s: secret in display %q", c.name, display)
		}
	}
	for name, def := range map[string]string{
		"old":   `{"type":"sse","url":"https://example.com/sse"}`,
		"empty": `{"type":"stdio"}`,
		"-x":    `{"command":"x"}`,
	} {
		if _, _, err := AgyMCPAddArgs(name, json.RawMessage(def)); err == nil {
			t.Errorf("%s accepted", name)
		}
	}
}

func TestPlanAgySync(t *testing.T) {
	f := newPersonalFixture(t)
	agy := AgyState{MCPServers: ParseAgyMCPList(agyMCPListOutput), Plugins: []string{"A"}}
	plugin := filepath.Join(t.TempDir(), "personal-plugin")
	steps, err := PlanAgySync(f.personal, []string{f.project}, agy, plugin, map[string]int{"skills": 2, "commands": 1})
	if err != nil {
		t.Fatal(err)
	}
	var got []string
	for _, s := range steps {
		got = append(got, s.Kind+" "+s.Name+" | "+s.Display+" | "+s.Skip)
	}
	want := []string{
		"mcp Roblox_Studio |  | agy already has it",
		"mcp blender |  | agy already has it",
		"mcp exa | agy mcp add --env EXA_API_KEY=*** exa -- npx exa-mcp | ",
		"plugins c@mkt | agy plugin import claude | ",
		"skills personal (2 skills, 1 commands) | agy plugin import " + quoteArg(plugin) + " | ",
	}
	if !reflect.DeepEqual(got, want) {
		t.Fatalf("plan:\n%s\nwant:\n%s", strings.Join(got, "\n"), strings.Join(want, "\n"))
	}
	agy.MCPServers = append(agy.MCPServers, "EXA")
	agy.Plugins = []string{"a", "c", "Personal"}
	steps, _ = PlanAgySync(f.personal, []string{f.project}, agy, plugin, nil)
	for _, s := range steps {
		if s.Skip == "" {
			t.Fatalf("nothing should be left to do, got %+v", s)
		}
	}
}

// Display must not show credentials passed in a server's arguments or URL.
func TestAgyMCPAddArgsDisplayHidesSecrets(t *testing.T) {
	cases := []struct {
		name, def string
		hidden    []string
		shown     []string
	}{
		{"s1", `{"command":"npx","args":["-y","srv","--api-key","abc123","--token=tok999","--port","8080"]}`,
			[]string{"abc123", "tok999"}, []string{"--api-key ***", "--token=***", "--port 8080", "-y srv"}},
		{"s2", `{"command":"srv","args":["--upstream","https://user:hunter22@db.example/x?access_token=qqq111&mode=ro","sk-ant-api03-ABCDEFGHIJKLMNOPQRSTUV"]}`,
			[]string{"hunter22", "qqq111", "ABCDEFGHIJKLMNOPQRSTUV"}, []string{"db.example", "mode=ro"}},
		{"h1", `{"type":"http","url":"https://mcp.example/v1?apiKey=zzz777&region=eu"}`,
			[]string{"zzz777"}, []string{"mcp.example", "region=eu"}},
		{"h2", `{"type":"http","url":"https://ghp_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa@mcp.example/"}`,
			[]string{"ghp_aaaa"}, []string{"mcp.example"}},
	}
	for _, c := range cases {
		args, display, err := AgyMCPAddArgs(c.name, json.RawMessage(c.def))
		if err != nil {
			t.Fatalf("%s: %v", c.name, err)
		}
		joined := strings.Join(args, " ")
		for _, h := range c.hidden {
			if strings.Contains(display, h) {
				t.Errorf("%s: display %q shows %q", c.name, display, h)
			}
			if !strings.Contains(joined, h) {
				t.Errorf("%s: real args %q lost %q", c.name, joined, h)
			}
		}
		for _, s := range c.shown {
			if !strings.Contains(display, s) {
				t.Errorf("%s: display %q lacks %q", c.name, display, s)
			}
		}
	}
}
