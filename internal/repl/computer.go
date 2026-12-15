package repl

import "strings"

// cmdComputer implements /computer [on|off]: Claude in Chrome for the
// following tasks of this interactive session ([computer] browser sets the
// default).
func (r *REPL) cmdComputer(args []string) {
	if len(args) > 0 {
		switch strings.ToLower(args[0]) {
		case "on", "enable", "true":
			r.cfg.Computer.Browser = true
		case "off", "disable", "false":
			r.cfg.Computer.Browser = false
		case "status":
		default:
			r.out.Error("usage: /computer on | off")
			return
		}
	}
	state := "off"
	if r.cfg.Computer.Browser {
		state = "on"
	}
	r.out.Section("Computer use")
	r.out.Rows([][]string{
		{"Browser", state + r.out.Dim("  (Claude Code with Claude in Chrome: open pages, click, type, read them)")},
	})
	dim := func(s string) { r.out.Println(r.out.Dim("  " + s)) }
	if r.cfg.Computer.Browser {
		dim("Tasks routed to Claude Code start it with --chrome. It needs Chrome with the Claude in Chrome extension,")
		dim("signed in with the same Claude account. Read-only tasks (/plan, /review) never use the browser.")
		dim("The Antigravity CLI cannot control the browser from a headless run.")
	} else {
		dim("Turn it on with /computer on (this session) or [computer] browser = true in your user config.")
	}
	dim("Desktop apps: Claude Code's own computer use runs on macOS only. Elsewhere, add an MCP server that")
	dim("controls the desktop to Claude Code (claude mcp add --scope user …): RO passes it on and pre-approves it.")
	r.out.Println()
}
