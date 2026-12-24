//! The files of other programs: reading and writing them, and finding their
//! binaries. Errors carry the text Node gives them, as some routes return it.

use super::config::{is_blank, type_error, unreadable};
use super::{Result, Thrown};
use jsval::re;
use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::path::{Component, Path, PathBuf};

/// `os.homedir()`
pub fn home() -> PathBuf {
    std::env::home_dir().unwrap_or_default()
}

/// `path.join(base, path)`: `..` is resolved in the text, not on disk.
pub fn join(base: impl AsRef<Path>, path: &str) -> PathBuf {
    let mut out = PathBuf::new();
    for part in base.as_ref().join(path.trim_start_matches('/')).components() {
        match part {
            Component::ParentDir if matches!(out.components().next_back(), Some(Component::Normal(_))) => {
                out.pop();
            }
            Component::ParentDir if out.has_root() => {}
            part => out.push(part),
        }
    }
    out
}

/// `process.env.XDG_CONFIG_HOME || ~/.config`
pub fn xdg_config() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()).map_or_else(|| join(home(), ".config"), PathBuf::from)
}

pub fn exists(path: &Path) -> bool {
    path.exists()
}

fn thrown(e: &io::Error, what: &str) -> Thrown {
    let (code, text) = match e.kind() {
        ErrorKind::NotFound => ("ENOENT", "no such file or directory"),
        ErrorKind::PermissionDenied if e.raw_os_error() == Some(1) => ("EPERM", "operation not permitted"),
        ErrorKind::PermissionDenied => ("EACCES", "permission denied"),
        ErrorKind::AlreadyExists => ("EEXIST", "file already exists"),
        ErrorKind::NotADirectory => ("ENOTDIR", "not a directory"),
        ErrorKind::IsADirectory => ("EISDIR", "illegal operation on a directory"),
        ErrorKind::ReadOnlyFilesystem => ("EROFS", "read-only file system"),
        ErrorKind::StorageFull => ("ENOSPC", "no space left on device"),
        _ => ("UNKNOWN", "unknown error"),
    };
    Thrown { code, message: format!("{code}: {text}, {what}") }
}

fn at(call: &str, path: &Path) -> String {
    format!("{call} '{}'", path.display())
}

/// `fs.readFile(path, "utf-8")`
pub fn read(path: &Path) -> Result<String> {
    match fs::read(path) {
        Ok(bytes) => String::from_utf8(bytes).map_err(|_| unreadable(path, "is not saved as UTF-8 text")),
        Err(e) if e.kind() == ErrorKind::IsADirectory => Err(thrown(&e, "read")),
        Err(e) => Err(thrown(&e, &at("open", path))),
    }
}

/// The same, with `None` for a file that is not there.
pub fn read_if_any(path: &Path) -> Result<Option<String>> {
    match read(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.code == "ENOENT" => Ok(None),
        Err(e) => Err(e),
    }
}

/// `fs.mkdir(path, { recursive: true })`
pub fn make_dir(path: &Path) -> Result<()> {
    fs::create_dir_all(path).map_err(|e| thrown(&e, &at("mkdir", path)))
}

/// `fs.unlink(path)`
pub fn unlink(path: &Path) -> Result<()> {
    fs::remove_file(path).map_err(|e| thrown(&e, &at("unlink", path)))
}

/// `fs.rm(path, { force: true })`
pub fn remove(path: &Path) -> Result<()> {
    match unlink(path) {
        Err(e) if e.code != "ENOENT" => Err(e),
        _ => Ok(()),
    }
}

/// `fs.writeFile(path, text)`, except that a file which is already there is
/// replaced in one step: the JS empties it first, and a crash or a full disk at
/// that point costs the user their settings.
pub fn write(path: &Path, text: &str) -> Result<()> {
    // Never let a caller's fallback to an empty document overwrite a
    // configuration that the corresponding parser did not understand.
    if let Some(previous) = read_if_any(path)? {
        let why = match path.extension().and_then(|s| s.to_str()) {
            _ if is_blank(&previous) => None,
            Some("json" | "jsonc") => match super::config::parse(&previous) {
                Ok(v) if v.is_object() || v.is_array() => None,
                Ok(_) => Some("does not hold settings".to_string()),
                Err(e) => Some(e.message),
            },
            Some("yaml" | "yml") => {
                let known = serde_yaml_ng::from_str::<serde_yaml_ng::Value>(&previous).is_ok_and(|v| v.is_mapping());
                (!known).then(|| "is not valid YAML".into())
            }
            Some("toml") => super::toml::parse(&previous).err().map(|e| e.message),
            _ => None,
        };
        if let Some(why) = why {
            return Err(unreadable(path, &why));
        }
    }
    // Fails for a read-only file as in the JS, though it could be replaced.
    let old = match OpenOptions::new().write(true).open(path) {
        Ok(old) => Some(old),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => return Err(thrown(&e, &at("open", path))),
    };
    if let Some((mut file, temp, target)) = old.and_then(|old| copy_of(path, &old)) {
        let written = file.write_all(text.as_bytes()).and_then(|()| file.sync_all());
        let done = written.is_ok() && fs::rename(&temp, target).is_ok();
        if !done {
            let _ = fs::remove_file(&temp);
        }
        // The disk is full: the old file is still whole and stays.
        written.map_err(|e| thrown(&e, "write"))?;
        if done {
            return Ok(());
        }
    }
    // Never truncate a config when staging/replacing it failed. A new file
    // may contain a bearer token and must start out private.
    let mut create = OpenOptions::new();
    create.create_new(true).write(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut create, 0o600);
    let mut file = create.open(path).map_err(|e| thrown(&e, &at("open", path)))?;
    file.write_all(text.as_bytes()).and_then(|_| file.sync_all()).map_err(|e| thrown(&e, "write"))
}

/// An empty file with the owner and permissions of `old` beside it, its path
/// and the path to rename it to. `None` where only writing in place keeps what
/// the path is: a device, one of several hard links, a file in a directory of
/// someone else.
fn copy_of(path: &Path, old: &fs::File) -> Option<(fs::File, PathBuf, PathBuf)> {
    let meta = old.metadata().ok().filter(fs::Metadata::is_file)?;
    // The file behind a symbolic link, so that the link stays.
    let path = fs::canonicalize(path).ok()?;
    let (dir, name) = (path.parent()?, path.file_name()?);
    let temp = dir.join(format!(".{}.{}.tmp", name.to_string_lossy(), jsval::env::uuid()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let file = options.open(&temp).ok()?;
    if same_owner(&file, &meta).and_then(|()| file.set_permissions(meta.permissions())).is_err() {
        let _ = fs::remove_file(&temp);
        return None;
    }
    Some((file, temp, path))
}

#[cfg(unix)]
fn same_owner(file: &fs::File, old: &fs::Metadata) -> io::Result<()> {
    use std::os::unix::fs::{MetadataExt, fchown};
    let new = file.metadata()?;
    if old.nlink() > 1 {
        return Err(ErrorKind::Unsupported.into());
    }
    if (new.uid(), new.gid()) == (old.uid(), old.gid()) {
        return Ok(());
    }
    fchown(file, Some(old.uid()), Some(old.gid()))
}

#[cfg(not(unix))]
fn same_owner(_: &fs::File, _: &fs::Metadata) -> io::Result<()> {
    Ok(())
}

/// The program `which name` finds (`where name` on Windows, where the JS also
/// looks in npm's global directory for most tools).
pub fn on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
    if cfg!(windows) {
        dirs.extend(std::env::var_os("APPDATA").map(|dir| PathBuf::from(dir).join("npm")));
        let ends = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
        let names = ends.split(';').map(|end| format!("{name}{end}"));
        let names: Vec<String> = names.collect();
        return dirs.iter().flat_map(|dir| names.iter().map(|n| dir.join(n))).find(|p| p.is_file());
    }
    dirs.iter().map(|dir| dir.join(name)).find(|p| is_executable(p))
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

/// A tool counts as installed when its program or one of its files is there.
pub fn installed(name: &str, files: &[&Path]) -> bool {
    on_path(name).is_some() || files.iter().any(|f| exists(f))
}

/// `a.localeCompare(b)` for names in ASCII, by which the profiles are sorted.
pub fn locale_compare(a: &str, b: &str) -> std::cmp::Ordering {
    const ORDER: &str = " _-,;:!?.'\"()[]{}@*/\\&#%`^+<=>|~$0123456789abcdefghijklmnopqrstuvwxyz";
    let letters = |s: &str| -> Vec<usize> {
        s.chars().map(|c| ORDER.find(c.to_ascii_lowercase()).unwrap_or(ORDER.len() + c as usize)).collect()
    };
    // Lower case first, but only among names that are otherwise the same.
    letters(a).cmp(&letters(b)).then_with(|| b.cmp(a))
}

/// `text.replace(find, template)` with a string to look for: the first place,
/// and `$$`, `$&`, `` $` `` and `$'` in the template.
pub fn replace_text(text: &str, find: &str, template: &str) -> String {
    let Some((before, after)) = text.split_once(find) else { return text.to_string() };
    let new = re!(r"\$([$&`'])", "g").replace(template, |c| {
        match c.s(1) {
            "$" => "$",
            "&" => find,
            "`" => before,
            _ => after,
        }
        .to_string()
    });
    format!("{before}{new}{after}")
}

/// `value.trim()` and the like on something that may not be a string.
pub fn string<'a>(v: &'a jsval::Value, call: &str) -> Result<&'a str> {
    v.as_str().ok_or_else(|| type_error(&format!("{call} is not a function")))
}
