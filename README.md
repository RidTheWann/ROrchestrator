<p align="center"><img src="crates/rorchestrator-server/ui/logo.svg" width="96" height="96" alt=""></p>
<h1 align="center">ROrchestrator</h1>
<p align="center">One address on your computer for all your AI apps.<br>Connect the accounts you have. When one model fails or runs out, the next one answers.</p>

![The chat of ROrchestrator](docs/images/chat.png)

- **One address** (`http://localhost:20128/v1`) in front of more than 100 services, for Claude Code, Codex, Cursor and every
  app that speaks the OpenAI, Anthropic or Gemini format.
- **Combos** put several models under one name: in order, in turns, by request, or with a lead model that splits the work
  (**Orchestrator**). [Ready-made combos](#combos-from-benchmarks) follow the published benchmarks.
- **Agent Chat** is a coding agent for any of these models, with the skills, plugins and MCP servers you already use.
  Follow and steer it from your phone with [**Remote control**](#remote-control).
- **Token Saver** sends less text to the models. It builds on [the work of others](#thanks).
- **One program**: server, dashboard, scheduler and command line are a single Rust executable, also as a desktop program with a
  tray icon. Your accounts, keys and history stay on your computer. All requests, sign-ins and renewals run natively in Rust by
  default (with BoringSSL TLS fingerprinting for Claude, Grok and OpenCode) and need no Node.js; the bundled
  [code of 9Router](#new-versions-of-9router) remains available as opt-in (`RO_JS_BRIDGE=1`).

> **ROrchestrator is a fork of [9Router](https://github.com/decolua/9router)** by [decolua and contributors](https://github.com/decolua/9router/graphs/contributors), used under the MIT license.
> It began with [v0.6.5](https://github.com/decolua/9router/tree/e6214d74) and has its own dashboard, agent and combos. Services, models and sign-ins follow [new versions of 9Router](#new-versions-of-9router). Thank you to everyone who built 9Router.

See [what is covered and what is not](crates/README.md) before switching an existing 9Router installation.

## The dashboard

| Menu | What is there |
|---|---|
| **Chat** | Agent Chat, the first page of the desktop program |
| **Connect** | your AI accounts, the address and keys for your apps, and the setup of the apps on this computer |
| **Models** | combos, and services for pictures, sound and search. Running a test there sends your input to the service and can cost money. |
| **Usage** | what was sent, the limits of each account, and Token Saver |
| **Tools** | skills, proxies and the log of the server |
| **Settings** | the way to the first answer, language, security, network and looks |

In the browser it opens with **Usage**, where you see how everything is doing. The desktop program opens **Chat**. The pages
are the same. In **Chat** the menu stands below the list of chats, and both can be hidden, so that only the conversation is left.

It starts in black and white, with a soft light behind the menu and the chats. Under **Appearance** (the palette icon) you
can turn that off, or choose colours, a drawing or your own picture as wallpaper, a pet, and how much effect your computer should draw. The choice is saved with the settings, so the
desktop program looks the same. A picture is made smaller in the browser, stays on your computer, and is only shown to
somebody who has signed in. All forms also work without JavaScript.

## Connect accounts

Open **Connect**, select a service and choose **Sign in with provider**. Complete the approval in the browser. The dashboard
waits and goes on by itself; if the browser shows an error or a code instead, paste the address or the code there. Services
with a key have a form with the fields they need. [Login methods and connection limits](crates/README.md#subscription-accounts) explain which accounts work and which
need more setup.

The page of a service also has its models, which you can test, and **Thinking**: how much effort they put into an answer, up to
**max** or **ultra** where a model has it. For one request, write it after the model, as in `cx/gpt-6.2-sol(max)`.

## New versions of 9Router

All requests, sign-ins and renewals run natively in Rust by default — no Node.js is required. Set `RO_JS_BRIDGE=1` (with
Node.js 20.18 or newer) to opt into the bundled JavaScript bridge of 9Router, for example to use newly synced services before
they are ported to Rust.

Every day a [workflow](.github/workflows/sync-9router.yml) looks for a new version of 9Router and opens a pull request with its
services, models, prices, logos and code. What was changed here stays. Read the pull request before you merge it: the code runs
with your rights. [What stays in Rust](crates/README.md#code-of-9router) lists the exceptions.

## Combos from benchmarks

![Combos made from benchmarks](docs/images/combos.png)

**Models → Combos** offers a combo for coding, agents, hard questions, writing, pictures, good value and open models. The order
is the plain average of the places that a model has on at least two leaderboards of LMArena, Artificial Analysis, LiveBench,
Terminal-Bench, SWE-rebench, Scale Labs, ARC Prize, Epoch AI and EQ-Bench. **Why this order** shows every place with a link to
its leaderboard and the day it was read. A combo only takes in models that you have connected; **Bring up to date** makes it
again after you connect more. The data is [benchmarks.json](crates/rorchestrator-server/assets/benchmarks.json). It was read on
2026-12-24 and does not update itself.

## Token Saver

![The presets of Token Saver](docs/images/token-saver.png)

**Usage → Token Saver** has five presets side by side, from **Off** to **Maximum**. **Advanced** has a switch for every saver.
If a saver fails, the request goes out as it was.

| Saver | What it does | By | License |
|---|---|---|---|
| **RTK** | shortens what tools such as `git`, `grep`, `ls` and logs print | [rtk-ai/rtk](https://github.com/rtk-ai/rtk) | Apache-2.0 |
| **Headroom** | compresses the conversation, on a local service of its own | [headroomlabs-ai/headroom](https://github.com/headroomlabs-ai/headroom) | Apache-2.0 |
| **Caveman** | asks the model for short answers | [JuliusBrussee/caveman](https://github.com/JuliusBrussee/caveman) | Apache-2.0 |
| **Ponytail** | asks the model for the simplest code that works | [DietrichGebert/ponytail](https://github.com/DietrichGebert/ponytail) | MIT |
| **PXPIPE** | sends long text to Claude as images | [teamchong/pxpipe](https://github.com/teamchong/pxpipe) | MIT |

Headroom is a Python program and needs Python 3.10 or newer. **Install Headroom** puts it into an environment of its own and
starts it; your other Python packages stay as they are. By default Headroom sends anonymous summaries of its use to its makers;
start ROrchestrator with `HEADROOM_BEACON=off` in the environment to stop that.

## Agent Chat

Open **Chat** in the menu, or **Agent Chat** in the desktop tray. Select a model or combo and choose a working
folder. The agent reads and searches files there, changes them, runs commands and shows each step with
its diff or output. The model needs to support tools. Without a folder it only answers.

| Mode | What it does without asking |
|---|---|
| Plan | Reads, and presents a plan. It has no tools that change anything. |
| Ask first | Reads. Every change and command waits for your yes. |
| Accept edits | Reads and changes files. Commands wait. |
| Full access | Everything except steps that are hard to undo, such as deleting folders or `git push`. |
| Ultra access | Everything. It never asks for permission. |

In every mode but Ultra access it asks before it reads files that look like secrets, such as `.env`, and before it
changes files that control other programs, such as `.git` or `.mcp.json`. File tools stay in the working folder.
Commands run with your rights and can reach further, so use Full access only with content you trust.

> **Ultra access** deletes, overwrites, uploads and reads secrets without a word. The text of a file, a web page or a tool
> can lead the agent to do that. Use it only where nothing can be lost, such as a copy of the project or a virtual machine.
> New chats in a folder for which you chose it start with it, and chats in other folders do not.

**Context**: the percentage at the top right says how full the memory of the model is. Click it to see what fills it, and to
**summarize** the conversation. A chat uses about 90% of what the model can hold, counted by the model itself. Then the oldest
results of tools go first, and if that is not enough, the earlier conversation is summarized and the latest steps stay as they
are. In a combo the largest member counts: a conversation that is too long for the others goes there, also from other apps.

**A team**: choose a combo with the strategy **Orchestrator**, and its lead can hand out parts of the work to the other members
at any step. They work at the same time or build on each other, and the chat shows who does what. The lead checks their
reports, and can have a part done again. Simple questions it answers alone.

> The members read and search the working folder, so **its text also goes to the providers of their models**. They never change
> files or run commands, and never get files that look like secrets, not even in Ultra access. Every part costs quota: up to 8
> at a time and 24 for each of your messages.

**Undo** puts back the files of a request. Under each message that you sent there are two more buttons: one to **edit** it
and send it again, and one to **go back** to before it. What came after leaves the chat, and the files that the agent
changed since can be put back with it. If a file was changed by something else in the meantime, nothing happens and it says
which one. None of these undoes what commands did.

- **Enhance** (Ctrl+Shift+E) rewrites your draft before you send it. It uses the names of your files, your
  commands and your AGENTS.md or CLAUDE.md, lists what it assumed and asks what only you can answer. It then
  checks without a model that no path, number, link or quoted text got lost and that no file was made up.
  Nothing is sent until you press Send.
- **Extensions** lists the skills, commands, plugins and MCP servers of Claude Code, Codex, Gemini CLI,
  Antigravity, GitHub Copilot, Cursor, Kiro, Qoder, OpenCode, Windsurf and others on this computer, and those of the project.
  Their files are only read. An MCP server starts after you switch it on, and needs a new yes when its command
  changes. Hooks of plugins are not run. Servers that need a sign-in through a browser, or the retired SSE
  transport, are not supported.
- **RGEcosystem** makes the agent write commands that fit your computer. The model knows the system, the shell,
  the tools and the kind of project it works with. A command that cannot work in that shell, such as `rm -rf` in
  PowerShell, goes back to the model with the right one before you are asked, and errors that come from the
  computer are explained. It permits nothing: every command still follows the mode. It is a part of Agent Chat
  with nothing to install; the switch is under **Settings → Agent Chat**.
- Chats are grouped by project, and those that need you are on top. The question of another chat also shows above
  the composer, where you can answer it for this one step. **Steps** shows all that the agent did on one line; a click
  goes there. Ctrl+/ lists the keyboard shortcuts.
- **The web**: the agent can read a public page, and search if you have connected a search service or a model that can search
  (**Media providers → Web Fetch & Search**). It asks first, for a page once per site, except in Full and Ultra access.
  Pages of this computer and its network are refused.
- Type `/` for commands and skills and `@` for files. `/model`, `/mode`, `/context`, `/voice` and `/call` open what they are named after, and `/help` lists all of them. Attach text files and pictures, or drop them on the page.
  A message sent during work is read at the next step. Esc stops.

Files, commands, skills and MCP servers are only for a user on the computer of the server, and for a device that this
user has connected with **Remote control**. On any other computer Agent Chat is a plain chat. The conversation, including files the agent reads, goes to the provider
of the selected model. Chats are saved in `DATA_DIR/agent` until you delete them from the menu (⋯)
of each one in the list.

### Talking

- **Dictate**: click the microphone in the message field, speak, and click **Done**. The text appears in the field, and nothing is sent
  until you press Send.
- **Read out**: the loudspeaker below an answer reads it to you, without code and addresses.
- **Call**: the agent listens, answers aloud, and stops when you speak. Everything that is said stands in the chat. A step that needs
  your yes waits for a click: **nothing you say counts as permission**. Mute and end the call in the strip above the message field.
  A call without a word for five minutes ends by itself.

To understand you, it needs a connected service for speech to text, such as Groq, Gemini, OpenAI or Deepgram. The voices of Microsoft Edge in
your language need no account. `/voice` chooses both.

> The microphone is on only after your click and while the strip shows it. **What you say goes to the service that writes it down, and what is
> read out goes to the service of the voice**, with everything that an answer contains, and both count towards their limits. Recordings are not
> kept here. Without headphones the call can hear other people in the room.

The browser allows the microphone only on this computer or over HTTPS. A device with **Remote control** has no voice, and the desktop program for
macOS sends you to the browser for it.

### Answers that are checked

The agent works by two rules that are built in: it does only what you asked for, and it says only what it knows. The program
does not leave this to the model alone. When a turn in a folder ends, it compares the answer with what has really happened:

- files and lines that the answer names but that are not there,
- a change that it reports although nothing was changed, and a check that it calls passed although none has succeeded since the
  last change,
- packages, second versions of a file and documents that were added without being asked for.

The model gets what does not hold back once and has to correct itself. What still does not hold then is listed below the answer.
This costs nothing when all is well and one more request when it is not. It finds what can be looked up on the computer, and in
doubt it says nothing. So a wrong statement can still get through, and whether an idea is right is for you to judge.

### Remote control

Continue a chat on your phone while the work goes on at the computer. Choose **Remote control** at the top right of Agent
Chat, turn it on, and scan the code with the camera of the phone. There you see the same chats live, answer what the agent
asks, and give it new work. The computer has to stay on and awake, and the phone gets no push messages.

> **This opens a way to your computer from outside.** It is off until you turn it on, and asks for **Require login**, a
> password of your own and **Require API key** first. A phone gets in with a code, which works once and for five minutes, so show
> it to nobody. A connected device sees all your chats, and lets the agent work in the folders of these chats with every mode,
> also **Full access** and **Ultra access**. Whoever holds it can then run any command on your computer. It opens no other page
> and sees no settings, accounts or keys. Under **Remote control** you disconnect a device or turn everything off, which counts at
> once: do that when a phone is lost. While the way in is open, the sign-in page and your API can be reached from the internet
> too, behind your password and your API keys.

The way in is Tailscale if you have turned it on under **Address and keys**. Its address stays the same, and only your own
computer can read what goes through. Otherwise it is a quick tunnel of Cloudflare, which needs no account. Cloudflare could read what goes
through that one, and its address changes each time the tunnel starts, so then you scan a new code. The lasting address of the tunnel
(`abc-tunnel.us`) is registered as for every tunnel, but phones are not sent there, because it leads through one more server.

### Browser

The desktop program has a small browser in a window of its own, for music, social media or looking something up while an
agent works. The button is at the top right of Agent Chat. The window floats above the others until you release the pin, and
has two tabs at most. Nothing of it runs before you open it, and closing it ends its web pages. A tab that is silent and out of
view goes to sleep after three minutes and loads again when you choose it. How much memory it takes depends on the pages. In a narrow
window sites are asked for their page for phones, which is lighter; the button with the phone changes that for a site. On Windows
the page for a new tab has a switch that blocks trackers and many ads. Sign-ins are kept apart from the dashboard and from your own browser. Some sites refuse small browsers like this one, for example the sign-in of Google, and on
Linux music with copy protection (Spotify) does not play; the button with the arrow, to the right of the address, opens the page in your own browser.

## Run the server

Use a current stable Rust toolchain together with the BoringSSL build tools (`cmake`, `perl`, `nasm` and `libclang`/LLVM).
On Debian/Ubuntu: `sudo apt-get install -y nasm cmake perl libclang-dev clang`. On Windows: Visual Studio C++ Build Tools,
`cmake`, `nasm`, Strawberry Perl (keep `C:\Strawberry\c\bin` off `PATH` so MSVC `cl.exe` is used) and LLVM (`LIBCLANG_PATH=C:\Program Files\LLVM\bin`).
The examples use Bash.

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
`HOSTNAME`, or when it is a name and not an IP address or `localhost`, the server listens on all interfaces. Without a saved password or `INITIAL_PASSWORD`,
local login uses the public default `123456`. If you used a password from an earlier example,
change it in the dashboard.

The command-line server reads an optional `.env` in the directory where you start it. Exported
variables and inline assignments take precedence. Keep this file private and start the server
only from a trusted directory. Set `DATA_DIR` to choose the data directory. On Unix it defaults to `~/.rorchestrator`. As long as that directory has no database but `~/.9router` has one, ROrchestrator continues to use `~/.9router`. The same rule applies under `%APPDATA%` on Windows. Relative paths start in that same launch directory. Use an absolute path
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

`connect` edits local tool settings and keeps a copy of each file as it was before the first time, with the ending `.bak-rorchestrator`. Replace `YOUR_MODEL` with
a configured model or combo, or leave `--model` out to use the model that the server has for each tool. The password prompt avoids putting a password in shell
history. The optional `--save` stores the dashboard password in plain text.

## Desktop and updates

Download the desktop program for Windows or Linux from
[ROrchestrator releases](https://github.com/RidTheWann/ROrchestrator/releases). When there is a new version, **Update now** at the top of the
dashboard shows what is new. One click downloads it, compares it with the checksum that GitHub gives for the file, installs it, and opens
ROrchestrator again. Nothing is installed without that click, and it waits for up to ten minutes until the agent has finished. Your data stays.

This works for the installers for Windows, the AppImage, and the server on its own. For `.deb` and `.rpm` packages, macOS, containers and
programs that your user may not replace, the button says what to do instead.

> The checksum shows that a file arrived as it was published. The files are not signed, so it cannot show who published it.

See [desktop/README.md](desktop/README.md) to build the installers yourself.
The update endpoint does not install upstream npm packages.

## Thanks

ROrchestrator stands on the work of these projects. They belong to their authors, who are not connected with ROrchestrator.

- [9Router](https://github.com/decolua/9router) by decolua and contributors: the project this one was forked from
- The ideas and the methods of Token Saver:
  - [RTK](https://github.com/rtk-ai/rtk) by RTK AI Labs
  - [Headroom](https://github.com/headroomlabs-ai/headroom) by Headroom Labs and contributors
  - [Caveman](https://github.com/JuliusBrussee/caveman) by Julius Brussee
  - [Ponytail](https://github.com/DietrichGebert/ponytail) by Dietrich Gebert
  - [PXPIPE](https://github.com/teamchong/pxpipe) by teamchong and contributors
- [REA](https://github.com/morluto/rea) (MIT): the guidance behind **REA allow**
- [Lucide](https://lucide.dev) (ISC): the icons
- The leaderboards [LMArena](https://arena.ai), [Artificial Analysis](https://artificialanalysis.ai),
  [LiveBench](https://livebench.ai), [Terminal-Bench](https://www.tbench.ai), [SWE-rebench](https://swe-rebench.com),
  [Scale Labs](https://labs.scale.com/leaderboard), [ARC Prize](https://arcprize.org/leaderboard),
  [Epoch AI](https://epoch.ai/eci) and [EQ-Bench](https://eqbench.com): the results behind the ready-made combos

## License

MIT, see [LICENSE](LICENSE). ROrchestrator is a fork of [9Router](https://github.com/decolua/9router), copyright (c) 2024-2026
decolua and contributors. Changes: copyright (c) 2026 Ridwan Gatro. Keep both lines in copies and derived work.

Logos of providers belong to their owners.
