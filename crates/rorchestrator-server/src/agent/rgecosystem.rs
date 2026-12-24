//! RGEcosystem (<https://github.com/RidTheWann/RGEcosystem>, MIT) for the agent: it tells the
//! model which computer, shell and tools it has, turns back commands that cannot work in that
//! shell before anybody is asked about them, and explains errors that come from the computer.
//!
//! `assets/rgecosystem` has copies of its rules, cards, guides and test cases, at 7cec404. To
//! bring them up to date, copy them again. What the plugin does with scripts is done here in
//! Rust. Nothing here permits a command: one that passes still goes through
//! [`super::tools::permit`]. Every problem lets the command through.

use super::tools;
use crate::api::system::process::{command, output, which};
use jsval::re;
use regex::{Regex, RegexBuilder};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;
use tokio::sync::OnceCell;

/// Its entry in the list of plugins; switched off there, all of it is off.
pub const ID: &str = "ROrchestrator:rgecosystem";
pub const NAME: &str = "RGEcosystem";
pub const VERSION: &str = "0.1.0";
pub const SKILL: &str = "rgecosystem:run-commands-for-this-os-and-shell";
pub const SKILL_TEXT: &str = include_str!("../../assets/rgecosystem/SKILL.md");
/// For the panel.
pub const ABOUT: &str = "Tells the agent which system, shell and tools this computer has, stops commands that cannot work in that shell, and explains errors that come from the computer. Built into ROrchestrator.";
pub const ABOUT_SKILL: &str = "The right commands for the shell of this computer, and what its error messages mean.";

const ALLOW: &str = "rgecosystem:allow";
const MAX_COMMAND: usize = 20_000;

macro_rules! asset {
    ($path:literal) => {
        include_str!(concat!("../../assets/rgecosystem/", $path))
    };
}

struct Rule {
    id: &'static str,
    /// Kinds of shells it is for.
    scope: Vec<&'static str>,
    /// A program that has to be absent.
    without: Option<&'static str>,
    /// Looks at the command as it was written, with quoted text.
    raw: bool,
    find: Regex,
    unless: Option<Regex>,
    text: &'static str,
}

/// The patterns are written for awk. `@C` is where a command can start, `@S` the same but
/// only after a separator, and `@E` the end of a word.
fn pattern(text: &str) -> Option<Regex> {
    let text = text
        .replace("@C", r"(^[ \t]*|[;&|({`\n][ \t]*|(^|[ \t;\n])(then|do|else)[ \t]+)")
        .replace("@S", r"(^[ \t]*|[;&|\n][ \t]*)")
        .replace("@E", r"([ \t;|&)}\n]|$)")
        .replace("[^[]", r"[^\[]");
    RegexBuilder::new(&text).dot_matches_new_line(true).build().ok()
}

fn rows(table: &'static str) -> impl Iterator<Item = Vec<&'static str>> {
    table.lines().filter(|l| !l.is_empty() && !l.starts_with('#')).map(|l| l.split('\t').collect())
}

static GUARD: LazyLock<Vec<Rule>> = LazyLock::new(|| {
    let rule = |r: Vec<&'static str>| {
        let [id, scope, needs, on, find, unless, text] = r[..] else { return None };
        Some(Rule {
            id,
            scope: scope.split(',').collect(),
            without: needs.strip_prefix("missing:"),
            raw: on == "raw",
            find: pattern(find)?,
            unless: if unless == "-" { None } else { Some(pattern(unless)?) },
            text,
        })
    };
    rows(asset!("guard.tsv")).filter_map(rule).collect()
});

static HINTS: LazyLock<Vec<Rule>> = LazyLock::new(|| {
    let rule = |r: Vec<&'static str>| {
        // The third column is about shells that hide their errors, which are not used here.
        let [id, scope, _, find, text] = r[..] else { return None };
        Some(Rule { id, scope: scope.split(',').collect(), without: None, raw: true, find: pattern(find)?, unless: None, text })
    };
    rows(asset!("hints.tsv")).filter_map(rule).collect()
});

/// The shell that runs the commands.
#[derive(Default)]
struct Shell {
    /// What it is, in the words of the rules: `ps`, `ps51`, `posix`, `bsd` and so on.
    kinds: Vec<&'static str>,
    /// Programs that rules ask about and that are not there.
    absent: Vec<&'static str>,
}

impl Shell {
    fn is(&self, kind: &str) -> bool {
        self.kinds.contains(&kind)
    }

    fn has(&self, rule: &Rule) -> bool {
        rule.scope.iter().any(|s| *s == "any" || self.is(s)) && rule.without.is_none_or(|p| self.absent.contains(&p))
    }

    /// Rules that say the command cannot work.
    fn problems(&self, command: &str) -> Vec<&'static Rule> {
        if command.len() > MAX_COMMAND || command.contains(ALLOW) {
            return Vec::new();
        }
        let raw = command.replace('\r', "");
        let code = if self.is("ps") { without_quotes_ps(&raw) } else { without_quotes_sh(&raw) };
        let hit = |r: &&Rule| {
            let text = if r.raw { &raw } else { &code };
            self.has(r) && r.find.is_match(text) && !r.unless.as_ref().is_some_and(|u| u.is_match(text))
        };
        GUARD.iter().filter(hit).take(3).collect()
    }

    /// Rules that explain the output of a command that failed.
    fn reasons(&self, output: &str) -> Vec<&'static Rule> {
        let mut found: Vec<&Rule> = Vec::new();
        for rule in HINTS.iter().filter(|r| self.has(r) && r.find.is_match(output)) {
            // "Not on PATH" adds nothing to a better reason.
            if found.len() < 2 && (rule.id != "ps-not-found" || found.is_empty()) {
                found.push(rule);
            }
        }
        found
    }
}

// ---- quoted text is data: a commit message about "a && b" is no command ----

/// Whether a `#` after `out` starts a comment.
fn starts_word(out: &str) -> bool {
    out.is_empty() || out.ends_with([' ', '\t', '\n', ';', '(', '|', '&', '{'])
}

/// Where the text ends whose first quote was just read. `doubled`: two quotes are one in the text.
fn end_of_quote(text: &str, quote: u8, escape: Option<u8>, doubled: bool) -> Option<usize> {
    let (bytes, mut at, mut end) = (text.as_bytes(), 0, None);
    while at < bytes.len() {
        if Some(bytes[at]) == escape {
            at += 2;
        } else if bytes[at] != quote {
            at += 1;
        } else {
            end = Some(at);
            if !doubled || bytes.get(at + 1) != Some(&quote) {
                break;
            }
            at += 2;
        }
    }
    end
}

/// Puts `Q` in place of the quoted text at the start of `rest`. `None`: the quote never ends.
fn skip_quoted<'a>(out: &mut String, rest: &'a str, quote: u8, escape: Option<u8>, doubled: bool) -> Option<&'a str> {
    let (mark, end) = (char::from(quote), end_of_quote(rest, quote, escape, doubled));
    out.push(mark);
    if end != Some(0) {
        out.push('Q');
    }
    out.extend(end.map(|_| mark));
    end.map(|end| &rest[end + 1..])
}

/// The character after an escape is no syntax; an escaped line end joins two lines.
fn skip_escaped<'a>(out: &mut String, rest: &'a str, mark: &str) -> &'a str {
    let mut chars = rest.chars();
    out.push_str(if chars.next() == Some('\n') { " " } else { mark });
    chars.as_str()
}

fn skip_comment<'a>(out: &mut String, rest: &'a str) -> &'a str {
    if !starts_word(out) {
        out.push('#');
        return rest;
    }
    rest.find('\n').map_or("", |end| &rest[end..])
}

fn without_quotes_sh(command: &str) -> String {
    let (mut out, mut rest, mut heredoc) = (String::new(), command, String::new());
    while let Some(at) = rest.find(['\'', '"', '\\', '#', '\n', '<']) {
        out += &rest[..at];
        let mark = rest.as_bytes()[at];
        rest = &rest[at + 1..];
        match mark {
            b'\'' | b'"' => match skip_quoted(&mut out, rest, mark, (mark == b'"').then_some(b'\\'), false) {
                Some(after) => rest = after,
                None => return out,
            },
            b'\\' => rest = skip_escaped(&mut out, rest, "\\Q"),
            b'#' => rest = skip_comment(&mut out, rest),
            b'\n' => {
                out.push('\n');
                while !heredoc.is_empty() && !rest.is_empty() {
                    let (line, after) = rest.split_once('\n').unwrap_or((rest, ""));
                    if line.trim_start_matches('\t') == heredoc {
                        heredoc.clear();
                    }
                    rest = after;
                }
                heredoc.clear();
            }
            _ => match rest.strip_prefix('<') {
                None => out.push('<'),
                Some(after) if after.starts_with('<') => {
                    out += "<<<";
                    rest = &after[1..];
                }
                Some(after) => {
                    out += "<<";
                    rest = after;
                    if let Some(m) = re!(r#"^-?[ \t]*['"\\]?([A-Za-z0-9_]+)['"]?"#).exec(after) {
                        out.push('H');
                        heredoc = m.s(1).to_string();
                        rest = &after[m.end()..];
                    }
                }
            },
        }
    }
    out + rest
}

fn without_quotes_ps(command: &str) -> String {
    let (mut out, mut rest) = (String::new(), command);
    while let Some(at) = rest.find(['@', '<', '\'', '"', '`', '#']) {
        out += &rest[..at];
        let mark = rest.as_bytes()[at];
        rest = &rest[at + 1..];
        match mark {
            b'@' => match re!(r#"^(['"])[ \t]*(?=\n)"#).exec(rest) {
                None => out.push('@'),
                Some(m) => {
                    out += "'Q";
                    let end = format!("\n{}@", m.s(1));
                    let Some(at) = rest.find(&end) else { return out };
                    out.push('\'');
                    rest = &rest[at + end.len()..];
                }
            },
            b'<' if rest.starts_with('#') => rest = rest.find("#>").map_or("", |end| &rest[end + 2..]),
            b'<' => out.push('<'),
            b'\'' | b'"' => match skip_quoted(&mut out, rest, mark, (mark == b'"').then_some(b'`'), true) {
                Some(after) => rest = after,
                None => return out,
            },
            b'`' => rest = skip_escaped(&mut out, rest, "Q"),
            _ => rest = skip_comment(&mut out, rest),
        }
    }
    out + rest
}

// ---- the computer ----

/// What does not change while the server runs.
struct Machine {
    system: String,
    shell: Shell,
    /// Its name and version.
    runs: String,
    cards: Vec<&'static str>,
}

fn path() -> String {
    std::env::var("PATH").unwrap_or_default()
}

/// Asks a program of the system about itself. Never one of the working folder.
async fn said(program: &str, args: &[&str]) -> String {
    let Some(file) = which(program, &path()) else { return String::new() };
    let mut c = command(file);
    c.args(args).current_dir(std::env::temp_dir());
    output(c, Duration::from_secs(5)).await.unwrap_or_default().trim().to_string()
}

async fn machine() -> &'static Machine {
    static MACHINE: OnceCell<Machine> = OnceCell::const_new();
    MACHINE.get_or_init(look).await
}

async fn look() -> Machine {
    let arch = std::env::consts::ARCH;
    if cfg!(windows) {
        let version = said("cmd", &["/d", "/c", "ver"]).await;
        let build = re!(r"\d+\.\d+\.(\d+)").exec(&version).and_then(|m| m.s(1).parse::<u32>().ok());
        let system = match build {
            Some(build) => format!("Windows {} (build {build}), native, {arch}", if build >= 22000 { 11 } else { 10 }),
            None => format!("Windows, native, {arch}"),
        };
        let seven = which("pwsh", &path()).is_some();
        let (kind, card) = if seven { ("ps7", asset!("cards/ps7.md")) } else { ("ps51", asset!("cards/ps51.md")) };
        let runs = if seven { "PowerShell 7 or later (pwsh)" } else { "Windows PowerShell 5.1" };
        return Machine { system, shell: Shell { kinds: vec!["ps", kind, "pswin"], absent: Vec::new() }, runs: runs.into(), cards: vec![card] };
    }

    let (mut kinds, mut cards) = (vec!["posix"], Vec::new());
    let wsl = std::fs::read_to_string("/proc/sys/kernel/osrelease").is_ok_and(|r| r.to_lowercase().contains("microsoft"));
    let system = if cfg!(target_os = "macos") {
        format!("macOS {}, {arch}", said("sw_vers", &["-productVersion"]).await)
    } else {
        let release = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
        let name = release.lines().find_map(|l| l.strip_prefix("PRETTY_NAME=")).map_or("Linux", |n| n.trim_matches('"'));
        format!("{name}{}, {arch}", if wsl { " in WSL" } else { "" })
    };
    let real = |file: &str| Path::new(file).canonicalize().ok().and_then(|f| Some(f.file_name()?.to_string_lossy().into_owned())).unwrap_or_default();
    let runs = if tools::shell_name() == "bash" {
        kinds.push("bash");
        cards.push(asset!("cards/pipe.md"));
        let version = said("bash", &["-c", "echo $BASH_VERSION"]).await;
        if version.starts_with("3.") {
            kinds.push("bash32");
            cards.push(asset!("cards/bash32.md"));
        }
        format!("bash {}", version.split('(').next().unwrap_or_default())
    } else {
        cards.push(asset!("cards/sh.md"));
        format!("sh ({})", real("/bin/sh"))
    };
    // Homebrew can put the GNU tools in front of those of macOS.
    if cfg!(target_os = "macos") && !said("sed", &["--version"]).await.contains("GNU sed") {
        kinds.push("bsd");
        cards.push(asset!("cards/bsd.md"));
    } else if which("ls", &path()).is_some_and(|ls| real(&ls) == "busybox") {
        kinds.push("busybox");
        cards.push(asset!("cards/busybox.md"));
    }
    if wsl {
        cards.push(asset!("cards/wsl.md"));
    }
    let absent = ["nproc", "timeout"].into_iter().filter(|p| which(p, &path()).is_none()).collect();
    Machine { system, shell: Shell { kinds, absent }, runs, cards }
}

/// Shortcuts to the Microsoft Store are not programs, except for PowerShell.
fn is_installed(name: &str, path: &str) -> bool {
    which(name, path).is_some_and(|file| name == "pwsh" || !file.contains("WindowsApps"))
}

fn points(card: &str) -> String {
    card.lines().filter(|l| !l.trim().is_empty()).map(|l| format!("  {l}\n")).collect()
}

/// The nearest folder with the files of a project, up to the top of the repository.
fn project_folder(folder: &Path) -> Option<PathBuf> {
    const KNOWN: [&str; 10] =
        ["Cargo.toml", "package.json", "pyproject.toml", "go.mod", "pom.xml", "build.gradle", "build.gradle.kts", "CMakeLists.txt", "pubspec.yaml", "composer.json"];
    for dir in folder.ancestors() {
        if KNOWN.iter().any(|f| dir.join(f).is_file()) || is_dotnet(dir) {
            return Some(dir.into());
        }
        if dir.join(".git").exists() {
            break;
        }
    }
    None
}

fn is_dotnet(dir: &Path) -> bool {
    let kind = |e: std::fs::DirEntry| e.path().extension().is_some_and(|x| ["sln", "slnx", "csproj"].iter().any(|k| x == *k));
    std::fs::read_dir(dir).into_iter().flatten().flatten().any(kind)
}

/// How the project in `folder` is built. Only looks at which files there are: the folder may
/// come from a stranger, so none of its tools is started and none of its text is repeated.
fn project(folder: &Path) -> String {
    let Some(dir) = project_folder(folder) else { return String::new() };
    let has = |f: &str| dir.join(f).exists();
    let first = |list: &[(&str, &'static str)], other: &'static str| list.iter().find(|(f, _)| has(f)).map_or(other, |(_, name)| name);
    let windows = cfg!(windows);
    let mut out = String::new();
    if has("Cargo.toml") {
        out += "Project: Rust (Cargo.toml).\n";
        out += &points(asset!("cards/rust.md"));
        if has("rust-toolchain.toml") || has("rust-toolchain") {
            out += "  - The toolchain is pinned by the rust-toolchain file; leave it as it is.\n";
        }
        if has(".config/nextest.toml") {
            out += "  - Tests run with: cargo nextest run\n";
        }
    }
    if has("package.json") {
        let manager = first(&[("bun.lock", "bun"), ("bun.lockb", "bun"), ("yarn.lock", "yarn"), ("pnpm-lock.yaml", "pnpm")], "npm");
        out += &format!("Project: Node (package.json). Package manager: {manager}. Run scripts with: {manager} run NAME\n");
        if windows {
            out += "  - From PowerShell call npm.cmd and npx.cmd, so that script policy and -- arguments do not get in the way.\n";
        }
    }
    if has("pyproject.toml") || has("requirements.txt") {
        out += &format!("Project: Python. Run things with: {}\n", first(&[("uv.lock", "uv run"), ("poetry.lock", "poetry run")], "the project's virtual environment"));
        if has(".venv") {
            out += if windows { "  - Interpreter: .venv\\Scripts\\python.exe\n" } else { "  - Interpreter: .venv/bin/python\n" };
        }
    }
    if has("go.mod") {
        out += "Project: Go (go.mod). Use go build ./..., go test ./..., go run .\n";
    }
    if has("gradlew") {
        out += if windows { "Project: Gradle. Use the wrapper: .\\gradlew.bat TASK\n" } else { "Project: Gradle. Use the wrapper: ./gradlew TASK\n" };
    } else if has("pom.xml") {
        let maven = if !has("mvnw") { "mvn" } else if windows { ".\\mvnw.cmd" } else { "./mvnw" };
        out += &format!("Project: Maven. Use {maven} GOAL\n");
    }
    if is_dotnet(&dir) {
        out += "Project: .NET. Use dotnet build, dotnet test, dotnet run\n";
    }
    if has("CMakeLists.txt") {
        out += "Project: CMake. Use cmake -S . -B build, cmake --build build, ctest --test-dir build\n";
    }
    let tasks = ["justfile", "Makefile", "Taskfile.yml", "mise.toml", ".tool-versions", ".devcontainer/devcontainer.json", "flake.nix"];
    let tasks: Vec<&str> = tasks.into_iter().filter(|f| has(f)).collect();
    if !tasks.is_empty() {
        out += &format!("Project commands and tool versions are defined in: {}\n", tasks.join(" "));
    }
    out
}

/// The help for one turn of the agent.
pub struct Help {
    /// What the model is told at the start.
    pub card: String,
    shell: &'static Shell,
}

impl Help {
    /// `skill`: the model can load [`SKILL`].
    pub async fn new(folder: &Path, skill: bool) -> Self {
        let (machine, folder) = (machine().await, folder.to_path_buf());
        // Looks into every folder of PATH.
        let found = tokio::task::spawn_blocking(move || {
            let path = path();
            let there = |names: &[&'static str], wanted: bool| names.iter().copied().filter(|n| is_installed(n, &path) == wanted).collect::<Vec<_>>().join(" ");
            let (known, missed): (&[&str], &[&str]) = if cfg!(windows) {
                (&["git", "rg", "cargo", "node", "python", "py", "uv", "pnpm", "bun", "just", "make", "jq", "docker", "gh"], &["rg", "jq", "make", "python3"])
            } else {
                (&["git", "rg", "fd", "jq", "cargo", "node", "python3", "uv", "pnpm", "bun", "just", "make", "docker", "gh", "curl", "wget"], &["rg", "jq", "python3"])
            };
            (there(known, true), there(missed, false), project(&folder))
        });
        let (installed, missing, project) = found.await.unwrap_or_default();
        let mut card = format!("Facts about this machine, detected by {NAME}:\nOS: {}\nrun_command: runs {}.\n", machine.system, machine.runs);
        card.extend(machine.cards.iter().map(|c| points(c)));
        card += &format!("Installed: {installed}\n");
        if !missing.is_empty() {
            card += &format!("Not installed: {missing}\n");
        }
        card += &project;
        if skill {
            card += &format!("Full command tables for this shell: skill {SKILL}.\n");
        }
        Self { card, shell: &machine.shell }
    }

    /// Why a command cannot work here, and what to send instead.
    pub fn refusal(&self, command: &str) -> Option<String> {
        let problems = self.shell.problems(command);
        let list: String = problems.iter().map(|r| format!("\n- {}", r.text)).collect();
        (!list.is_empty()).then(|| {
            format!("Not run: this command does not fit the shell it would run in.{list}\nSend the corrected command. If the original really is right here, add the comment # {ALLOW} to it.")
        })
    }

    /// What the output of a failed command says about this computer.
    pub fn explain(&self, output: &str) -> Option<String> {
        let reasons: Vec<&str> = self.shell.reasons(output).iter().map(|r| r.text).collect();
        (!reasons.is_empty()).then(|| format!("About that error: {}", reasons.join("\n")))
    }
}

/// The skill with the guides for this system, which the plugin has in files of their own.
pub fn skill() -> String {
    let own: &[(&str, &str)] = if cfg!(windows) {
        &[("powershell", asset!("guides/powershell.md")), ("cmd", asset!("guides/cmd.md")), ("git-bash-and-wsl", asset!("guides/git-bash-and-wsl.md"))]
    } else if cfg!(target_os = "macos") {
        &[("macos-and-zsh", asset!("guides/macos-and-zsh.md"))]
    } else {
        &[("linux-variants", asset!("guides/linux-variants.md")), ("git-bash-and-wsl", asset!("guides/git-bash-and-wsl.md"))]
    };
    let all = [("rust", asset!("guides/rust.md")), ("other-toolchains", asset!("guides/other-toolchains.md")), ("error-fixes", asset!("guides/error-fixes.md"))];
    let guides: String = own.iter().chain(&all).map(|(name, text)| format!("\n\n<file name=\"references/{name}.md\">\n{}\n</file>", text.trim())).collect();
    format!("<skill name=\"{SKILL}\">\n{}\n</skill>\nThe guides for this system follow. There are no scripts to run.{guides}", super::extensions::front(SKILL_TEXT).1.trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The profiles of the tests of RGEcosystem.
    fn shell(profile: &str) -> Shell {
        let (kinds, absent): (&[&str], &[&str]) = match profile {
            "ps51" => (&["ps", "ps51", "pswin"], &[]),
            "ps7" => (&["ps", "ps7", "pswin"], &[]),
            "gitbash" => (&["posix", "bash", "gitbash"], &[]),
            "macos" => (&["posix", "zsh", "zsheq", "bsd"], &["nproc", "timeout"]),
            "macos-claude" => (&["posix", "zsh", "bsd"], &["nproc", "timeout"]),
            "macos-gnu" => (&["posix", "zsh", "zsheq"], &[]),
            "macos-bash" => (&["posix", "bash", "bash32", "bsd"], &["nproc", "timeout"]),
            "linux" => (&["posix", "bash"], &[]),
            _ => panic!("{profile}"),
        };
        let own = |list: &[&str]| list.iter().map(|s| &*Box::leak(s.to_string().into_boxed_str())).collect();
        Shell { kinds: own(kinds), absent: own(absent) }
    }

    /// The cases are written like JSON strings, but with plain quotes.
    fn text(case: &str) -> String {
        case.replace("\\\\", "\0").replace("\\n", "\n").replace("\\t", "\t").replace('\0', "\\")
    }

    fn ids(rules: &[&Rule]) -> String {
        if rules.is_empty() { "-".into() } else { rules.iter().map(|r| r.id).collect::<Vec<_>>().join(",") }
    }

    #[test]
    fn every_rule_is_read() {
        assert_eq!(GUARD.len(), rows(asset!("guard.tsv")).count());
        assert_eq!(HINTS.len(), rows(asset!("hints.tsv")).count());
    }

    #[test]
    fn commands_that_cannot_work_are_found() {
        let mut wrong = Vec::new();
        for case in rows(asset!("tests/guard-cases.tsv")) {
            let [profile, expected, command] = case[..] else { panic!("{case:?}") };
            let found = ids(&shell(profile).problems(&text(command)));
            if found != expected {
                wrong.push(format!("[{profile}] {command}: {found}, not {expected}"));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    #[test]
    fn errors_of_the_computer_are_explained() {
        for case in rows(asset!("tests/hint-cases.tsv")) {
            let [profile, failed, expected, output] = case[..] else { panic!("{case:?}") };
            // Commands that went well are never asked about.
            if failed == "1" {
                assert_eq!(ids(&shell(profile).reasons(&text(output))), expected, "[{profile}] {output}");
            }
        }
    }

    #[test]
    fn quoted_text_is_no_command() {
        for (command, expected) in [
            ("echo 'a && b' && c", "echo 'Q' && c"), ("echo \"a \\\" && b\" # x && y\nz", "echo \"Q\" \nz"), ("cat <<EOF > f\na && b\nEOF\nc", "cat <<H > f\nc"),
            ("echo 'open && x", "echo 'Q"), ("a \\\n b '' \"\"", "a   b '' \"\""), ("cat <<< x < y; é#z", "cat <<< x < y; é#z"),
        ] {
            assert_eq!(without_quotes_sh(command), expected, "{command}");
        }
        for (command, expected) in [
            ("echo 'it''s && x' | b", "echo 'Q' | b"), ("echo \"a `\" && b\" ; c", "echo \"Q\" ; c"), ("$a = @'\nx && 'y'\n'@ | c", "$a = 'Q' | c"),
            ("a <# && #> b `é @{n=1}", "a  b Q @{n=1}"), ("echo \"\" && x", "echo \"\" && x"), ("@'\nopen", "'Q"),
        ] {
            assert_eq!(without_quotes_ps(command), expected, "{command}");
        }
    }

    #[tokio::test]
    async fn the_card_is_about_this_computer() {
        let dir = std::env::temp_dir().join(format!("ror-card-{}", jsval::env::uuid()));
        std::fs::create_dir_all(dir.join("web/src")).unwrap();
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        for file in ["Cargo.toml", "web/package.json", "web/pnpm-lock.yaml", "web/justfile"] {
            std::fs::write(dir.join(file), "").unwrap();
        }
        let help = Help::new(&dir, true).await;
        assert!(help.card.contains("Project: Rust") && !help.card.contains("Node") && help.card.contains(SKILL), "{}", help.card);
        // The nearest project, from a folder below it.
        let card = Help::new(&dir.join("web/src"), false).await.card;
        assert!(card.contains("Package manager: pnpm") && card.contains("defined in: justfile") && !card.contains("Rust") && !card.contains(SKILL), "{card}");
        let (wrong, fine) = if cfg!(windows) { ("ls -la /x 2>/dev/null", "Get-ChildItem") } else { ("Get-ChildItem -Force", "ls -la") };
        assert!(help.refusal(wrong).is_some_and(|r| r.starts_with("Not run") && r.contains("\n- ")) && help.refusal(fine).is_none());
        assert!(help.refusal(&format!("{wrong} # {ALLOW}")).is_none());
        assert!(help.explain("error: externally-managed-environment").is_some_and(|e| e.contains("virtual environment")) && help.explain("1 test failed").is_none());
        let system = if cfg!(windows) { "OS: Windows 1" } else if cfg!(target_os = "macos") { "OS: macOS " } else { "OS: " };
        assert!(help.card.contains(system) && help.card.contains("Installed: "), "{}", help.card);
        assert!(skill().contains("references/error-fixes.md\">") && !skill().contains("---\nname:"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
