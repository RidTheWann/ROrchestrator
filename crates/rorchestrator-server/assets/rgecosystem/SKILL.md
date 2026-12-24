---
name: run-commands-for-this-os-and-shell
description: Use when about to run terminal commands and the operating system, shell or project toolchain is not certain, when working on Windows, PowerShell, cmd, Git Bash, WSL, macOS, zsh, Alpine or a Rust/cargo project, or when a command fails with "is not recognized", "not a valid statement separator", "parameter cannot be found", "command not found", "no matches found", "illegal option", "No such file or directory" or "Access is denied".
---

# Run commands for this OS and shell

The shell that executes the command decides what works, not the operating system and not the name of the tool. A Windows machine can run PowerShell 5.1, PowerShell 7, cmd, Git Bash or WSL. On a Mac, a tool called "Bash" usually runs zsh.

## 1. Know the environment

If the conversation already has a block that starts with "Facts about this machine", use it and go to step 2.

Otherwise get the facts once, with the script in this skill's folder:

| You are in | Command |
|---|---|
| bash, zsh, sh, Git Bash | `sh scripts/env-card.sh` |
| PowerShell | `powershell -NoProfile -ExecutionPolicy Bypass -File scripts/env-card.ps1` (use `pwsh` if that is what you have) |

If you do not know which of the two applies, this line is safe in every shell:

```
echo PS=$PSEdition CMD=%OS% SH=$BASH_VERSION$ZSH_VERSION MSYS=$MSYSTEM WSL=$WSL_DISTRO_NAME
```

| Output contains | Shell |
|---|---|
| `PS=Desktop` | Windows PowerShell 5.1 |
| `PS=Core` | PowerShell 7 or later |
| `CMD=Windows_NT` | cmd |
| `MSYS=MINGW64` or another value | Git Bash |
| `WSL=` with a name | Linux inside WSL |
| `SH=` with a number, the rest empty | bash or zsh on Linux or macOS; `uname -s` prints `Darwin` on macOS |
| nothing after any `=` | plain sh, dash, BusyBox or fish |

`CMD=%OS%` printed as it stands only means that the shell is not cmd.

Run it once per command tool. One session can have a Bash tool and a PowerShell tool with different rules.

## 2. Read the guide for that shell

| Environment | Guide |
|---|---|
| PowerShell 5.1 or 7 | [references/powershell.md](references/powershell.md) |
| cmd | [references/cmd.md](references/cmd.md) |
| Git Bash or WSL | [references/git-bash-and-wsl.md](references/git-bash-and-wsl.md) |
| macOS, or zsh anywhere | [references/macos-and-zsh.md](references/macos-and-zsh.md) |
| Alpine, plain sh, NixOS, slim containers | [references/linux-variants.md](references/linux-variants.md) |
| Rust project, any system | [references/rust.md](references/rust.md) |
| Node, Python, Go, Java, .NET, C/C++ | [references/other-toolchains.md](references/other-toolchains.md) |
| A command just failed | [references/error-fixes.md](references/error-fixes.md) |

Ordinary Linux with bash needs no guide.

## 3. Choose the most portable way

Take the first line that can do the job:

1. Your own tools for reading, searching and editing files
2. The project's toolchain: `cargo`, `npm`, `uv`, `go`, `dotnet`, `git`
3. `rg` or `jq`, if installed
4. The shell form from the guide for this shell

`cargo clean` works everywhere; `rm -rf target` works in some shells. `cargo run --bin app` works everywhere; `./target/debug/app` does not.

## 4. Habits that hold everywhere

- Send one command, written for the shell you have. Two variants "to be safe" means one of them always fails.
- When a command fails because of syntax or a missing command, look up the error, then send a different command.
- Judge success by the exit code. In bash and zsh, `cargo test | tail` reports the exit code of `tail`: run it without the pipe or put `set -o pipefail;` first.
- Keep commands from waiting for a person: `git --no-pager log`, `git commit -m`, `npm init -y`, tests without watch mode, servers in the background.
- Assume `cd` and environment variables are gone in the next command, unless your tool says they stay.
- Ask before installing programs, changing security settings or stopping a process you did not start.
- Code you write follows the same rule: join paths with the language's path functions, take the temp folder from the system, and avoid starting `sh`.

## Example

Goal: run a Rust program with debug logging and see the end of its output.

| Shell | Command |
|---|---|
| any | `cargo --config "env.RUST_LOG='debug'" run -q` |
| bash, zsh, Git Bash | `RUST_LOG=debug cargo run -q` |
| PowerShell | `$env:RUST_LOG='debug'; cargo run -q; Remove-Item Env:RUST_LOG` |
| cmd | `set "RUST_LOG=debug" && cargo run -q` |

## Agents without automatic setup

In Claude Code and Codex the RGEcosystem plugin supplies the facts by itself. For other agents, put them in the personal instruction file that the agent always loads, once per machine:

```
sh scripts/env-card.sh --write ~/.gemini/GEMINI.md
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/env-card.ps1 -Write "$HOME\.gemini\GEMINI.md"
```

Do this only when the user asks for it, and never into a file shared through git: the facts describe one machine.
