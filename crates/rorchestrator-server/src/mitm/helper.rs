//! Port 443 on Linux and macOS, where only root may listen on it.
//!
//! `sudo rorchestrator mitm-helper <port> <id> <uid> <gid>` takes 127.0.0.1:443,
//! hands the socket to a child without rights that passes bytes on to `<port>` of
//! this server, and waits. When its input closes, because the server stopped or
//! died, it takes the lines of the server out of the hosts file and ends. So
//! certificates, keys and requests stay out of a process with rights.

use super::system::{Helper, Os, Port, System, explain, flush_dns, send_password};
use super::{hosts, system};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, ChildStdin, Command, ExitCode, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

const HELPER: &str = "mitm-helper";
const PIPE: &str = "mitm-pipe";

/// Runs the helper if this program was started as one. For `main`, before it
/// does anything else.
pub fn main() -> Option<ExitCode> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        [HELPER, port, id, uid, gid] => hold(port, id, uid, gid),
        [PIPE, port] => pipe(port),
        _ => return None,
    };
    Some(match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    })
}

struct Running {
    child: Option<Child>,
    /// Open as long as the helper is to run.
    input: Option<ChildStdin>,
}

impl Helper for Running {
    fn is_alive(&mut self) -> bool {
        self.child.as_mut().is_some_and(|c| matches!(c.try_wait(), Ok(None)))
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        drop(self.input.take());
        if let Some(mut child) = self.child.take() {
            std::thread::spawn(move || child.wait());
        }
    }
}

/// Starts the helper and waits until it has the port.
pub fn start(password: Option<&str>, id: &str) -> Result<Port, String> {
    let text = |e: std::io::Error| format!("Cannot start the helper for port 443: {e}");
    let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(text)?;
    let port = listener.local_addr().map_err(text)?.port().to_string();
    let (uid, gid) = (rustix::process::getuid().as_raw(), rustix::process::getgid().as_raw());
    let mut c = Command::new(system::SUDO);
    c.args(["-k", "-S", "-p", "", "--"]).arg(std::env::current_exe().map_err(text)?);
    c.args([HELPER, &port, id, &uid.to_string(), &gid.to_string()]);
    c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    // A Ctrl-C in our terminal ends the server first, which then ends the helper.
    c.env("LC_ALL", "C").current_dir("/").process_group(0);
    let mut child = c.spawn().map_err(text)?;
    let mut input = child.stdin.take();
    if let Some(input) = &mut input {
        send_password(input, password);
    }
    let (tx, rx) = mpsc::channel();
    if let Some(out) = child.stdout.take() {
        std::thread::spawn(move || {
            let mut line = String::new();
            let _ = BufReader::new(out).read_line(&mut line);
            let _ = tx.send(line);
        });
    }
    let said = child.stderr.take();
    if rx.recv_timeout(Duration::from_secs(15)).is_ok_and(|line| line.trim() == "ready") {
        if let Some(mut said) = said {
            std::thread::spawn(move || std::io::copy(&mut said, &mut std::io::sink()));
        }
        return Ok(Port { listener, helper: Some(Box::new(Running { child: Some(child), input })) });
    }
    drop(input);
    let mut error = Vec::new();
    if let Some(mut said) = said {
        let _ = said.read_to_end(&mut error);
    }
    let code = child.wait().ok().and_then(|s| s.code());
    Err(explain(&error, &[], code))
}

/// The part with rights.
fn hold(port: &str, id: &str, uid: &str, gid: &str) -> Result<(), String> {
    let text = |e: std::io::Error| format!("Cannot hold port 443: {e}");
    let (Ok(_), Ok(uid @ 1..), Ok(gid)) = (port.parse::<u16>(), uid.parse::<u32>(), gid.parse::<u32>()) else {
        return Err("Invalid arguments".into());
    };
    let socket = TcpListener::bind(("127.0.0.1", 443)).map_err(text)?;
    let mut child = Command::new(std::env::current_exe().map_err(text)?)
        .args([PIPE, port])
        .stdin(Stdio::from(OwnedFd::from(socket)))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .current_dir("/")
        .gid(gid)
        .uid(uid)
        .spawn()
        .map_err(text)?;
    println!("ready");
    let _ = std::io::stdout().flush();
    let ended = Arc::new(AtomicBool::new(false));
    let seen = ended.clone();
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
        seen.store(true, Ordering::Release);
    });
    while !ended.load(Ordering::Acquire) && matches!(child.try_wait(), Ok(None)) {
        std::thread::sleep(Duration::from_millis(200));
    }
    let _ = child.kill();
    let _ = child.wait();
    restore(id);
    Ok(())
}

fn restore(id: &str) {
    let file = Path::new("/etc/hosts");
    let Ok(content) = std::fs::read(file) else { return };
    if hosts::has_ours(&content, id) && std::fs::write(file, hosts::remove(&content, id, None)).is_ok() {
        for cmd in flush_dns(if cfg!(target_os = "macos") { Os::Mac } else { Os::Linux }) {
            let _ = system::Real.run(&cmd, None);
        }
    }
}

/// The part without rights: its input is the socket of port 443.
fn pipe(port: &str) -> Result<(), String> {
    let port: u16 = port.parse().map_err(|_| "Invalid arguments")?;
    let socket = std::io::stdin().as_fd().try_clone_to_owned().map_err(|e| e.to_string())?;
    let listener = TcpListener::from(socket);
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| e.to_string())?;
    runtime.block_on(async move {
        let listener = tokio::net::TcpListener::from_std(listener).map_err(|e| e.to_string())?;
        loop {
            let Ok((mut from, _)) = listener.accept().await else {
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            };
            tokio::spawn(async move {
                if let Ok(mut to) = tokio::net::TcpStream::connect(("127.0.0.1", port)).await {
                    let _ = tokio::io::copy_bidirectional(&mut from, &mut to).await;
                }
            });
        }
    })
}
