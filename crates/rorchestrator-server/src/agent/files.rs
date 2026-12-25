//! The working folder: what is inside it, what may be read, and what an edit changed.

use crate::api::system::process::{command, output, which};
use jsval::{Value, json, re};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

pub const MAX_FILES: usize = 20_000;
/// Made by tools, not by people. Used where git cannot tell.
const SKIPPED: [&str; 18] = [
    ".git", "node_modules", "target", "dist", "build", "out", ".next", ".nuxt", ".svelte-kit", ".venv", "venv", "__pycache__", ".cache",
    ".gradle", ".idea", "coverage", "vendor", "bin",
];

/// The path of a file as the agent names it: relative to the folder, with `/`.
pub fn shown(folder: &Path, path: &Path) -> String {
    path.strip_prefix(folder).unwrap_or(path).to_string_lossy().replace('\\', "/")
}

/// The file that `path` means, if it is inside `folder`, also after following links.
pub fn inside(folder: &Path, path: &str) -> Result<PathBuf, String> {
    let outside = || format!("{path} is outside the working folder");
    let mut full = PathBuf::new();
    for part in folder.join(path.trim()).components() {
        match part {
            Component::ParentDir => {
                if !full.pop() {
                    return Err(outside());
                }
            }
            Component::CurDir => {}
            // On Windows `name:stream` is another file than the one that is shown.
            Component::Normal(name) if cfg!(windows) && name.to_string_lossy().contains(':') => return Err(outside()),
            part => full.push(part),
        }
    }
    let root = folder.canonicalize().map_err(|e| format!("The working folder cannot be opened: {e}"))?;
    let mut there = full.as_path();
    let real = loop {
        match there.canonicalize() {
            Ok(real) => break real,
            Err(_) => there = there.parent().ok_or_else(outside)?,
        }
    };
    // A link that points nowhere would be created at its target.
    if there != full && std::fs::symlink_metadata(&full).is_ok() {
        return Err(outside());
    }
    if real.starts_with(&root) { Ok(full) } else { Err(outside()) }
}

/// Likely holds passwords or keys, which reading would send to the model's provider.
pub fn is_secret(path: &str) -> bool {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path).to_lowercase();
    if re!(r"^\.env\.(example|sample|template|dist)$").test(&name) {
        return false;
    }
    re!(r"^\.env(\..+)?$|\.(pem|key|pfx|p12|jks|keystore|kdbx)$|^id_(rsa|dsa|ecdsa|ed25519)$|^\.(npmrc|netrc|pypirc|pgpass|git-credentials)$|^(credentials|secrets?|service-?account.*)(\.(json|ya?ml|toml|txt))?$")
        .test(&name)
}

/// Decides how git, an editor or an agent behaves: running code can hide here.
pub fn is_protected(path: &str) -> bool {
    is_secret(path)
        || re!(r"(^|/)(\.git|\.claude|\.codex|\.gemini|\.cursor|\.vscode|\.idea|\.husky|\.agents)(/|$)|(^|/)\.mcp\.json$|(^|/)\.github/workflows/").test(&path.replace('\\', "/"))
}

/// Names to judge a file by: as it was written, and as it is on disk after links, short
/// names and the like.
pub fn names(folder: Option<&Path>, path: &str) -> Vec<String> {
    let real = folder.and_then(|f| inside(f, path).ok()?.canonicalize().ok().map(|p| shown(&f.canonicalize().unwrap_or_default(), &p)));
    std::iter::once(path.to_string()).chain(real).collect()
}

/// Whether git may run without asking. Its settings can name programs, and in a folder
/// that came from somewhere else those are somebody else's.
pub fn is_calm_git(folder: &Path) -> bool {
    let config = std::fs::read_to_string(folder.join(".git/config")).unwrap_or_default();
    !config.is_empty() && !re!(r"\[\s*(filter|diff|include|includeif|alias|gpg|pager|merge|interactive|extensions)\b|fsmonitor|hookspath|sshcommand|external|textconv|editor|program", "i").test(&config)
}

/// The text of a file that is really in the folder.
pub fn read_here(folder: &Path, name: &str) -> Option<String> {
    let file = inside(folder, name).ok()?;
    if file.is_file() { read_text(&file).ok() } else { None }
}

/// Every file of the folder that is not ignored, sorted.
pub async fn list(folder: &Path) -> Vec<String> {
    if let Some(git) = which("git", &std::env::var("PATH").unwrap_or_default()) {
        let mut c = command(git);
        // A folder from somewhere else must not start the program its settings name.
        c.args(["-c", "core.fsmonitor=false", "-c", "core.quotepath=false", "ls-files", "-co", "--exclude-standard", "-z"]).current_dir(folder);
        if let Some(text) = output(c, Duration::from_secs(8)).await.filter(|t| !t.is_empty()) {
            // Git lists links too, which may lead out of the folder.
            let plain = |f: &&str| !f.is_empty() && std::fs::symlink_metadata(folder.join(f)).is_ok_and(|m| m.is_file());
            let mut files: Vec<String> = text.split('\0').filter(plain).take(MAX_FILES).map(str::to_string).collect();
            files.sort_unstable();
            files.dedup();
            return files;
        }
    }
    let root = folder.to_path_buf();
    tokio::task::spawn_blocking(move || walk(&root)).await.unwrap_or_default()
}

fn walk(root: &Path) -> Vec<String> {
    let (mut files, mut dirs) = (Vec::new(), vec![root.to_path_buf()]);
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            // A link is neither followed nor listed: it may lead out of the folder.
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_dir() && !SKIPPED.contains(&entry.file_name().to_string_lossy().as_ref()) {
                dirs.push(entry.path());
            } else if kind.is_file() {
                files.push(shown(root, &entry.path()));
            }
            if files.len() >= MAX_FILES {
                dirs.clear();
                break;
            }
        }
    }
    files.sort_unstable();
    files
}

/// `src/**/*.{ts,tsx}` as a pattern for whole paths. Without a `/` it is for names.
pub fn glob(pattern: &str) -> Result<regex::Regex, String> {
    let pattern = pattern.trim().trim_start_matches("./");
    let mut out = String::from(if pattern.contains('/') { "^" } else { "(^|/)" });
    let (mut chars, mut braces) = (pattern.chars().peekable(), 0);
    while let Some(c) = chars.next() {
        match c {
            '*' if chars.peek() == Some(&'*') => {
                chars.next();
                if chars.peek() == Some(&'/') {
                    chars.next();
                    out += "(.*/)?";
                } else {
                    out += ".*";
                }
            }
            '*' => out += "[^/]*",
            '?' => out += "[^/]",
            '{' => {
                braces += 1;
                out += "(";
            }
            '}' if braces > 0 => {
                braces -= 1;
                out += ")";
            }
            ',' if braces > 0 => out += "|",
            c => out += &regex::escape(c.encode_utf8(&mut [0; 4])),
        }
    }
    regex::Regex::new(&(out + "$")).map_err(|_| format!("Invalid pattern: {pattern}"))
}

/// The text of a file; an error for pictures, programs and the like.
pub fn read_text(path: &Path) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => "There is no such file".to_string(),
        _ => e.to_string(),
    })?;
    if bytes.iter().take(8000).any(|b| *b == 0) {
        return Err("This is a binary file".into());
    }
    Ok(String::from_utf8(bytes).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()))
}

/// The text of a file that will be written again: nothing in it may get lost.
pub fn read_exact(path: &Path) -> Result<String, String> {
    let text = read_text(path)?;
    let same = std::fs::read(path).is_ok_and(|b| b == text.as_bytes());
    if same { Ok(text) } else { Err("This file is not in UTF-8. Change it with a command.".into()) }
}

/// Writes next to the file and then replaces it, so that a crash leaves the old one.
pub fn write_text(path: &Path, text: &str) -> Result<(), String> {
    let fail = |e: std::io::Error| format!("Cannot write the file: {e}");
    let dir = path.parent().ok_or("Cannot write there")?;
    std::fs::create_dir_all(dir).map_err(fail)?;
    // Through a link, the file it points to; `inside` has checked where that is.
    let target = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let temp = target.with_file_name(format!(".{}.tmp", jsval::env::uuid()));
    std::fs::write(&temp, text).map_err(fail)?;
    if let Ok(meta) = std::fs::metadata(&target) {
        let _ = std::fs::set_permissions(&temp, meta.permissions());
    }
    std::fs::rename(&temp, &target).map_err(|e| {
        let _ = std::fs::remove_file(&temp);
        fail(e)
    })
}

const CONTEXT: usize = 3;
const MAX_SHOWN: usize = 600;

/// What changed, for people: `{add, del, hunks: [{a, b, lines: ["+x", "-y", " z"]}]}`.
pub fn diff(before: &str, after: &str) -> Value {
    let (a, b): (Vec<&str>, Vec<&str>) = (before.lines().collect(), after.lines().collect());
    let start = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let end = a[start..].iter().rev().zip(b[start..].iter().rev()).take_while(|(x, y)| x == y).count();
    let (old, new) = (&a[start..a.len() - end], &b[start..b.len() - end]);

    // Mark, line of `a`, line of `b`.
    let mut ops: Vec<(char, usize, usize)> = (0..start).map(|i| (' ', i, i)).collect();
    if old.len() * new.len() <= 4_000_000 {
        let width = new.len() + 1;
        let mut common = vec![0u32; (old.len() + 1) * width];
        for i in (0..old.len()).rev() {
            for j in (0..new.len()).rev() {
                common[i * width + j] = if old[i] == new[j] {
                    common[(i + 1) * width + j + 1] + 1
                } else {
                    common[(i + 1) * width + j].max(common[i * width + j + 1])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < old.len() || j < new.len() {
            if i < old.len() && j < new.len() && old[i] == new[j] {
                ops.push((' ', start + i, start + j));
                (i, j) = (i + 1, j + 1);
            } else if i < old.len() && (j == new.len() || common[(i + 1) * width + j] >= common[i * width + j + 1]) {
                ops.push(('-', start + i, start + j));
                i += 1;
            } else {
                ops.push(('+', start + i, start + j));
                j += 1;
            }
        }
    } else {
        ops.extend((0..old.len()).map(|i| ('-', start + i, start)));
        ops.extend((0..new.len()).map(|j| ('+', start + old.len(), start + j)));
    }
    ops.extend((0..end).map(|i| (' ', a.len() - end + i, b.len() - end + i)));

    let count = |mark: char| ops.iter().filter(|o| o.0 == mark).count();
    let (add, del) = (count('+'), count('-'));
    let changed: Vec<usize> = ops.iter().enumerate().filter(|(_, o)| o.0 != ' ').map(|(i, _)| i).collect();
    let (mut hunks, mut left, mut at) = (Vec::new(), MAX_SHOWN, 0);
    while let Some(&first) = changed.get(at) {
        let mut last = first;
        while let Some(&next) = changed.get(at).filter(|n| **n <= last + 2 * CONTEXT + 1) {
            last = next;
            at += 1;
        }
        let from = first.saturating_sub(CONTEXT);
        let span = &ops[from..(last + CONTEXT + 1).min(ops.len())];
        let lines: Vec<String> = span
            .iter()
            .take(left)
            .map(|(mark, i, j)| format!("{mark}{}", if *mark == '+' { b[*j] } else { a[*i] }))
            .collect();
        left -= lines.len();
        hunks.push(json!({"a": span[0].1 + 1, "b": span[0].2 + 1, "lines": lines}));
        if left == 0 {
            break;
        }
    }
    json!({"add": add, "del": del, "hunks": hunks, "cut": left == 0})
}

#[cfg(test)]
mod tests {
    use super::*;
    use jsval::Js;

    #[test]
    fn paths_stay_in_the_folder() {
        let root = std::env::temp_dir().join(format!("ror-files-{}", jsval::env::uuid()));
        let folder = root.join("work");
        std::fs::create_dir_all(folder.join("src")).unwrap();
        std::fs::write(root.join("secret.txt"), "x").unwrap();
        std::fs::write(folder.join("src/a.rs"), "x").unwrap();
        for ok in ["src/a.rs", "./src/../src/a.rs", "new/deep/file.txt", "."] {
            assert!(inside(&folder, ok).is_ok(), "{ok}");
        }
        assert!(inside(&folder, &folder.join("src/a.rs").to_string_lossy()).is_ok());
        for bad in ["../secret.txt", "src/../../secret.txt", "..", "/etc/passwd"] {
            assert!(inside(&folder, bad).is_err(), "{bad}");
        }
        assert!(inside(&folder, &root.join("work-other/x").to_string_lossy()).is_err());
        #[cfg(windows)]
        assert!(inside(&folder, "src/a.rs:hidden").is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&root, folder.join("up")).unwrap();
            std::os::unix::fs::symlink(root.join("none"), folder.join("dangling")).unwrap();
            assert!(inside(&folder, "up/secret.txt").is_err() && inside(&folder, "dangling").is_err());
        }
        assert_eq!(walk(&folder), ["src/a.rs"]);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn secrets_and_settings_are_known() {
        for name in [".env", "app/.env.local", "certs/server.key", "id_ed25519", "credentials.json", "secrets.yaml"] {
            assert!(is_secret(name), "{name}");
        }
        for name in [".env.example", "src/keyboard.ts", "environment.rs", "secretary.md"] {
            assert!(!is_secret(name), "{name}");
        }
        let dir = std::env::temp_dir().join(format!("ror-git-{}", jsval::env::uuid()));
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        for (config, calm) in [("[core]\n\tbare = false\n[remote \"origin\"]\n\turl = x\n", true), ("[core]\n\tfsmonitor = ./x\n", false), ("[Filter \"x\"]\n\tclean = ./x\n", false), ("", false)] {
            std::fs::write(dir.join(".git/config"), config).unwrap();
            assert_eq!(is_calm_git(&dir), calm, "{config}");
        }
        std::fs::write(dir.join(".env"), "x").unwrap();
        assert!(names(Some(&dir), "sub/../.env").iter().any(|n| n == ".env"));
        std::fs::remove_dir_all(dir).unwrap();
        assert!(is_protected(".git/hooks/pre-commit") && is_protected("a/.mcp.json") && !is_protected("src/git/mod.rs"));
    }

    #[test]
    fn globs() {
        let hit = |p: &str, s: &str| glob(p).unwrap().is_match(s);
        assert!(hit("*.rs", "src/a.rs") && hit("src/**/*.{ts,tsx}", "src/a/b.tsx") && hit("src/**/*.ts", "src/b.ts"));
        assert!(!hit("*.rs", "a.rst") && !hit("src/*.ts", "src/a/b.ts") && !hit("a.b", "axb"));
    }

    #[test]
    fn a_diff_shows_the_changed_lines_with_some_context() {
        let before: String = (1..=30).map(|i| format!("line {i}\n")).collect();
        let after = before.replace("line 3\n", "line three\n").replace("line 25\n", "").replace("line 26\n", "line 26\nnew\n");
        let d = diff(&before, &after);
        assert_eq!((d.at("add").as_u64(), d.at("del").as_u64()), (Some(2), Some(2)));
        let hunks = d.at("hunks").items();
        assert_eq!(hunks.len(), 2);
        assert_eq!(hunks[0].at("lines"), &json!([" line 1", " line 2", "-line 3", "+line three", " line 4", " line 5", " line 6"]));
        assert_eq!((hunks[1].at("a").as_u64(), hunks[1].at("b").as_u64()), (Some(22), Some(22)));
        assert_eq!(diff("", "a\nb").at("add"), &json!(2));
        assert_eq!(diff("same", "same").at("hunks"), &json!([]));
    }
}
