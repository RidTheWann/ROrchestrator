# macOS and zsh

Two separate things: the shell is usually zsh, and the command-line tools are the BSD versions. zsh on Linux needs only the first part.

## zsh

After an unquoted pattern or `=word` error, zsh skips the rest of the line and may still report success. Some agents switch the `=word` rule off (Claude Code does); quoting is correct either way.

| Bash habit | In zsh | Write |
|---|---|---|
| `grep -rn P --include=*.rs .` | `no matches found` | `--include='*.rs'` |
| `find . -name *.rs` | `no matches found` | `find . -name '*.rs'` |
| `echo =====` | `==== not found` | `echo '====='` |
| `[ a == b ]` | `= not found` | `[ a = b ]` or `[[ a == b ]]` |
| `for x in $LIST` | runs once with the whole text | `for x in one two`, or an array: `for x in "${items[@]}"` |
| `status=$(cmd)` | `read-only variable` | `rc=$(cmd)` |
| `for path in ...` | breaks PATH, then `command not found` | `for p in ...` |
| `mapfile -t a < F` | not found | `while IFS= read -r line; do ...; done < F` |
| `${v,,}` | `bad substitution` | `printf '%s' "$v" \| tr '[:upper:]' '[:lower:]'` |
| `${PIPESTATUS[0]}` | empty | `$pipestatus[1]`, or `set -o pipefail` |
| `${arr[0]}` | empty: arrays start at 1 | loop over `"${arr[@]}"` |
| `git show $REF:src/x` | `:s` is read as a modifier | `git show "${REF}:src/x"` |

`/bin/bash` on macOS is version 3.2, so `bash -c` does not bring back `mapfile`, `${v,,}`, associative arrays or `&>>`.

## macOS (BSD) tools

| GNU habit | On macOS | Write |
|---|---|---|
| `sed -i 's/a/b/' F` | error | `sed -i.bak 's/a/b/' F && rm F.bak` (also works on Linux) |
| `sed -i -e ... F` | works but leaves a stray `F-e` | the same |
| `sed 's/\d\+//'` | matches nothing | `sed -E 's/[0-9]+//'` |
| `grep -P`, `grep -oP` | invalid option | `grep -E` with `[0-9]`, `[[:space:]]`; or `rg` |
| `date -d yesterday +%F` | illegal option | `date -v-1d +%F` |
| `date -d @N` | illegal option | `date -r N` |
| `stat -c %s F` | illegal option | `stat -f %z F`; anywhere: `wc -c < F` |
| `stat -c %Y F` | illegal option | `stat -f %m F` |
| `find . -printf ...` | unknown primary | `find . -type f -exec stat -f '%z %N' {} +` |
| `head -n -1 F` | illegal line count | `sed '$d' F` |
| `tac F` | not found | `tail -r F` |
| `make -j$(nproc)` | unlimited jobs | `make -j$(getconf _NPROCESSORS_ONLN)` |
| `timeout 30 cmd` | not found before macOS 27.2 | your shell tool's timeout setting |
| `xargs -d '\n'` | illegal option | `tr '\n' '\0' \| xargs -0` |
| `base64 -w0 F` | error | `base64 < F \| tr -d '\n'` |
| `cp -R src/ dst` | copies the contents, not the folder | `cp -R src dst` |
| `ls F -l` | options after names are ignored | `ls -l F` |
| `ss -ltnp` | not found | `lsof -nP -iTCP -sTCP:LISTEN` |
| `ip addr` | not found | `ifconfig` |
| `systemctl` | not found | `launchctl`, or `brew services` |
| `xdg-open F` | not found | `open F` |
| `wget U` | not found | `curl -fsSLO U` |

- `readlink -f` works since macOS 12.3, `realpath` since 13, `sha256sum` and `jq` since 15.
- With Homebrew, GNU versions exist as `gsed`, `gdate`, `gstat`. Do not install them just to run one command.
- Homebrew lives in `/opt/homebrew/bin` on Apple silicon and `/usr/local/bin` on Intel Macs. If a tool is "not found", look there.
