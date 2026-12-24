# cmd.exe

Few agents use cmd. If PowerShell is available, prefer it.

| Linux | cmd |
|---|---|
| `NAME=v cmd` | `set "NAME=v" && cmd` (quotes around the whole assignment, or the value gets a trailing space) |
| `A && B`, `A \|\| B` | the same |
| `A; B` | `A & B` |
| `cmd >/dev/null 2>&1` | `cmd >nul 2>&1` |
| `echo $?` | `echo %ERRORLEVEL%` |
| `ls -la` | `dir /a` |
| `cat F` | `type F` |
| `grep -n P F` | `findstr /n /c:"P" F` |
| `grep -rn P .` | `findstr /s /n /c:"P" *.*` |
| `find . -name '*.rs'` | `dir /s /b *.rs` |
| `mkdir -p a/b` | `if not exist a\b mkdir a\b` |
| `rm -rf D` | `if exist D rmdir /s /q D` |
| `rm -f F` | `del /f /q F` |
| `cp A B`, `mv A B` | `copy /y A B`, `move /y A B` |
| `which X` | `where X` |
| `sleep 5` | `ping -n 6 127.0.0.1 >nul` |
| `kill -9 PID` | `taskkill /PID PID /F` |
| `sha256sum F` | `certutil -hashfile F SHA256` |

- Use backslashes in program paths: `.\target\debug\app.exe`. With `./target/...` cmd answers `'.' is not recognized`.
- There is no `head` or `tail`: write to a file and read it with your file tool.
- Single quotes do not quote. Use double quotes.
- `%NAME%` is filled in when the line is read, so a variable set earlier in the same line still has its old value there. Programs started by the line do see the new value.
