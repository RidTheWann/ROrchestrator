# Rust projects

`cargo` behaves the same in every shell. Most failures come from the shell text around it, so keep that text to a minimum.

## Find out what the project uses

| Need | Command |
|---|---|
| Workspace, crates, binaries, target folder, edition | `cargo metadata --format-version 1 --no-deps` |
| Host and compiler version | `rustc -vV` |
| Toolchain in use, and why | `rustup show active-toolchain -v` |

| File | Meaning |
|---|---|
| `rust-toolchain.toml` | the toolchain is pinned; do not switch it |
| `.cargo/config.toml` | aliases, environment variables, default target, linker |
| `justfile`, `xtask/`, `Makefile.toml` | project commands: `just --list`, `cargo xtask`, `cargo make` |
| `.config/nextest.toml` | tests run with `cargo nextest run`; add `cargo test --doc` for doc tests |
| `deny.toml` | rules for new dependencies |

Run cargo from inside the project. With `--manifest-path` from another folder, the project's `.cargo/config.toml` is ignored.

## Commands that replace shell work

| Instead of | Use |
|---|---|
| `RUST_LOG=debug cargo run` | `cargo --config "env.RUST_LOG='debug'" run` |
| `RUST_BACKTRACE=1 cargo test` | `cargo --config "env.RUST_BACKTRACE='1'" test` |
| `cargo build 2>&1 \| grep error` | `cargo check -q --message-format short` |
| `cargo test 2>&1 \| tail -50` | `cargo test -q`, or one part: `cargo test -p CRATE NAME` |
| `cargo build && ./target/debug/app` | `cargo run --bin app -- ARGS` |
| `rm -rf target` | `cargo clean`, or `cargo clean -p CRATE` |
| `sed`/`echo >>` on `Cargo.toml` | `cargo add NAME -F feature`, `cargo remove NAME` |
| editing `Cargo.lock` | `cargo update NAME`, `cargo update NAME --precise 1.2.3` |
| `grep` in `Cargo.lock` | `cargo tree -i NAME`, `cargo tree -d` |
| `rustfmt src/main.rs` | `cargo fmt`, `cargo fmt --check` |
| `source ~/.cargo/env` on Windows | a new terminal; for this session: `$env:Path = "$env:USERPROFILE\.cargo\bin;$env:Path"` |

- The value in `--config "env.X='v'"` needs its inner quotes. A variable that is already set in the environment wins.
- cargo writes progress to stderr and exits with 101 on failure. Text on stderr is not a failure.
- Do not write paths such as `target/debug/deps` into scripts: the layout changed in cargo 1.100.

A good working loop: `cargo check -q --message-format short`, fix, `cargo test -q -p CRATE`, and at the end `cargo fmt --check`, `cargo clippy --all-targets`, `cargo test -q`.

## Settings that spare everyone the shell syntax

```toml
# .cargo/config.toml
[env]
RUST_BACKTRACE = "1"

[alias]
lint = "clippy --workspace --all-targets"
```

## Rust code that runs on every system

| Instead of | Write |
|---|---|
| `format!("{dir}/{file}")` | `Path::new(dir).join(file)` |
| `"/tmp/x"` | `std::env::temp_dir().join("x")` |
| `env::var("HOME")` | `std::env::home_dir()` |
| `/dev/null` | `Stdio::null()` |
| `Command::new("sh").arg("-c")` | start the program directly |
| `Command::new("rm")`, `"cp"`, `"echo"` | `std::fs` |
| `"target/debug/app"` in tests | `env!("CARGO_BIN_EXE_app")` |

Use `#[cfg(windows)]` and `#[cfg(unix)]` for code that differs. Add a Windows-only dependency with `cargo add NAME --target "cfg(windows)"`.

## Problems with the machine

Tell the user what is missing and ask before installing. Do not delete files, turn off antivirus or change the toolchain to get past these.

| Message | Meaning |
|---|---|
| `linker 'link.exe' not found` | Visual Studio Build Tools with "Desktop development with C++" are missing |
| `link: extra operand` | Git's `link` ran instead of Microsoft's. Check the Build Tools first, then build from PowerShell |
| `Access is denied. (os error 5)` on an `.exe` in `target` | the program is still running; stop the one you started, or use `--target-dir` |
| `os error 4551` | Smart App Control blocks it; only the user can decide |
| `linker 'cc' not found` | Debian/Ubuntu `build-essential`, Fedora `gcc`, Alpine `build-base`, macOS `xcode-select --install` |
| OpenSSL not found | Debian/Ubuntu `libssl-dev pkg-config`, Fedora `openssl-devel`, Alpine `openssl-dev`; on Windows prefer the `rustls` feature |
| `libclang` not found | LLVM is missing; then set `LIBCLANG_PATH` |
