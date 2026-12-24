# Other project toolchains

The lock file or wrapper names the tool. Use the project's own launcher instead of a global one.

| Project | Signs | Use | Windows notes |
|---|---|---|---|
| Node | `package-lock.json` npm, `pnpm-lock.yaml` pnpm, `yarn.lock` Yarn, `bun.lock` Bun | that manager: `npm ci`, `pnpm install`, `pnpm run NAME` | from PowerShell call `npm.cmd`, `npx.cmd` |
| Python | `uv.lock`, `poetry.lock`, `.venv` | `uv run X`, `poetry run X`, or the venv's own python | `.venv\Scripts\python.exe` instead of `source .venv/bin/activate`; `py` or `python`, not `python3` |
| Go | `go.mod` | `go build ./...`, `go test ./...`, `go run .` | `$env:GOOS='linux'; go build; Remove-Item Env:GOOS` |
| Java, Kotlin | `gradlew`, `mvnw` | `./gradlew build`, `./mvnw test` | `.\gradlew.bat build`, `.\mvnw.cmd test` |
| .NET | `*.sln`, `*.csproj`, `global.json` | `dotnet build`, `dotnet test`, `dotnet run` | the same |
| C, C++ | `CMakeLists.txt`, `CMakePresets.json` | `cmake --preset P`, `cmake --build build`, `ctest --test-dir build` | the same; `cl.exe` needs a developer prompt |
| PHP | `composer.json` | `composer install`, `composer run NAME` | `vendor\bin\phpunit` |
| Flutter | `pubspec.yaml`, `.fvmrc` | `flutter test`, or `fvm flutter test` when pinned | iOS builds need a Mac |

- If two lock files exist, `packageManager` in `package.json` decides, then the CI file. Do not create a second lock file.
- npm scripts run in `cmd` on Windows and `sh` elsewhere. `NODE_ENV=x cmd`, `rm -rf` and single quotes in `package.json` break on Windows. `&&` is fine. A small `node script.mjs` works everywhere.
- Calling the interpreter inside `.venv` needs no activation, which suits shells that forget everything between commands.

## Where the right commands are written down

Read these before inventing a command: `AGENTS.md`, `justfile` (`just --list`), `Makefile`, `Taskfile.yml`, `package.json` scripts, `mise.toml` (`mise tasks`), `.github/workflows/*.yml`.

A command in a Linux CI job or a Dockerfile proves the program and its arguments, not the shell syntax. Keep `cargo test --workspace --locked`; rewrite `RUSTFLAGS=... cargo ...` for your shell.
