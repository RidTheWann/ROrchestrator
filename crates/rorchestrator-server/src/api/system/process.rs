//! Finding, starting, probing and ending the programs around the server.

use std::ffi::OsStr;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};
use tokio::sync::mpsc;
use tokio::time::timeout;

/// `os.platform()`
pub const PLATFORM: &str = if cfg!(windows) {
    "win32"
} else if cfg!(target_os = "macos") {
    "darwin"
} else {
    "linux"
};

/// A program without input or output, and without a console window on Windows.
pub fn command(program: impl AsRef<OsStr>) -> Command {
    let mut c = Command::new(program);
    c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    c.creation_flags(0x0800_0000);
    c
}

/// `detached: true`: a Ctrl-C in our terminal does not reach the program.
pub fn detach(c: &mut Command) {
    #[cfg(unix)]
    c.process_group(0);
    #[cfg(windows)]
    c.creation_flags(0x0800_0200);
}

/// `dirs` in front of our own `PATH`.
pub fn extended_path(dirs: &[&str]) -> String {
    let own = std::env::var("PATH").unwrap_or_default();
    let list: Vec<&str> = dirs.iter().copied().chain([own.as_str()]).filter(|d| !d.is_empty()).collect();
    list.join(if cfg!(windows) { ";" } else { ":" })
}

/// `which name` in the directories of `path`.
pub fn which(name: &str, path: &str) -> Option<String> {
    let names: &[&str] = if cfg!(windows) { &[".exe", ".cmd", ".bat"] } else { &[""] };
    std::env::split_paths(path)
        .filter(|dir| dir.is_absolute())
        .flat_map(|dir| names.iter().map(move |ext| dir.join(format!("{name}{ext}"))))
        .find(|file| is_executable(file))
        .map(|file| file.to_string_lossy().into_owned())
}

pub fn is_executable(file: &Path) -> bool {
    let Ok(meta) = file.metadata() else { return false };
    #[cfg(unix)]
    let runs = std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o111 != 0;
    #[cfg(not(unix))]
    let runs = true;
    meta.is_file() && runs
}

/// What the program printed, when it succeeds within `limit`.
pub async fn output(mut c: Command, limit: Duration) -> Option<String> {
    c.stdout(Stdio::piped()).kill_on_drop(true);
    let out = timeout(limit, c.output()).await.ok()?.ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Whether the program succeeds within `limit`.
pub async fn succeeds(mut c: Command, limit: Duration) -> bool {
    c.kill_on_drop(true);
    matches!(timeout(limit, c.status()).await, Ok(Ok(status)) if status.success())
}

pub enum Chunk {
    Out(String),
    Err(String),
}

impl Chunk {
    pub fn text(&self) -> &str {
        match self {
            Chunk::Out(s) | Chunk::Err(s) => s,
        }
    }
}

/// What the program writes. Its pipes are read to the end even when nobody
/// listens any more: a full or closed one would stop it.
pub fn chunks(child: &mut Child) -> mpsc::UnboundedReceiver<Chunk> {
    async fn pump(pipe: Option<impl AsyncRead + Unpin>, tx: mpsc::UnboundedSender<Chunk>, chunk: fn(String) -> Chunk) {
        let Some(mut pipe) = pipe else { return };
        let mut buf = vec![0; 65536];
        while let Ok(n @ 1..) = pipe.read(&mut buf).await {
            let _ = tx.send(chunk(String::from_utf8_lossy(buf.get(..n).unwrap_or_default()).into_owned()));
        }
    }
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(pump(child.stdout.take(), tx.clone(), Chunk::Out));
    tokio::spawn(pump(child.stderr.take(), tx, Chunk::Err));
    rx
}

/// Whether process `pid` lives and has `name` in its command line. A stale pid
/// file may name a process that has nothing to do with us (the JS ends it).
pub fn runs(pid: i32, name: &str) -> bool {
    if pid <= 1 {
        return false;
    }
    if cfg!(target_os = "linux") {
        return std::fs::read(format!("/proc/{pid}/cmdline"))
            .is_ok_and(|line| String::from_utf8_lossy(&line).contains(name));
    }
    let mut c = if cfg!(windows) {
        let mut c = std::process::Command::new("tasklist");
        c.args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"]);
        c
    } else {
        let mut c = std::process::Command::new("ps");
        c.args(["-p", &pid.to_string(), "-o", "command="]);
        c
    };
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000);
    c.output().is_ok_and(|out| String::from_utf8_lossy(&out.stdout).contains(name))
}

#[derive(Clone, Copy, PartialEq)]
pub enum Signal {
    Term,
    Kill,
}

/// `process.kill(pid, signal)`
pub fn kill(pid: i32, signal: Signal) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use rustix::process::{Pid, Signal as Sig, kill_process};
        let Some(pid) = Pid::from_raw(pid).filter(|_| pid > 1) else {
            return Err(std::io::ErrorKind::InvalidInput.into());
        };
        kill_process(pid, if signal == Signal::Term { Sig::TERM } else { Sig::KILL }).map_err(Into::into)
    }
    #[cfg(not(unix))]
    {
        // Windows has no signals: like Node, both end the process at once.
        let _ = signal;
        let mut c = std::process::Command::new("taskkill");
        std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000);
        c.args(["/F", "/T", "/PID", &pid.to_string()]).output().map(drop)
    }
}

/// Ends a program started with [`detach`] and everything it started itself.
pub fn kill_group(pid: i32) {
    #[cfg(unix)]
    if let Some(pid) = rustix::process::Pid::from_raw(pid).filter(|_| pid > 1) {
        let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::TERM);
    }
    #[cfg(not(unix))]
    let _ = kill(pid, Signal::Term);
}

/// `child.pid`
pub fn id(child: &Child) -> i32 {
    child.id().and_then(|id| i32::try_from(id).ok()).unwrap_or(0)
}

pub fn read_pid(file: &Path) -> Option<i32> {
    let n = jsval::num::parse_int(&std::fs::read_to_string(file).ok()?);
    (n > 1.0 && n <= f64::from(i32::MAX)).then_some(n as i32)
}

/// Removes the pid file, or only when it still names `pid`.
pub fn clear_pid(file: &Path, pid: Option<i32>) {
    if pid.is_none() || read_pid(file) == pid {
        let _ = std::fs::remove_file(file);
    }
}
