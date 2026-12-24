# PowerShell 5.1 and 7

"5.1" is Windows PowerShell (`powershell.exe`, part of Windows). "7" is PowerShell 7 or later (`pwsh`). Write for 5.1 unless you know it is 7: 5.1 forms work in both, except where the table says otherwise.

## What differs between 5.1 and 7

| Topic | 5.1 | 7 |
|---|---|---|
| `A && B` | parse error; `A; if ($LASTEXITCODE -eq 0) { B }` | works |
| `A \|\| B` | parse error; `A; if ($LASTEXITCODE -ne 0) { B }` | works |
| `x ? a : b`, `??` | parse error; use `if`/`else` | works |
| `program 2>&1` | normal progress on stderr shows up as red errors, and stops scripts that use `$ErrorActionPreference='Stop'` | works |
| Double quotes inside an argument: `git commit -m 'Fix "x"'` | the quotes are lost; use `git commit -F FILE` | kept; do not add backslashes |
| `>` and `Out-File` | UTF-16 | UTF-8 |
| `Get-Content` of a UTF-8 file | can garble non-English text; add `-Encoding UTF8` | correct |
| `Set-Content` | old Windows code page; `-Encoding UTF8` adds a BOM | UTF-8 |
| `curl`, `wget` | aliases of `Invoke-WebRequest`; use `curl.exe` | `curl` is the real program |
| `Invoke-WebRequest URL` | can stop at a prompt; add `-UseBasicParsing` | no prompt |

To write or change a file, use your file tools. If it has to be a command, these keep UTF-8 and line endings as they are, in both versions. They need full paths:

```powershell
# replace text (literal, not a pattern)
$p = (Resolve-Path file.txt).Path; [IO.File]::WriteAllText($p, [IO.File]::ReadAllText($p).Replace('old', 'new'))
# write exact text, for example a commit message with quotes
[IO.File]::WriteAllText("$PWD\msg.txt", 'Fix "x" bug'); git commit -F msg.txt; Remove-Item msg.txt
```

## Linux command to PowerShell

These work in 5.1 and 7.

| Linux | PowerShell |
|---|---|
| `NAME=v cmd` | `$env:NAME='v'; cmd; Remove-Item Env:NAME` |
| `export NAME=v` | `$env:NAME='v'` |
| `echo $NAME` | `$env:NAME` |
| `cmd >/dev/null 2>&1` | `cmd *> $null` |
| `cmd 2>/dev/null` | `cmd 2>$null` |
| `echo $?` | `$LASTEXITCODE` |
| `ls -la D` | `Get-ChildItem D -Force` |
| `find . -name '*.rs'` | `Get-ChildItem -Recurse -File -Filter *.rs \| ForEach-Object FullName` |
| `find . -type d` | `Get-ChildItem -Recurse -Directory` |
| `grep -n P F` | `Select-String -Path F -Pattern P` (ignores case; `-CaseSensitive` to respect it) |
| `grep -rn P .` | `rg P`, `git grep -n P`, or `Get-ChildItem -Recurse -File \| Select-String P` |
| `head -n 20 F` | `Get-Content F -TotalCount 20` |
| `tail -n 20 F` | `Get-Content F -Tail 20` |
| `cmd \| tail -n 20` | `cmd \| Select-Object -Last 20` (`$LASTEXITCODE` still belongs to `cmd`) |
| `sed -n '10,20p' F` | `Get-Content F \| Select-Object -Skip 9 -First 11` |
| `wc -l F` | `@(Get-Content F).Count` |
| `sort \| uniq -c` | `Group-Object -NoElement` |
| `diff A B` | `git --no-pager diff --no-index A B` |
| `jq .name F` | `(Get-Content F -Raw \| ConvertFrom-Json).name` |
| `mkdir -p D` | `New-Item -ItemType Directory -Force D \| Out-Null` |
| `rm -rf D` | `Remove-Item D -Recurse -Force` |
| `rm -f F` | `Remove-Item F -Force -ErrorAction SilentlyContinue` |
| `cp -r A B` | `Copy-Item A B -Recurse -Force` (if B exists, the result is `B\A`) |
| `mv A B` | `Move-Item A B -Force` |
| `touch F` | `New-Item F -ItemType File` (add `-Force` only for a new file: it empties an existing one) |
| `test -f F` | `Test-Path F -PathType Leaf` |
| `which X` | `(Get-Command X).Source` |
| `basename F`, `dirname F` | `Split-Path F -Leaf`, `Split-Path F -Parent` |
| `sha256sum F` | `(Get-FileHash F).Hash` |
| `for f in *.txt; do ...; done` | `foreach ($f in Get-ChildItem *.txt) { ... $f.FullName }` |
| `xargs cmd` | `ForEach-Object { cmd $_ }` |
| `cat <<'EOF' > F` | your file-writing tool |
| `source x.sh` | `. .\x.ps1` |
| `./tool` | `.\tool.exe`, or `& "C:\path with spaces\tool.exe"` |
| `sleep 5` | `Start-Sleep -Seconds 5` |
| `ps aux \| grep X` | `Get-Process *X*` |
| `kill -9 PID` | `Stop-Process -Id PID -Force` |
| `lsof -i :3000` | `Get-NetTCPConnection -LocalPort 3000 -State Listen \| Select-Object OwningProcess` |
| `curl -fsSL U -o F` | `curl.exe -fsSL U -o F` |
| `tar xzf F` | `tar -xzf F` |
| `unzip F -d D`, `zip -r F D` | `Expand-Archive F D -Force`, `Compress-Archive D F -Force` |
| `nproc` | `$env:NUMBER_OF_PROCESSORS` |
| `sudo cmd` | opens a window only the user can approve: ask them |

## Rules of the language

- Escape with a backtick, not a backslash. A line ends with a backtick to continue.
- `'text'` is literal, `"text $x"` expands. Write `"${name}: text"`: `"$name: text"` is an error.
- Programs receive `*.rs` as written. Use the program's own pattern option, for example `rg -g '*.rs' P`.
- `ls`, `cat`, `rm`, `cp`, `mv`, `sort`, `ps`, `kill`, `diff`, `echo` are aliases with PowerShell parameters, not the Unix programs.
- `find` and `timeout` run old Windows programs with other meanings. `where X` prints nothing; use `where.exe X`.
- A folder with content makes `Remove-Item` ask unless `-Recurse` is given.
- `npm run x -- --flag` loses the `--`. Use `npm.cmd run x -- --flag`.
- Long or multi-line `python -c` and `node -e` code: save it to a file and run the file.
