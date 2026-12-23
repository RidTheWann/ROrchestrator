# ROrchestrator

> **ROrchestrator is a fork of [9Router](https://github.com/decolua/9router)** by [decolua and contributors](https://github.com/decolua/9router/graphs/contributors), used under the MIT license.
> It follows the behaviour of [v0.6.5](https://github.com/decolua/9router/tree/e6214d74) and adds its own features. Thank you to everyone who built 9Router.

A local AI router: one address (`http://localhost:20128/v1`) for all your AI tools, in front of 40+
providers, with a dashboard, format translation, account and model fallback, and usage tracking.
Server, dashboard, scheduler and CLI are one Rust executable. Nothing else has to run: no Node, no npm.
The dashboard uses embedded HTML, CSS, icons and a small script. Its forms also work without JavaScript.

What ROrchestrator adds:

- **Orchestrator**, a combo strategy: a lead model splits the request into tasks, the workers run at the same time,
  and the lead writes the final answer. Select it on the Combos page, then use that combo like any model.
- **Agent Chat**, a coding agent for any of your models and combos, in the browser and in the desktop program. It uses the
  skills, plugins and MCP servers you have installed for other agents, and **Enhance** turns a rough draft into a clear prompt.
- **Desktop**: server, dashboard and tray icon in one program that uses the webview of the operating system.

See [what is covered and what is not](crates/README.md) before switching an existing 9Router installation.
The [comparison with 9Router](docs/9router-parity.md) covers routes, dashboard checks, and remaining differences.

The dashboard opens in the glass style. Choose **Settings → Appearance → Flat** to use
the compact style in this browser. Under **System → Media Providers**, select a service
and provider to try a request. Running a test sends input to that provider and can incur charges.
Use **CLI Tools** to manage Codex profiles or select a Hermes profile before applying changes.

## Agent Chat and sign-in

Open **Providers**, select a provider and choose **Sign in with provider**.
Complete the browser or device approval and return to the dashboard.
[Login methods and connection limits](crates/README.md#subscription-accounts)
explain which accounts support inference and which require additional setup.

### Agent Chat

Open **Agent Chat** from the sidebar or the desktop tray. Select a model or combo and choose a working
folder. The agent reads and searches files there, changes them, runs commands and shows each step with
its diff or output. The model needs to support tools. Without a folder it only answers.

| Mode | What it does without asking |
|---|---|
| Plan | Reads, and presents a plan. It has no tools that change anything. |
| Ask first | Reads. Every change and command waits for your yes. |
| Accept edits | Reads and changes files. Commands wait. |
| Full access | Everything except steps that are hard to undo, such as deleting folders or `git push`. |

In every mode it asks before it reads files that look like secrets, such as `.env`, and before it changes
files that control other programs, such as `.git` or `.mcp.json`. File tools stay in the working folder.
Commands run with your rights and can reach further, so use Full access only with content you trust.
**Undo** puts back the files of a request. It does not undo what commands did.

- **Enhance** (Ctrl+Shift+E) rewrites your draft before you send it. It uses the names of your files, your
  commands and your AGENTS.md or CLAUDE.md, lists what it assumed and asks what only you can answer. It then
  checks without a model that no path, number, link or quoted text got lost and that no file was made up.
  Nothing is sent until you press Send.
- **Extensions** lists the skills, commands, plugins and MCP servers of Claude Code, Codex, Gemini CLI,
  Antigravity, GitHub Copilot, Cursor, Kiro, Qoder, OpenCode, Windsurf and others on this computer, and those of the project.
  Their files are only read. An MCP server starts after you switch it on, and needs a new yes when its command
  changes. Hooks of plugins are not run. Servers that need a sign-in through a browser, or the retired SSE
  transport, are not supported.
- Type `/` for commands and skills and `@` for files. Attach text files and pictures, or drop them on the page.
  A message sent during work is read at the next step. Esc stops.

Files, commands, skills and MCP servers are only for a user on the computer of the server. On another
computer Agent Chat is a plain chat. The conversation, including files the agent reads, goes to the provider
of the selected model. Chats are saved in `DATA_DIR/agent` until you delete them.

## Run the server

Use a current stable Rust toolchain. The examples use Bash.

**Upgrading with a relative `DATA_DIR`?** Stop both processes before rebuilding. For example,
with `DATA_DIR=./data`, check both `./data` and `.next/standalone/data`. Back up both directories
outside the build tree. Older versions could save accounts in the second directory, which a build
can erase. The server does not merge databases. To restore one, copy the entire saved directory to a
stable location and point `DATA_DIR` there.

```bash
cargo build --release --locked -p rorchestrator-server
```

Start locally and enter a strong password at the prompt. Use the same password on each start
until you set one in the dashboard.

```bash
(
  IFS= read -r -s -p 'Initial dashboard password: ' INITIAL_PASSWORD || exit 1
  printf '\n'
  HOSTNAME=127.0.0.1 INITIAL_PASSWORD="${INITIAL_PASSWORD:?Password required}" target/release/rorchestrator
)
```

Open `http://127.0.0.1:20128/dashboard`. Keep the loopback address for local use. Without
`HOSTNAME`, the server listens on all interfaces. Without a saved password or `INITIAL_PASSWORD`,
local login uses the public default `123456`. If you used a password from an earlier example,
change it in the dashboard.

The command-line server reads an optional `.env` in the directory where you start it. Exported
variables and inline assignments take precedence. Keep this file private and start the server
only from a trusted directory. Set `DATA_DIR` to choose the data directory. On Unix it defaults to `~/.rorchestrator`. If that directory is absent and `~/.9router` already exists, ROrchestrator continues to use it. The same rule applies under `%APPDATA%` on Windows. Relative paths start in that same launch directory. Use an absolute path
if you start from different directories. The server generates and saves a session secret there
unless you set `JWT_SECRET`.

## Docker

[Build the local image](DOCKER.md) with Docker Compose. The published port is
restricted to the host loopback interface. Set INITIAL_PASSWORD before startup.
Existing 9Router installations can reuse their Docker volume by setting `RORCHESTRATOR_VOLUME=9router-data`. Back it up before switching.

## CLI

Run `target/release/rorchestrator --help` for the options. In an interactive terminal, choose
the Web UI, Terminal UI, tray or Exit. Use `--no-browser` for a headless server.
Tray mode requires the desktop binary beside the CLI and uses local port 20128.

```bash
target/release/rorchestrator show --json
target/release/rorchestrator show codex claude
target/release/rorchestrator connect http://127.0.0.1:20128 --tools codex --model YOUR_MODEL
target/release/rorchestrator connect --reset --tools codex
target/release/rorchestrator xai video --help
```

`connect` edits local tool settings. Back them up first and replace `YOUR_MODEL` with
a configured model or combo. The password prompt avoids putting a password in shell
history. The optional `--save` stores the dashboard password in plain text.

## Desktop and updates

See [desktop/README.md](desktop/README.md) for the installer build. Updates refer to
[ROrchestrator releases](https://github.com/RidTheWann/ROrchestrator/releases).
The update endpoint does not install upstream npm packages.

## License

MIT, see [LICENSE](LICENSE). ROrchestrator is a fork of [9Router](https://github.com/decolua/9router), copyright (c) 2024-2026
decolua and contributors. Changes: copyright (c) 2026 Ridwan Gatro. Keep both lines in copies and derived work.

Icons: [Lucide](https://lucide.dev), ISC license. Font: Inter, SIL Open Font License.
Logos of providers belong to their owners.
