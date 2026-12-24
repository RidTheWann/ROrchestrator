# Linux that is not "GNU tools with bash"

Look at `/etc/os-release` (`ID`, `ID_LIKE`) before you pick a package manager or a path. Installing needs root: if `id -u` is not 0 and neither `sudo` nor `doas` exists, ask the user.

## Alpine and BusyBox

- The shell is `sh` (ash). `bash` is missing unless installed. Packages: `apk add`.
- Programs built for glibc do not start. The message is `not found` even though the file exists. Install the Alpine package or a musl build.

| GNU habit | BusyBox |
|---|---|
| `grep -rn --include='*.rs' P .` | `find . -name '*.rs' -exec grep -n P {} +` |
| `grep -P` | `grep -E` |
| `find -printf` | `find . -type f -exec stat -c '%s %n' {} +` |
| `date -d yesterday +%F` | `date -d @$(( $(date +%s) - 86400 )) +%Y-%m-%d` |

## Plain sh (dash on Debian and Ubuntu)

| Bash | sh |
|---|---|
| `[[ $a == b ]]` | `[ "$a" = b ]` |
| `source F` | `. ./F` |
| `cmd &> F` | `cmd > F 2>&1` (in sh, `&>` starts the command in the background) |
| `echo -e "a\nb"` | `printf 'a\nb\n'` |
| arrays, `<<<`, `{1..3}` | not available; use `bash` if it is installed |
| `set -o pipefail` | not in older dash; write to a file and check `$?` |

For scripts kept in a project: `#!/bin/sh` only if it works in dash, otherwise `#!/usr/bin/env bash`.

## Other systems

| System | Remember |
|---|---|
| NixOS | no `/bin/bash`, no `/usr/bin/python3`; use `#!/usr/bin/env`. One-off tool: `nix-shell -p jq --run '...'`. Downloaded programs usually do not start |
| Fedora Silverblue, SteamOS | `/usr` is read-only. Work inside `toolbox` or a container |
| Slim containers | `ps`, `curl`, `less` and `sudo` may be missing; often you are already root |
| Fedora, RHEL / Arch / openSUSE | `dnf` / `pacman -S` / `zypper install` instead of `apt` |
| Ubuntu 25.10 and later | the core tools are a Rust rewrite; rare options can differ |

- `externally-managed-environment` from pip: create a virtual environment or use `uv`. Do not force the install.
- "Command not found" for `cargo`, `node` or `uv`: look in `~/.cargo/bin`, `~/.local/bin`, `~/.nvm` before you conclude that it is missing.
