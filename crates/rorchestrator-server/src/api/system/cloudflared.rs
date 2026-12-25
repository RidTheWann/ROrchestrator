//! The Cloudflare quick tunnel (`lib/tunnel/cloudflare/*`): downloads and runs
//! `cloudflared`, registers its address under a lasting public one.

use super::monitor;
use super::process::{self, Chunk, Signal, chunks, clear_pid, command, read_pid, succeeds};
use super::tunnel::{self, Health, Seen, Service, is_alive, load_state, lock, save_state, short_id, wait_for_health};
use futures_util::StreamExt;
use jsval::{Js, Value, json, re, slice16, stringify, trim};
use rorchestrator_db::data_dir::data_dir;
use rorchestrator_db::settings::{get_settings, update_settings};
use rorchestrator_exec::http::{Request, fetch};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::process::Child;
use tokio::sync::oneshot;
use tokio::time::{sleep, timeout};

pub const HEALTH: Health =
    Health { fetch: Duration::from_secs(5), dns: Duration::from_secs(2), total: Duration::from_secs(60) };
const REGISTER: Duration = Duration::from_secs(15);
/// The answer of an enable whose process was ended by a newer one or a disable.
pub const KILLED: &str = "cloudflared killed";
pub const CANCELLED: &str = "tunnel cancelled";

pub static SERVICE: LazyLock<Mutex<Service>> = LazyLock::new(Default::default);
/// We are ending the process ourselves: its next exit is no failure. The JS also
/// sets this when there is no process to end, and then takes the first exit after a
/// fresh start for its own doing: why `cloudflared` stopped is lost.
static INTENTIONAL: AtomicBool = AtomicBool::new(false);
/// Whether an exit starts the tunnel again.
static RESPAWN: AtomicBool = AtomicBool::new(false);

fn pid_file() -> PathBuf {
    tunnel::dir().join("cloudflared.pid")
}

fn public_url(short_id: &str) -> String {
    format!("https://r{short_id}.abc-tunnel.us")
}

/// The address to hand out: the lasting one, or that of the tunnel itself while the lasting one
/// does not lead there.
fn address(state: &Value) -> String {
    let (id, url) = (state.at("shortId").text(), state.at("tunnelUrl").text());
    if state.at("registered") == &Value::Bool(false) {
        url.into()
    } else if id.is_empty() {
        String::new()
    } else {
        public_url(id)
    }
}

/// Points the public address at the tunnel.
async fn register(worker: &str, short_id: &str, url: &str) -> Result<(), String> {
    let body = stringify(&json!({"shortId": short_id, "tunnelUrl": url}));
    let req = Request::post(format!("{worker}/api/tunnel/register"), json!({"Content-Type": "application/json"}), body);
    let answer = timeout(REGISTER, fetch(req, &Value::Null)).await;
    let answer = answer.map_err(|_| format!("no answer within {} seconds", REGISTER.as_secs()))?;
    // `fetch failed` says nothing without its cause.
    let answer = answer.map_err(|e| e.cause.map_or(e.message.clone(), |cause| format!("{}: {cause}", e.message)))?;
    if answer.ok() { Ok(()) } else { Err(format!("status {}", answer.status)) }
}

/// Remembers the address of the running tunnel and points the lasting one at it. Why the latter
/// failed, if it did: the tunnel has an address of its own and works without.
async fn publish(short_id: &str, url: &str, cancelled: &AtomicBool) -> Result<Option<String>, String> {
    // The JS registers first. But the tunnel is open already, and `guard.rs` knows it by this.
    save_state(&short_id.into(), Some(url), false)?;
    update_settings(&json!({"tunnelEnabled": true, "tunnelUrl": url})).map_err(|e| e.to_string())?;
    let worker = std::env::var("TUNNEL_WORKER_URL").ok().filter(|v| !v.is_empty());
    let worker = worker.as_deref().unwrap_or("https://abc-tunnel.us");
    let trouble = register(worker, short_id, url).await.err();
    // Not in the JS, where a disable at this moment is undone.
    check(cancelled)?;
    if let Some(e) = &trouble {
        tracing::warn!("[Tunnel] cannot register the lasting address: {e}");
    } else {
        save_state(&short_id.into(), Some(url), true)?;
    }
    Ok(trouble)
}

#[tokio::test]
async fn why_the_lasting_address_failed_is_told() {
    use tokio::net::TcpListener;
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let worker = format!("http://{}", server.local_addr().unwrap());
    let answer = tokio::spawn(async move {
        for status in ["200 OK", "503 Service Unavailable"] {
            let (mut socket, _) = server.accept().await.unwrap();
            let mut request = vec![0; 4096];
            let _ = tokio::io::AsyncReadExt::read(&mut socket, &mut request).await;
            let answer = format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            socket.write_all(answer.as_bytes()).await.unwrap();
        }
    });
    let url = "https://one-two.trycloudflare.com";
    assert_eq!(register(&worker, "abcdef", url).await, Ok(()));
    assert_eq!(register(&worker, "abcdef", url).await, Err("status 503".into()));
    answer.await.unwrap();
    let error = register(&worker, "abcdef", url).await.unwrap_err();
    assert!(error.starts_with("fetch failed: connect ECONNREFUSED 127.0.0.1:"), "{error}");
}

#[test]
fn the_address_to_hand_out_is_one_that_leads_here() {
    let url = "https://one-two.trycloudflare.com";
    let lasting = "https://rabcdef.abc-tunnel.us";
    assert_eq!(address(&json!({"shortId": "abcdef", "tunnelUrl": url, "registered": true})), lasting);
    // Written by 9Router or an older version.
    assert_eq!(address(&json!({"shortId": "abcdef", "tunnelUrl": url})), lasting);
    assert_eq!(address(&json!({"shortId": "abcdef", "tunnelUrl": url, "registered": false})), url);
    assert_eq!(address(&Value::Null), "");
}

fn check(cancelled: &AtomicBool) -> Result<(), String> {
    if cancelled.load(Ordering::SeqCst) { Err(CANCELLED.into()) } else { Ok(()) }
}

pub async fn enable() -> Result<Value, String> {
    let port = tunnel::port();
    tracing::info!("[Tunnel] enable start (port={port})");
    let was_on = get_settings().is_ok_and(|s| s.at("tunnelEnabled").truthy());
    let cancelled = lock(&SERVICE).begin(port);
    let result = start(port, &cancelled).await;
    if result.is_err() {
        close(&cancelled, was_on);
    }
    lock(&SERVICE).end(&cancelled);
    match &result {
        Err(e) if e != KILLED && e != CANCELLED => tracing::error!("[Tunnel] enable error: {e}"),
        _ => {}
    }
    result
}

/// After an enable that failed: the dashboard says that the tunnel is off, so nobody may get in
/// through it any more. One that was on before stays wanted, and the watchdog tries again.
fn close(token: &Arc<AtomicBool>, was_on: bool) {
    // Held to the end, so that no newer enable starts a process that would be ended here.
    let mut service = lock(&SERVICE);
    if !Arc::ptr_eq(&service.cancelled, token) {
        return;
    }
    let disabled = token.swap(true, Ordering::SeqCst);
    if !disabled {
        // Only this enable is over. A cancelled service would keep the watchdog away.
        service.cancelled = Arc::default();
        service.starting = false;
    }
    let on = was_on && !disabled;
    RESPAWN.store(on, Ordering::SeqCst);
    end_own();
    if let Err(e) = forget(on) {
        tracing::error!("[Tunnel] cannot save that the tunnel is closed: {e}");
    }
}

/// The address of a tunnel that is closed. `on`: whether the user still wants one.
fn forget(on: bool) -> Result<(), String> {
    // First: these decide whether the next start opens the tunnel again.
    update_settings(&json!({"tunnelEnabled": on, "tunnelUrl": ""})).map_err(|e| e.to_string())?;
    let state = load_state();
    if state.is_null() { Ok(()) } else { save_state(state.at("shortId"), None, true) }
}

async fn start(port: u16, cancelled: &Arc<AtomicBool>) -> Result<Value, String> {
    if is_running() {
        let state = load_state();
        if let (Some(url), Some(id)) = (state.at("tunnelUrl").non_empty(), state.at("shortId").non_empty()) {
            let public = address(&state);
            // After a network change the process may live on without a connection.
            if let (true, true) = tokio::join!(is_alive(url, HEALTH), is_alive(&public, HEALTH)) {
                return Ok(json!({"success": true, "tunnelUrl": url, "shortId": id, "publicUrl": public, "alreadyRunning": true}));
            }
        }
    }
    kill(Some(port)).await;
    check(cancelled)?;

    let id = short_id();
    RESPAWN.store(true, Ordering::SeqCst);
    let url = spawn(port, &id, cancelled).await?;
    check(cancelled)?;

    let public = public_url(&id);
    let not_registered = publish(&id, &url, cancelled).await?;
    let mut limits = HEALTH;
    let trouble = if not_registered.is_some() {
        not_registered
    } else {
        tracing::info!("[Tunnel] registered shortId={id} publicUrl={public}");
        // If this fails, the name of the tunnel itself had as long to spread.
        limits.total = Duration::from_secs(10);
        wait_for_health(&public, cancelled, HEALTH).await.err()
    };
    check(cancelled)?;
    let Some(trouble) = trouble else {
        // The name of the tunnel itself may take longer to spread.
        if !is_alive(&url, HEALTH).await {
            tracing::warn!("[Tunnel] direct URL not reachable yet, continuing via publicUrl");
        }
        return Ok(json!({"success": true, "tunnelUrl": url, "shortId": id, "publicUrl": public}));
    };
    if let Err(e) = wait_for_health(&url, cancelled, limits).await {
        check(cancelled)?;
        return Err(format!("The tunnel does not answer: {e}. Its lasting address failed too: {trouble}"));
    }
    tracing::warn!("[Tunnel] using the address of the tunnel itself, the lasting one failed: {trouble}");
    save_state(&id.as_str().into(), Some(&url), false)?;
    Ok(json!({"success": true, "tunnelUrl": url, "shortId": id, "publicUrl": url}))
}

pub async fn disable() -> Result<Value, String> {
    tracing::info!("[Tunnel] disable");
    let port = {
        let service = lock(&SERVICE);
        service.cancelled.store(true, Ordering::SeqCst);
        service.local_port
    };
    RESPAWN.store(false, Ordering::SeqCst);
    kill(port).await;
    forget(false)?;
    let mut service = lock(&SERVICE);
    service.starting = false;
    service.local_port = None;
    Ok(json!({"success": true}))
}

pub fn status(settings: &Value) -> Value {
    let on = settings.at("tunnelEnabled") == &Value::Bool(true);
    let state = load_state();
    let id = state.at("shortId").text();
    let running = on && is_running();
    json!({
        "enabled": running,
        "settingsEnabled": on,
        "tunnelUrl": state.at("tunnelUrl").text(),
        "shortId": id,
        "publicUrl": address(&state),
        "running": running,
    })
}

/// Whether the address in [`status`] answers.
pub fn reachable(status: &Value) -> Value {
    static SEEN: LazyLock<Mutex<Seen>> = LazyLock::new(Default::default);
    if !status.at("settingsEnabled").truthy() {
        return Value::Bool(false);
    }
    tunnel::reachable(&SEEN, status.at("publicUrl").text(), HEALTH)
}

pub fn is_running() -> bool {
    read_pid(&pid_file()).is_some_and(|pid| process::runs(pid, "cloudflared"))
}

/// Ends our process, and with `port` any other that leads there.
pub async fn kill(port: Option<u16>) {
    end_own();
    let Some(port) = port else { return };
    let sweep = if cfg!(windows) {
        let mut c = command("powershell");
        c.args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command"]).arg(format!(
            "Get-CimInstance Win32_Process -Filter \"Name='cloudflared.exe'\" | Where-Object {{ $_.CommandLine -match ':{port}(\\D|$)' }} | ForEach-Object {{ Stop-Process -Id $_.ProcessId -Force }}"
        ));
        c
    } else {
        let mut c = command("pkill");
        c.args(["-f", &format!("cloudflared.*:{port}([^0-9]|$)")]);
        c
    };
    succeeds(sweep, Duration::from_secs(10)).await;
}

/// The process named by the pid file, also when an earlier run started it.
pub fn end_own() {
    if let Some(pid) = read_pid(&pid_file()).filter(|pid| process::runs(*pid, "cloudflared")) {
        INTENTIONAL.store(true, Ordering::SeqCst);
        let _ = process::kill(pid, Signal::Term);
    }
    clear_pid(&pid_file(), None);
}

/// Starts the tunnel; its address as printed in the log.
async fn spawn(port: u16, short_id: &str, cancelled: &Arc<AtomicBool>) -> Result<String, String> {
    let binary = ensure_binary().await?;
    // Turned off during the download: the JS opens the tunnel all the same.
    check(cancelled)?;
    // An own, empty config: the user's ~/.cloudflared/config.yml may not suit a quick tunnel.
    let config_dir = std::env::temp_dir().join(format!("cloudflared-quick-{}", hex::encode(jsval::env::random_bytes(6))));
    let config = config_dir.join("config.yml");
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut private = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut private, 0o700);
    private
        .create(&config_dir)
        .and_then(|()| std::fs::write(&config, "# quick-tunnel config placeholder\n"))
        .map_err(|e| e.to_string())?;

    let wanted = ["TUNNEL_TRANSPORT_PROTOCOL", "CLOUDFLARED_PROTOCOL"]
        .iter()
        .find_map(|name| std::env::var(name).ok().filter(|v| !v.is_empty()))
        .unwrap_or_default();
    let wanted = trim(&wanted).to_lowercase();
    let protocol = if matches!(wanted.as_str(), "http2" | "quic" | "auto") { &wanted } else { "http2" };
    let child = command(&binary)
        .args(["tunnel", "--url", &format!("http://127.0.0.1:{port}"), "--config"])
        .arg(&config)
        .args(["--no-autoupdate", "--retries", "99"])
        .env("TUNNEL_TRANSPORT_PROTOCOL", protocol)
        .current_dir(std::env::temp_dir())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match child {
        Ok(child) => child,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&config_dir);
            return Err(format!("spawn {}: {e}", binary.display()));
        }
    };
    let saved = std::fs::create_dir_all(tunnel::dir())
        .and_then(|()| std::fs::write(pid_file(), process::id(&child).to_string()));
    if let Err(e) = saved {
        // Nobody could end this tunnel again.
        let _ = child.start_kill();
        let _ = std::fs::remove_dir_all(&config_dir);
        return Err(format!("cannot save the pid of cloudflared: {e}"));
    }
    let (first, url) = oneshot::channel();
    let watch = Watch { port, short_id: short_id.into(), cancelled: cancelled.clone(), config_dir };
    tokio::spawn(watch.run(child, first));
    url.await.unwrap_or_else(|e| Err(e.to_string()))
}

/// Follows the process until it ends.
struct Watch {
    port: u16,
    short_id: String,
    cancelled: Arc<AtomicBool>,
    config_dir: PathBuf,
}

impl Watch {
    async fn run(self, mut child: Child, first: oneshot::Sender<Result<String, String>>) {
        let pid = process::id(&child);
        let mut first = Some(first);
        let mut log = chunks(&mut child);
        let mut tail = String::new();
        let mut last_url = String::new();
        let deadline = sleep(Duration::from_secs(90));
        tokio::pin!(deadline);
        let status = loop {
            tokio::select! {
                Some(chunk) = log.recv() => {
                    tail = slice16(&(tail + chunk.text()), -4000, None);
                    let Some(url) = tunnel_url(chunk.text()).filter(|u| *u != last_url) else { continue };
                    last_url.clone_from(&url);
                    if let Some(first) = first.take() {
                        self.clean_up();
                        let _ = first.send(Ok(url));
                    } else if !self.cancelled.load(Ordering::SeqCst)
                        && let Err(e) = publish(&self.short_id, &url, &self.cancelled).await
                    {
                        tracing::warn!("[Tunnel] cannot register the new address: {e}");
                    }
                }
                () = &mut deadline, if first.is_some() => {
                    self.clean_up();
                    if let Some(first) = first.take() {
                        let _ = first.send(Err(format!("Quick tunnel timed out. Last log: {}", or_empty(&slice16(&tail, -800, None)))));
                    }
                }
                status = child.wait() => break status,
            }
        };
        self.clean_up();
        while let Ok(Some(Chunk::Out(s) | Chunk::Err(s))) = timeout(Duration::from_millis(200), log.recv()).await {
            tail = slice16(&(tail + &s), -4000, None);
        }
        clear_pid(&pid_file(), Some(pid));
        if INTENTIONAL.swap(false, Ordering::SeqCst) {
            if let Some(first) = first {
                let _ = first.send(Err(KILLED.into()));
            }
            return;
        }
        let code = status.ok().and_then(|s| s.code());
        tracing::info!("[Tunnel] cloudflared exit code={code:?}");
        if let Some(first) = first {
            let _ = first.send(Err(self.exit_message(code, &tail)));
        } else if RESPAWN.load(Ordering::SeqCst) {
            tracing::warn!("[Tunnel] cloudflared exited unexpectedly, scheduling respawn");
            tokio::spawn(monitor::restart_tunnel("unexpected-exit"));
        }
    }

    fn clean_up(&self) {
        let _ = std::fs::remove_dir_all(&self.config_dir);
    }

    fn exit_message(&self, code: Option<i32>, tail: &str) -> String {
        let tail = slice16(tail, -600, None);
        let tail = or_empty(trim(&tail));
        match code {
            Some(1) => format!(
                "cloudflared quick tunnel exited (code 1). Common causes: (1) outbound port 7844 (TCP/UDP) blocked, (2) TryCloudflare service issue, (3) cannot reach 127.0.0.1:{}, (4) protocol (http2/quic) blocked by network. Last log: {tail}",
                self.port
            ),
            Some(2) => format!("cloudflared exited (code 2). Bad arguments. Last log: {tail}"),
            _ => {
                let code = code.map_or("null".into(), |c| c.to_string());
                format!("cloudflared exited (code {code}). Last log: {tail}")
            }
        }
    }
}

fn or_empty(tail: &str) -> &str {
    if tail.is_empty() { "(empty)" } else { tail }
}

/// The last address in a piece of the log; `api.` is Cloudflare's own endpoint.
fn tunnel_url(log: &str) -> Option<String> {
    let hosts = re!(r"https:\/\/([a-z0-9-]+)\.trycloudflare\.com", "gi").all(log);
    let host = hosts.iter().map(|m| m.s(1)).rfind(|h| *h != "api")?;
    Some(format!("https://{host}.trycloudflare.com"))
}

// ---- the binary ----

/// Whether a download runs, and its progress in percent.
static DOWNLOAD: Mutex<(bool, i64)> = Mutex::new((false, 0));

pub fn download_status() -> Value {
    let (downloading, progress) = *lock(&DOWNLOAD);
    json!({"downloading": downloading, "progress": progress})
}

fn download_url() -> String {
    let file = match (process::PLATFORM, std::env::consts::ARCH) {
        ("darwin", "aarch64") => "cloudflared-darwin-arm64.tgz",
        ("darwin", _) => "cloudflared-darwin-amd64.tgz",
        ("win32", "x86_64") => "cloudflared-windows-amd64.exe",
        ("win32", _) => "cloudflared-windows-386.exe",
        (_, "aarch64") => "cloudflared-linux-arm64",
        _ => "cloudflared-linux-amd64",
    };
    format!("https://github.com/cloudflare/cloudflared/releases/latest/download/{file}")
}

/// An executable of this platform, and not one cut off early.
fn is_valid_binary(file: &Path) -> bool {
    use std::io::Read;
    let mut magic = [0; 4];
    let read = std::fs::File::open(file).and_then(|mut f| {
        f.read_exact(&mut magic)?;
        f.metadata()
    });
    read.is_ok_and(|meta| meta.len() >= 1024 * 1024)
        && match process::PLATFORM {
            "win32" => magic.starts_with(b"MZ"),
            "darwin" => matches!(magic, [0xcf | 0xce, 0xfa, 0xed, 0xfe]),
            _ => magic == *b"\x7fELF",
        }
}

/// The path of `cloudflared`, downloaded first if it is not there. A second
/// caller waits for the first.
pub async fn ensure_binary() -> Result<PathBuf, String> {
    static ONE_AT_A_TIME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _guard = ONE_AT_A_TIME.lock().await;
    let text = |e: std::io::Error| e.to_string();
    let dir = data_dir().join("bin");
    std::fs::create_dir_all(&dir).map_err(text)?;
    let binary = dir.join(if cfg!(windows) { "cloudflared.exe" } else { "cloudflared" });
    let part = dir.join(if cfg!(target_os = "macos") { "cloudflared.tgz.tmp" } else { "cloudflared.tmp" });
    let _ = std::fs::remove_file(&part);
    if !is_valid_binary(&binary) {
        if binary.exists() {
            tracing::warn!("[cloudflared] Invalid binary detected, re-downloading...");
            std::fs::remove_file(&binary).map_err(text)?;
        }
        let result = download(&download_url(), &part).await;
        *lock(&DOWNLOAD) = (false, if result.is_ok() { 100 } else { 0 });
        if let Err(e) = result {
            let _ = std::fs::remove_file(&part);
            return Err(e);
        }
        if cfg!(target_os = "macos") {
            let mut tar = command("tar");
            tar.arg("-xzf").arg(&part).arg("-C").arg(&dir);
            let unpacked = succeeds(tar, Duration::from_secs(120)).await;
            let _ = std::fs::remove_file(&part);
            if !unpacked {
                return Err("Cannot unpack cloudflared".into());
            }
        } else {
            std::fs::rename(&part, &binary).map_err(text)?;
        }
    }
    #[cfg(unix)]
    std::fs::set_permissions(&binary, std::os::unix::fs::PermissionsExt::from_mode(0o755)).map_err(text)?;
    Ok(binary)
}

/// Over HTTPS only, redirects included.
async fn download(url: &str, dest: &Path) -> Result<(), String> {
    let client = super::http_client().https_only(true).read_timeout(Duration::from_secs(60)).build();
    let client = client.map_err(|e| e.to_string())?;
    let res = client.get(url).send().await.map_err(|e| e.to_string())?;
    if res.status() != 200 {
        return Err(format!("Download failed with status {}", res.status().as_u16()));
    }
    let total = res.content_length().unwrap_or(0);
    let mut received = 0;
    *lock(&DOWNLOAD) = (true, 0);
    let mut file = tokio::fs::File::create(dest).await.map_err(|e| e.to_string())?;
    let mut body = res.bytes_stream();
    while let Some(chunk) = body.next().await {
        let chunk = chunk.map_err(|e| e.to_string())?;
        file.write_all(&chunk).await.map_err(|e| e.to_string())?;
        received += chunk.len() as u64;
        if total > 0 {
            lock(&DOWNLOAD).1 = jsval::num::round(received as f64 / total as f64 * 100.0) as i64;
        }
    }
    file.flush().await.map_err(|e| e.to_string())
}
