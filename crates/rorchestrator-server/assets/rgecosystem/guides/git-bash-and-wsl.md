# Git Bash and WSL

## Git Bash (MSYS2)

Bash syntax and GNU tools, but Windows programs behind them.

| Situation | Write |
|---|---|
| Discard output | `/dev/null`. `> nul` or `2>nul` creates a real file named `nul`, and then `git add -A` fails. Remove it with `rm ./nul` |
| Windows program with `/switches` | double the slash: `taskkill //PID 123 //F`, `findstr //i text f`. Otherwise `/PID` becomes `C:/Program Files/Git/PID` |
| The same, for one command | `MSYS_NO_PATHCONV=1 taskkill /PID 123 /F` (not with `export`: any value, even `0`, turns conversion off) |
| Run a cmd line | `cmd //c "dir"`. With `/c` it starts and does nothing |
| Run PowerShell | `powershell -NoProfile -Command 'Get-Process'`, in single quotes so that bash leaves `$` alone |
| Path for a Windows program | `C:/Users/me/file`; convert with `cygpath -m /c/Users/me/file` |
| Argument that starts with `/` but is not a path | the same rule: `cargo run -- //api/users` or `MSYS_NO_PATHCONV=1` |

- Not included: `make`, `rsync`, `jq`, `sudo`, `apt`, `pacman`. Check with `command -v`.
- `python3` is often only a shortcut to the Microsoft Store. Use the project's venv, then `py`, then `python`.
- `ln -s` makes a copy by default, and `chmod` changes nothing on Windows files.
- `findstr` without the doubled slash fails quietly: it looks for the wrong text and reports "no match".
- If you also have a PowerShell tool, use it for `taskkill`, `reg`, `icacls`, `schtasks` and `robocopy`.
- Rust error `link: extra operand`: see [error-fixes.md](error-fixes.md).

## WSL

WSL is Linux. Use Linux commands and Linux tools.

- Files under `/mnt/c` are Windows files: slower, and not case-sensitive. Projects built with Linux tools belong under `/home`.
- The Windows PATH is added to the Linux one. If `command -v cargo` answers `/mnt/c/...`, the Linux version is not installed.
- Use `cargo` or `cargo.exe`, not both in one `target` folder: they build for different systems.
- Windows programs need their extension: `explorer.exe .`, `cmd.exe /C dir`. Convert paths with `wslpath -w PATH`.
- An agent that runs on Windows itself should call `wsl` only when the project lives inside WSL.
