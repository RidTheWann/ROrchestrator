//! Tailscale Funnel (`lib/tunnel/tailscale/*`): installs tailscale, runs its
//! daemon on a socket of our own, logs in and opens the funnel.

use super::process::{self, Chunk, PLATFORM, chunks, command, detach, extended_path, output, succeeds, which};
use super::tunnel::{self, HEALTH_TIMEOUT, Health, Seen, Service, lock, short_id, wait_for_health};
use super::{reply, sse};
use aes_gcm::aead::Aead;
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use axum::response::Response;
use bytes::Bytes;
use http::StatusCode;
use jsval::{Js, Value, env::now_ms, json, re, trim};
use rorchestrator_db::data_dir::data_dir;
use rorchestrator_db::settings::{get_settings, update_settings};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::sync::mpsc::UnboundedSender;
use tokio::time::{sleep, timeout};

/// Certificates and `*.ts.net` names take longer than Cloudflare's; the
/// watchdog looks again later.
const HEALTH: Health =
    Health { fetch: Duration::from_secs(8), dns: Duration::from_secs(3), total: Duration::from_secs(20) };
const PROBE: Duration = Duration::from_millis(1500);
const SYSTEM_SOCKET: &str = "/var/run/tailscale/tailscaled.sock";
const WINDOWS_BIN: &str = r"C:\Program Files\Tailscale\tailscale.exe";
const CANCELLED: &str = "tailscale cancelled";

pub static SERVICE: LazyLock<Mutex<Service>> = LazyLock::new(Default::default);

fn dir() -> PathBuf {
    data_dir().join("tailscale")
}

/// A socket of our own needs no root (Windows has none).
fn socket() -> String {
    dir().join("tailscaled.sock").to_string_lossy().into_owned()
}

fn path_env() -> String {
    extended_path(&["/usr/local/bin", "/opt/homebrew/bin", "/usr/sbin", "/usr/bin", "/bin", "/snap/bin"])
}

fn binary() -> Option<String> {
    which("tailscale", &path_env()).or_else(|| {
        let own = data_dir().join("bin").join(if cfg!(windows) { "tailscale.exe" } else { "tailscale" });
        let places = [own, PathBuf::from(WINDOWS_BIN)];
        let found = places.iter().take(if cfg!(windows) { 2 } else { 1 }).find(|p| p.exists())?;
        Some(found.to_string_lossy().into_owned())
    })
}

/// `tailscale --socket <socket> <args>`
fn cli_at(bin: &str, socket: &str, args: &[&str]) -> Command {
    let mut c = command(bin);
    if !cfg!(windows) {
        c.args(["--socket", socket]);
    }
    c.args(args).env("PATH", path_env());
    c
}

fn cli(bin: &str, args: &[&str]) -> Command {
    cli_at(bin, &socket(), args)
}

async fn status_of(bin: &str, socket: &str, limit: Duration) -> Option<Value> {
    jsval::parse(&output(cli_at(bin, socket, &["status", "--json"]), limit).await?)
}

fn is_online(status: &Value) -> bool {
    status.at("BackendState").eq_str("Running") && status.at("Self").at("Online") == &Value::Bool(true)
}

/// The last known answer of a slow question. Old ones are asked again in the
/// background, so nobody waits for a dead daemon.
#[derive(Default)]
struct Probe {
    value: bool,
    at: i64,
    asking: bool,
}

static LOGGED_IN: LazyLock<Mutex<Probe>> = LazyLock::new(Default::default);
static RUNNING: LazyLock<Mutex<Probe>> = LazyLock::new(Default::default);

fn last_known(probe: &'static Mutex<Probe>, ask: impl Future<Output = bool> + Send + 'static) -> bool {
    let mut p = lock(probe);
    if now_ms() - p.at > 10_000 && !p.asking {
        p.asking = true;
        tokio::spawn(async move {
            let value = ask.await;
            *lock(probe) = Probe { value, at: now_ms(), asking: false };
        });
    }
    p.value
}

fn learn(probe: &Mutex<Probe>, value: bool) -> bool {
    let mut p = lock(probe);
    (p.value, p.at) = (value, now_ms());
    value
}

/// Logged in, on our daemon or the one of the system.
fn is_logged_in() -> bool {
    last_known(&LOGGED_IN, async {
        let Some(bin) = binary() else { return false };
        match status_of(&bin, &socket(), PROBE).await {
            Some(status) => is_online(&status),
            None => status_of(&bin, SYSTEM_SOCKET, PROBE).await.is_some_and(|s| is_online(&s)),
        }
    })
}

async fn is_logged_in_now() -> bool {
    let Some(bin) = binary() else { return false };
    match status_of(&bin, &socket(), Duration::from_secs(5)).await {
        Some(status) => learn(&LOGGED_IN, is_online(&status)),
        None => false,
    }
}

async fn funnel_open() -> Option<bool> {
    let status = jsval::parse(&output(cli(&binary()?, &["funnel", "status", "--json"]), PROBE).await?)?;
    Some(status.at("AllowFunnel").as_object().is_some_and(|m| !m.is_empty()))
}

/// Whether the funnel is open.
pub fn is_running() -> bool {
    last_known(&RUNNING, async { funnel_open().await.unwrap_or(false) })
}

pub async fn is_running_now() -> bool {
    funnel_open().await.is_some_and(|open| learn(&RUNNING, open))
}

pub fn status(settings: &Value) -> Value {
    let on = settings.at("tailscaleEnabled") == &Value::Bool(true);
    let logged_in = on && is_logged_in();
    let running = logged_in && is_running();
    json!({
        "enabled": running,
        "settingsEnabled": on,
        "tunnelUrl": jsval::or_else(settings.at("tailscaleUrl").clone(), || "".into()),
        "running": running,
        "loggedIn": logged_in,
    })
}

/// Whether the address in [`status`] answers.
pub fn reachable(status: &Value) -> Value {
    static SEEN: LazyLock<Mutex<Seen>> = LazyLock::new(Default::default);
    if !status.at("settingsEnabled").truthy() {
        return Value::Bool(false);
    }
    tunnel::reachable(&SEEN, status.at("tunnelUrl").text(), HEALTH)
}

/// `https://<name of this machine in the tailnet>`
async fn funnel_url() -> Option<String> {
    let status = status_of(&binary()?, &socket(), Duration::from_secs(5)).await?;
    let name = status.at("Self").at("DNSName").text();
    let name = name.strip_suffix('.').unwrap_or(name);
    (!name.is_empty()).then(|| format!("https://{name}"))
}

/// Where the funnel is open, as Tailscale itself says. Asked again after ten seconds.
pub async fn open_at() -> Option<String> {
    static KNOWN: LazyLock<tokio::sync::Mutex<(i64, Option<String>)>> = LazyLock::new(Default::default);
    let mut known = KNOWN.lock().await;
    if now_ms() - known.0 > 10_000 {
        let url = if funnel_open().await == Some(true) { funnel_url().await } else { None };
        *known = (now_ms(), url);
    }
    known.1.clone()
}

// ---- the sudo password ----

/// The password saved for the MITM server (`loadEncryptedPassword`), or `""`.
fn saved_password() -> String {
    let open = || {
        let settings = get_settings().ok()?;
        let mut parts = settings.at("mitmSudoEncrypted").text().split(':').map(|p| hex::decode(p).ok());
        let (iv, tag, data) = (parts.next()??, parts.next()??, parts.next()??);
        if iv.len() != 12 {
            return None;
        }
        let sys_id = crate::machine_id::system_id().unwrap_or_default();
        let ct = [data, tag].concat();
        for suffix in ["rorchestrator-mitm-pwd", "9router-mitm-pwd"] {
            let key = Sha256::digest(format!("{sys_id}{suffix}"));
            if let Ok(cipher) = Aes256Gcm::new_from_slice(&key)
                && let Ok(plain) = cipher.decrypt(Nonce::from_slice(&iv), ct.as_slice())
                && let Ok(text) = String::from_utf8(plain)
            {
                return Some(text);
            }
        }
        None
    };
    open().unwrap_or_default()
}

/// Runs a command as root. Without `sudo` (containers) as ourselves.
fn sudo(password: &str, args: &[&str]) -> Option<(Command, Option<String>)> {
    if which("sudo", &std::env::var("PATH").unwrap_or_default()).is_some() {
        let mut c = command("sudo");
        c.arg("-S").args(args).stdin(Stdio::piped());
        return Some((c, Some(format!("{password}\n"))));
    }
    let (program, args) = args.split_first()?;
    let mut c = command(program);
    c.args(args);
    Some((c, None))
}

// ---- the daemon ----

/// The kind of our daemon, `None` when it does not run: `true` with a network
/// device of its own (root), which Funnel needs for TLS; `false` in user space.
async fn daemon_is_tun() -> Option<bool> {
    let mut c = command("pgrep");
    c.args(["-af", &format!("tailscaled.*{}", socket())]);
    let found = output(c, Duration::from_secs(2)).await?;
    (!trim(&found).is_empty()).then(|| !found.contains("--tun=userspace-networking"))
}

pub async fn is_daemon_alive() -> bool {
    daemon_is_tun().await.is_some()
}

/// Ends our daemon unless it is of the right kind and answers. Returns the kind
/// to start, if one has to be started.
async fn end_unfit_daemon(password: &str) -> Option<bool> {
    let current = daemon_is_tun().await;
    // Without a password a healthy root daemon is better than anything we could start.
    let want_tun = !password.is_empty() || current == Some(true);
    if current == Some(want_tun) {
        let bin = binary().unwrap_or_else(|| "tailscale".into());
        if succeeds(cli(&bin, &["status", "--json"]), Duration::from_secs(3)).await {
            return None;
        }
    }
    let limit = Duration::from_secs(3);
    let ours = format!("tailscaled.*{}", socket());
    let mut plain = command("pkill");
    plain.args(["-9", "-f", &ours]);
    succeeds(plain, limit).await;
    if password.is_empty() {
        let mut quiet = command("sudo");
        quiet.args(["-n", "pkill", "-9", "-f", &ours]);
        succeeds(quiet, limit).await;
    } else if let Some((c, input)) = sudo(password, &["pkill", "-9", "-f", &ours]) {
        let _ = run(c, input, |_| ()).await;
    }
    Some(want_tun)
}

async fn launch_daemon(password: &str, tun: bool) {
    sleep(PROBE).await;
    own(&dir()).await;
    let program = if cfg!(target_os = "macos") { "/usr/local/bin/tailscaled" } else { "tailscaled" };
    let args = [format!("--socket={}", socket()), format!("--statedir={}", dir().display())];
    let mut c = command(if tun { "sudo" } else { program });
    if tun {
        c.args(["-S", program]).args(args).stdin(Stdio::piped());
    } else {
        c.args(args).arg("--tun=userspace-networking");
    }
    detach(&mut c);
    match c.current_dir(std::env::temp_dir()).env("PATH", path_env()).spawn() {
        Ok(mut child) => {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(format!("{password}\n").as_bytes()).await;
            }
        }
        Err(e) => tracing::error!("[Tailscale] cannot start {program}: {e}"),
    }
    sleep(Duration::from_secs(3)).await;
}

/// Runs `tailscaled`: as root with a password, else in user space. It outlives
/// this server.
async fn start_daemon(password: &str) {
    if cfg!(windows) {
        return start_service().await;
    }
    if let Some(tun) = end_unfit_daemon(password).await {
        launch_daemon(password, tun).await;
    }
}

/// On Windows the daemon is a system service.
async fn start_service() {
    let mut c = command("net");
    c.args(["start", "Tailscale"]);
    succeeds(c, Duration::from_secs(10)).await;
    let Some(bin) = binary() else { return };
    for _ in 0..20 {
        let status = status_of(&bin, "", Duration::from_secs(2)).await.unwrap_or_default();
        if status.at("BackendState").non_empty().is_some_and(|s| s != "NoState") {
            return;
        }
        sleep(Duration::from_millis(500)).await;
    }
}

/// Takes back state files an earlier root daemon left behind.
#[cfg(unix)]
async fn own(dir: &Path) {
    use std::os::unix::fs::MetadataExt;
    if !dir.exists() {
        let _ = std::fs::create_dir_all(dir);
        return;
    }
    let uid = rustix::process::getuid().as_raw();
    let mut left = vec![dir.to_path_buf()];
    let mut foreign = false;
    while let Some(path) = left.pop() {
        let Ok(meta) = path.symlink_metadata() else { continue };
        foreign |= meta.uid() != uid;
        if meta.is_dir() {
            left.extend(std::fs::read_dir(&path).into_iter().flatten().flatten().map(|e| e.path()));
        }
    }
    if !foreign {
        return;
    }
    let owner = format!("{uid}:{}", rustix::process::getgid().as_raw());
    for program in [["chown"].as_slice(), &["sudo", "-n", "chown"]] {
        let Some((name, args)) = program.split_first() else { continue };
        let mut c = command(name);
        c.args(args).args(["-R", &owner]).arg(dir);
        if succeeds(c, Duration::from_secs(3)).await {
            return;
        }
    }
}

#[cfg(not(unix))]
async fn own(dir: &Path) {
    let _ = std::fs::create_dir_all(dir);
}

// ---- login and funnel ----

async fn auth_url_from_status() -> Option<String> {
    let status = status_of(&binary()?, &socket(), Duration::from_secs(2)).await?;
    status.at("AuthURL").non_empty().map(str::to_string)
}

const NOT_INSTALLED: &str = "Tailscale not installed";

/// `tailscale up`: the address where the user logs in, or `None` when that is
/// not needed. The command goes on waiting for the login.
async fn log_in(hostname: &str) -> Result<Option<String>, String> {
    let bin = binary().ok_or(NOT_INSTALLED)?;
    if cfg!(windows) {
        tokio::spawn(start_service());
    } else if let Some(tun) = end_unfit_daemon("").await {
        tokio::spawn(launch_daemon("", tun));
    }
    if is_logged_in() {
        return Ok(None);
    }
    let mut c = cli(&bin, &["up", "--accept-routes", &format!("--hostname={hostname}")]);
    detach(&mut c);
    let mut child = c.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| format!("spawn {bin}: {e}"))?;
    let mut said = chunks(&mut child);
    let mut text = String::new();
    let find = |text: &str| Some(re!(r"https:\/\/login\.tailscale\.com\/a\/[a-zA-Z0-9]+").exec(text)?.s(0).to_string());
    let mut poll = tokio::time::interval(Duration::from_millis(500));
    poll.tick().await;
    let deadline = sleep(Duration::from_secs(15));
    tokio::pin!(deadline);
    let mut exited = false;
    loop {
        tokio::select! {
            Some(chunk) = said.recv() => {
                text.push_str(chunk.text());
                if let Some(url) = find(&text) {
                    return Ok(Some(url));
                }
            }
            // On Windows the address is only in the status.
            _ = poll.tick() => if let Some(url) = auth_url_from_status().await {
                return Ok(Some(url));
            },
            // Its exit code says nothing: it can end well without a login.
            _ = child.wait(), if !exited => {
                exited = true;
                if let Some(url) = auth_url_from_status().await {
                    return Ok(Some(url));
                }
                if is_logged_in() {
                    return Ok(None);
                }
            }
            () = &mut deadline => {
                let url = auth_url_from_status().await;
                return url.map(Some).ok_or("tailscale up timed out without auth URL".into());
            }
        }
    }
}

enum Funnel {
    Open(String),
    /// Where the user allows funnels for the tailnet.
    NotEnabled(String),
}

async fn open_funnel(port: u16) -> Result<Funnel, String> {
    let bin = binary().ok_or(NOT_INSTALLED)?;
    close_funnel().await;
    let mut c = cli(&bin, &["funnel", "--bg", &port.to_string()]);
    let mut child = c.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| format!("spawn {bin}: {e}"))?;
    let mut said = chunks(&mut child);
    let mut text = String::new();
    let not_enabled = |text: &str| {
        let url = re!(r"https:\/\/login\.tailscale\.com\/[^\s]+").exec(text)?;
        text.contains("Funnel is not enabled").then(|| Funnel::NotEnabled(url.s(0).into()))
    };
    let deadline = sleep(Duration::from_secs(30));
    tokio::pin!(deadline);
    loop {
        tokio::select! {
            Some(chunk) = said.recv() => {
                text.push_str(chunk.text());
                if let Some(answer) = not_enabled(&text) {
                    let _ = process::kill(process::id(&child), process::Signal::Term);
                    return Ok(answer);
                }
                // The name from the status: the printed one lacks the suffix of a duplicate.
                if let Some(url) = funnel_url().await {
                    return Ok(Funnel::Open(url));
                }
            }
            status = child.wait() => {
                while let Ok(Some(chunk)) = timeout(Duration::from_millis(200), said.recv()).await {
                    text.push_str(chunk.text());
                }
                if let Some(answer) = not_enabled(&text) {
                    return Ok(answer);
                }
                let code = status.ok().and_then(|s| s.code()).map_or("null".into(), |c| c.to_string());
                let failed = || format!("tailscale funnel failed (code {code}): {}", trim(&text));
                return funnel_url().await.map(Funnel::Open).ok_or_else(failed);
            }
            () = &mut deadline => {
                let said = if trim(&text).is_empty() { "no output" } else { trim(&text) };
                let failed = || format!("Tailscale funnel timed out: {said}");
                return funnel_url().await.map(Funnel::Open).ok_or_else(failed);
            }
        }
    }
}

/// Opens the funnel again on a daemon that still runs.
pub async fn reopen_funnel(port: u16) -> Result<(), String> {
    open_funnel(port).await.map(drop)
}

async fn close_funnel() {
    if let Some(bin) = binary() {
        succeeds(cli(&bin, &["funnel", "--bg", "reset"]), Duration::from_secs(30)).await;
    }
}

/// The funnel serves HTTPS only with a certificate; not fatal.
async fn get_certificate(host: &str) {
    let Some(bin) = binary() else { return };
    let dir = dir().join("certs");
    let _ = std::fs::create_dir_all(&dir);
    let file = |ext: &str| dir.join(format!("{host}.{ext}")).to_string_lossy().into_owned();
    let args = ["cert", "--cert-file", &file("crt"), "--key-file", &file("key"), host];
    if !succeeds(cli(&bin, &args), Duration::from_secs(30)).await {
        tracing::warn!("[Tailscale] cert provision failed (non-fatal)");
    }
}

pub async fn enable() -> Result<Value, String> {
    let port = tunnel::port();
    tracing::info!("[Tailscale] enable start (port={port})");
    let cancelled = lock(&SERVICE).begin(port);
    let result = start(port, &cancelled).await;
    lock(&SERVICE).end(&cancelled);
    if let Err(e) = &result {
        tracing::error!("[Tailscale] enable error: {e}");
    }
    result
}

async fn start(port: u16, cancelled: &AtomicBool) -> Result<Value, String> {
    let check = || if cancelled.load(Ordering::SeqCst) { Err(CANCELLED.to_string()) } else { Ok(()) };
    let needs_login = |url: String| Ok(json!({"success": false, "needsLogin": true, "authUrl": url}));
    start_daemon(&saved_password()).await;
    check()?;
    let hostname = short_id();
    if !is_logged_in_now().await
        && let Some(url) = log_in(&hostname).await?
    {
        return needs_login(url);
    }
    check()?;

    close_funnel().await;
    let url = match open_funnel(port).await {
        Ok(Funnel::Open(url)) => url,
        Ok(Funnel::NotEnabled(url)) => {
            check()?;
            return Ok(json!({"success": false, "funnelNotEnabled": true, "enableUrl": url}));
        }
        Err(e) => {
            tracing::error!("[Tailscale] funnel error: {e}");
            if re!("NoState|unexpected state|not logged in|Logged ?out|NeedsLogin", "i").test(&e)
                && let Some(url) = log_in(&hostname).await?
            {
                return needs_login(url);
            }
            return Err(e);
        }
    };
    let connected = is_logged_in_now().await && is_running_now().await;
    // Turned off while the funnel was being opened: the JS leaves it open.
    if check().is_err() || !connected {
        close_funnel().await;
        check()?;
        return Ok(json!({"success": false, "error": "Tailscale not connected. Device may have been removed. Please re-login."}));
    }
    update_settings(&json!({"tailscaleEnabled": true, "tailscaleUrl": url})).map_err(|e| e.to_string())?;
    tracing::info!("[Tailscale] funnel up: {url}");
    if let Some(host) = url::Url::parse(&url).ok().and_then(|u| u.host_str().map(str::to_string)) {
        get_certificate(&host).await;
    }
    match wait_for_health(&url, cancelled, HEALTH).await {
        Err(e) if !e.starts_with(HEALTH_TIMEOUT) => Err(e),
        _ => Ok(json!({"success": true, "tunnelUrl": url})),
    }
}

pub async fn disable() -> Result<Value, String> {
    tracing::info!("[Tailscale] disable");
    lock(&SERVICE).cancelled.store(true, Ordering::SeqCst);
    close_funnel().await;
    update_settings(&json!({"tailscaleEnabled": false, "tailscaleUrl": ""})).map_err(|e| e.to_string())?;
    Ok(json!({"success": true}))
}

// ---- api/tunnel/tailscale-check ----

fn has_brew() -> bool {
    cfg!(target_os = "macos") && which("brew", &path_env()).is_some()
}

pub async fn check() -> Response {
    let bin = binary();
    let (mut custom, mut system) = (false, false);
    if let Some(bin) = &bin {
        let answers = async {
            let mut any = command("pgrep");
            any.args(["-x", "tailscaled"]);
            succeeds(cli(bin, &["status", "--json"]), PROBE).await || succeeds(any, PROBE).await
        };
        let system_runs = async {
            !cfg!(windows)
                && Path::new(SYSTEM_SOCKET).exists()
                && status_of(bin, SYSTEM_SOCKET, PROBE).await.is_some_and(|s| s.at("BackendState").eq_str("Running"))
        };
        (custom, system) = tokio::join!(answers, system_runs);
    }
    let running = custom || system;
    reply(Ok(json!({
        "installed": bin.is_some(),
        "loggedIn": running && is_logged_in(),
        "platform": PLATFORM,
        "brewAvailable": has_brew(),
        "daemonRunning": running,
        "customDaemonRunning": custom,
        "systemDaemonRunning": system,
        "hasCachedPassword": !saved_password().is_empty(),
    })))
}

// ---- api/tunnel/tailscale-install ----

type Log = UnboundedSender<String>;

/// Runs a command to its end; its exit code and error output.
async fn run(mut c: Command, input: Option<String>, mut said: impl FnMut(&Chunk)) -> Result<(i32, String), String> {
    let mut child = c.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| e.to_string())?;
    if let (Some(mut stdin), Some(input)) = (child.stdin.take(), input) {
        let _ = stdin.write_all(input.as_bytes()).await;
    }
    let mut output = chunks(&mut child);
    let mut errors = String::new();
    while let Some(chunk) = output.recv().await {
        said(&chunk);
        if let Chunk::Err(s) = &chunk {
            errors.push_str(s);
        }
    }
    let status = child.wait().await.map_err(|e| e.to_string())?;
    Ok((status.code().unwrap_or(-1), errors))
}

fn log_line(log: &Log, text: &str) {
    let line = trim(text);
    if !line.is_empty() {
        let _ = log.send(line.into());
    }
}

/// Runs an installer as root and passes on what it prints.
async fn run_as_root(password: &str, args: &[&str], log: &Log) -> Result<(), String> {
    let mut c = command("sudo");
    c.arg("-S").args(args).stdin(Stdio::piped());
    let shown = |chunk: &Chunk| if let Chunk::Out(s) = chunk { log_line(log, s) };
    match run(c, Some(format!("{password}\n")), shown).await? {
        (0, _) => Ok(()),
        (_, e) if e.contains("incorrect password") || e.contains("Sorry") => Err("Wrong sudo password".into()),
        (code, e) if e.is_empty() => Err(format!("Exit code {code}")),
        (_, e) => Err(e),
    }
}

/// A new file name in the temporary directory that nobody can guess.
fn temp_file(ext: &str) -> PathBuf {
    std::env::temp_dir().join(format!("tailscale-install-{}.{ext}", hex::encode(jsval::env::random_bytes(8))))
}

async fn install_on_linux(password: &str, log: &Log) -> Result<(), String> {
    let _ = log.send("Downloading install script...".into());
    let mut c = command("curl");
    c.args(["-fsSL", "--proto", "=https", "https://tailscale.com/install.sh"]);
    let mut script = String::new();
    let collect = |chunk: &Chunk| if let Chunk::Out(s) = chunk { script.push_str(s) };
    let (code, errors) = run(c, None, collect).await?;
    if code != 0 {
        return Err(format!("Failed to download install script: {errors}"));
    }
    let _ = log.send("Running install script...".into());
    let file = temp_file("sh");
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o700);
    o.open(&file)
        .and_then(|mut f| f.write_all(script.as_bytes()))
        .map_err(|e| format!("Failed to write install script: {e}"))?;
    let result = run_as_root(password, &["sh", &file.to_string_lossy()], log).await;
    let _ = std::fs::remove_file(&file);
    result
}

async fn install_on_mac(password: &str, log: &Log) -> Result<(), String> {
    let show = |chunk: &Chunk| log_line(log, chunk.text());
    if has_brew() {
        let _ = log.send("Installing via Homebrew...".into());
        let mut c = command("brew");
        c.args(["install", "tailscale"]).env("PATH", path_env());
        return match run(c, None, show).await? {
            (0, _) => Ok(()),
            (code, _) => Err(format!("brew install failed (code {code})")),
        };
    }
    let _ = log.send("Downloading Tailscale package...".into());
    let file = temp_file("pkg");
    let mut c = command("curl");
    c.args(["-fL", "--proto", "=https", "--progress-bar", "https://pkgs.tailscale.com/stable/tailscale-latest.pkg", "-o"]);
    c.arg(&file);
    let mut result = match run(c, None, show).await? {
        (0, _) => Ok(()),
        _ => Err("Download failed".into()),
    };
    if result.is_ok() {
        let _ = log.send("Installing package...".into());
        result = run_as_root(password, &["installer", "-pkg", &file.to_string_lossy(), "-target", "/"], log).await;
    }
    let _ = std::fs::remove_file(&file);
    result
}

async fn install_on_windows(log: &Log) -> Result<(), String> {
    let _ = log.send("Downloading Tailscale installer...".into());
    let file = temp_file("msi");
    let url = "https://pkgs.tailscale.com/stable/tailscale-setup-latest-amd64.msi";
    let mut c = command("curl.exe");
    c.args(["-L", "--proto", "=https", "-#", "-o"]).arg(&file).arg(url);
    let mut last = String::new();
    let progress = |chunk: &Chunk| {
        if let Some(m) = re!(r"(\d+\.\d)%").exec(chunk.text()).filter(|m| m.s(1) != last) {
            last = m.s(1).to_string();
            let _ = log.send(format!("Downloading... {last}%"));
        }
    };
    if run(c, None, progress).await?.0 != 0 {
        return Err("Download failed".into());
    }
    let _ = log.send("Installing Tailscale (UAC prompt may appear)...".into());
    let mut c = command("powershell");
    c.args(["-NoProfile", "-NonInteractive", "-Command"]).arg(format!(
        "Start-Process msiexec -ArgumentList '/i','{}','TS_NOLAUNCH=true','/quiet','/norestart' -Verb RunAs -Wait",
        file.display().to_string().replace('\'', "''")
    ));
    let show = |chunk: &Chunk| if let Chunk::Err(s) = chunk { log_line(log, s) };
    let code = run(c, None, show).await?.0;
    let _ = std::fs::remove_file(&file);
    if code != 0 {
        return Err(format!("msiexec failed (code {code})"));
    }
    let _ = log.send("Verifying installation...".into());
    for _ in 0..10 {
        if Path::new(WINDOWS_BIN).exists() {
            let _ = log.send("Installation complete.".into());
            return Ok(());
        }
        sleep(Duration::from_secs(1)).await;
    }
    Err("Installation finished but tailscale.exe not found".into())
}

/// Installs tailscale and begins the login; the address for it.
async fn install_and_log_in(password: &str, log: &Log) -> Result<Option<String>, String> {
    if cfg!(windows) {
        install_on_windows(log).await?;
        return Ok(None);
    }
    // More than one line would be input for whatever runs after sudo.
    if password.contains('\n') {
        return Err("Invalid sudo password".into());
    }
    let hostname = short_id();
    if cfg!(target_os = "macos") {
        install_on_mac(password, log).await?;
    } else {
        install_on_linux(password, log).await?;
    }
    let _ = log.send("Starting daemon...".into());
    start_daemon(password).await;
    let _ = log.send("Logging in...".into());
    log_in(&hostname).await
}

/// Progress as server-sent events. The installation goes on without a listener.
pub async fn install(body: Bytes) -> Response {
    let body = jsval::parse_body(&body).unwrap_or_else(|| json!({}));
    let given = body.at("sudoPassword");
    if given.truthy() && !given.is_string() {
        return crate::json_error(StatusCode::BAD_REQUEST, "Invalid sudo password");
    }
    let password = given.non_empty().map_or_else(saved_password, str::to_string);
    if !cfg!(windows) && !has_brew() && trim(&password).is_empty() {
        return crate::json_error(StatusCode::BAD_REQUEST, "Sudo password is required");
    }
    let (events, stream) = tokio::sync::mpsc::unbounded_channel();
    let send = move |event: &str, data: Value| {
        let _ = events.send(format!("event: {event}\ndata: {}\n\n", jsval::stringify(&data)));
    };
    tokio::spawn(async move {
        let (log, mut lines) = tokio::sync::mpsc::unbounded_channel::<String>();
        let work = async move {
            let result = install_and_log_in(&password, &log).await;
            drop(log);
            result
        };
        let progress = async {
            while let Some(line) = lines.recv().await {
                send("progress", json!({"message": line}));
            }
        };
        match tokio::join!(work, progress).0 {
            Ok(url) => send("done", json!({"success": true, "authUrl": url})),
            Err(e) => {
                tracing::error!("Tailscale install error: {e}");
                let wrong = e.contains("incorrect password") || e.contains("Sorry");
                send("error", json!({"error": if wrong { "Wrong sudo password" } else { &e }}));
            }
        }
    });
    sse(stream, "no-cache")
}
