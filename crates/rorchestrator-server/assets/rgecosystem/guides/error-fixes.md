# From error message to fix

| Message | Cause | Do |
|---|---|---|
| `The token '&&' is not a valid statement separator` | PowerShell 5.1 | `A; if ($LASTEXITCODE -eq 0) { B }` |
| `The term 'X' is not recognized` | X is a Unix tool, or not on PATH | see [powershell.md](powershell.md); for programs `Get-Command X` |
| `A parameter cannot be found that matches parameter name 'rf'` | Unix flags on a PowerShell alias | `Remove-Item D -Recurse -Force`; `curl.exe` for curl |
| `NativeCommandError`, yet the work was done | `2>&1` in PowerShell 5.1 | drop `2>&1`, check `$LASTEXITCODE` |
| `Could not find a part of the path '...\dev\null'` | Linux path in PowerShell | `*> $null` |
| `The '<' operator is reserved for future use` | heredoc in PowerShell | your file-writing tool |
| `running scripts is disabled on this system` | script policy | `npm.cmd`, `npx.cmd`; own script: `powershell -ExecutionPolicy Bypass -File x.ps1` |
| `FIND: Parameter format not correct` | old Windows `find.exe` | `Get-ChildItem -Recurse -Filter` or `rg --files` |
| `Input redirection is not supported` | Windows `timeout.exe` | `Start-Sleep -Seconds N` |
| `pathspec '...' did not match any file(s)` after a commit | quotes lost in PowerShell 5.1 | `git commit -F FILE` |
| a path that contains `C:/Program Files/Git/` you did not write | Git Bash rewrote `/x` | `//x` or `MSYS_NO_PATHCONV=1` |
| `short read while indexing nul` | stray file from `> nul` | `rm ./nul` in Git Bash |
| `Python was not found; run without arguments to install from the Microsoft Store` | shortcut, not Python | venv python, `py`, `python` |
| `no matches found: ...` | unquoted pattern in zsh | quote it |
| `==== not found`, `= not found` | word starting with `=` in zsh | quote it; `=` instead of `==` in `[ ]` |
| `read-only variable: status` | reserved name in zsh | `rc` |
| `sed: 1: "...": invalid command code` | macOS sed | `sed -i.bak ... && rm F.bak` |
| `illegal option -- d` (or `c`, `P`) | macOS tool | see [macos-and-zsh.md](macos-and-zsh.md) |
| `unrecognized option` with a BusyBox banner | BusyBox | see [linux-variants.md](linux-variants.md) |
| `[[: not found`, `source: not found` | plain sh | `[ ]`, `. ./F` |
| `not found` for a file that exists, on Alpine | built for glibc | Alpine package or musl build |
| `Access is denied. (os error 5)`, `os error 32` | file in use | find the process; ask before stopping it if you did not start it |
| `link: extra operand`, `linker 'link.exe' not found`, `linker 'cc' not found` | C++ linker | see [rust.md](rust.md) |
| `externally-managed-environment` | system Python | virtual environment or `uv` |
| `'charmap' codec can't encode` | Python with the Windows code page | `PYTHONUTF8=1` |
| `Operation not permitted`, `Read-only file system`, blocked network inside an agent | the agent's sandbox | ask for access; other spellings of the command will not help |
| output empty, exit code 0, after `\| tail` | the first command failed or was cut off | run it without the pipe |

If the same command failed twice with the same message, stop repeating it. Check which shell you are in (step 1 of the skill) and choose a different form.
