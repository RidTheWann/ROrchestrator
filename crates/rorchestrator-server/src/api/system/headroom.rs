//! The local Headroom compression proxy (`lib/headroom/*`, `api/headroom/*`):
//! finds, starts and stops it, installs its extras, shows its dashboard.

use super::process::{
    Signal, clear_pid, command, detach, extended_path, id, is_executable, kill, output, read_pid, runs, succeeds, which,
};
use super::{reply, to_the_end};
use crate::json;
use axum::body::Body;
use axum::extract::{RawQuery, Request};
use axum::response::Response;
use bytes::Bytes;
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use jsval::{Js, JsMut, Value, js_string, json, re};
use rorchestrator_db::data_dir::data_dir;
use rorchestrator_db::settings::get_settings;
use rorchestrator_exec::http::{Request as Fetch, fetch};
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;
use tokio::process::Command;
use tokio::sync::oneshot;
use tokio::time::{sleep, timeout};
use url::Url;

/// The optional parts of headroom that compress better, and the packages that
/// show each is there. Nothing else can be installed or removed.
const EXTRAS: [(&str, [&str; 2]); 2] =
    [("code", ["tree-sitter", "tree-sitter-language-pack"]), ("ml", ["torch", "huggingface-hub"])];
const PIP_LIMIT: Duration = Duration::from_secs(8);
const STARTUP: Duration = Duration::from_secs(8);

/// An `Error` with a `code`.
struct Failure {
    message: String,
    code: Option<&'static str>,
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Failure { message, code: None }
    }
}

fn failure(code: &'static str, message: impl Into<String>) -> Failure {
    Failure { message: message.into(), code: Some(code) }
}

type Result<T> = std::result::Result<T, Failure>;

/// `bad`: the codes that are the caller's fault.
fn answer(result: Result<Value>, bad: &[&str]) -> Response {
    match result {
        Ok(v) => json(StatusCode::OK, &v),
        Err(e) => {
            tracing::error!("headroom: {}", e.message);
            let status = match e.code {
                Some("BUSY") => StatusCode::CONFLICT,
                Some(c) if bad.contains(&c) => StatusCode::BAD_REQUEST,
                _ => StatusCode::INTERNAL_SERVER_ERROR,
            };
            json(status, &json!({"error": e.message, "code": e.code}))
        }
    }
}

fn dir() -> PathBuf {
    data_dir().join("headroom")
}

fn pid_file() -> PathBuf {
    dir().join("proxy.pid")
}

fn install_log() -> PathBuf {
    dir().join("install.log")
}

/// The Python environment that the Install button makes. The user's own packages stay
/// as they are, and a Python that its system manages does not get in the way.
fn own_env() -> PathBuf {
    dir().join("venv")
}

fn own_program(name: &str) -> PathBuf {
    let folder = own_env().join(if cfg!(windows) { "Scripts" } else { "bin" });
    folder.join(if cfg!(windows) { format!("{name}.exe") } else { name.to_string() })
}

/// One installation at a time, also from several windows.
static INSTALLING: AtomicBool = AtomicBool::new(false);

struct Installing;

impl Installing {
    fn begin() -> Result<Self> {
        if INSTALLING.swap(true, Ordering::AcqRel) {
            return Err(failure("BUSY", "Headroom is being installed already"));
        }
        Ok(Installing)
    }
}

impl Drop for Installing {
    fn drop(&mut self) {
        INSTALLING.store(false, Ordering::Release);
    }
}

// ---- lib/headroom/detect.js ----

/// Where Python installs programs, often missing from the `PATH` of a desktop app.
fn extra_dirs() -> Vec<String> {
    let var = |name: &str| std::env::var(name).unwrap_or_default();
    if cfg!(windows) {
        let local = |v: &str| format!(r"{}\Programs\Python\Python{v}\Scripts", var("LOCALAPPDATA"));
        let mut dirs: Vec<String> = ["313", "312", "311", "310"].iter().map(|v| local(v)).collect();
        dirs.push(format!(r"{}\Python\Python313\Scripts", var("APPDATA")));
        return dirs;
    }
    let mac = |v: &str| format!("/Library/Frameworks/Python.framework/Versions/{v}/bin");
    let mut dirs = vec!["/usr/local/bin".to_string(), "/opt/homebrew/bin".into()];
    dirs.extend(["3.13", "3.12", "3.11", "3.10"].iter().map(|v| mac(v)));
    dirs.extend([format!("{}/.local/bin", var("HOME")), "/usr/bin".into(), "/bin".into()]);
    dirs
}

fn path_env() -> String {
    extended_path(&extra_dirs().iter().map(String::as_str).collect::<Vec<_>>())
}

fn find_binary() -> Option<String> {
    let own = Some(own_program("headroom")).filter(|p| is_executable(p)).map(|p| p.to_string_lossy().into_owned());
    own.or_else(|| which("headroom", &path_env()))
}

/// Next to the headroom program first: its Python is the one that has it.
fn python_candidates() -> Vec<String> {
    let mut out = Vec::new();
    let mut add = |dir: &Path, names: &[&str]| {
        out.extend(names.iter().map(|n| dir.join(n).to_string_lossy().into_owned()));
    };
    if let Some(launcher) = find_binary().map(PathBuf::from) {
        let names: &[&str] =
            if cfg!(windows) { &["python.exe", "python3.exe"] } else { &["python3", "python3.13", "python"] };
        let real = launcher.canonicalize().ok();
        let dirs = [real.as_deref().and_then(Path::parent), launcher.parent()];
        dirs.iter().flatten().for_each(|dir| add(dir, names));
    }
    const NAMES: [&str; 6] = ["python3.13", "python3.12", "python3.11", "python3.10", "python3", "python"];
    let files = NAMES.map(|n| if cfg!(windows) { format!("{n}.exe") } else { n.to_string() });
    let files = files.each_ref().map(String::as_str);
    extra_dirs().iter().for_each(|dir| add(Path::new(dir), &files));
    out.extend(NAMES.map(String::from));
    out
}

fn python(program: &str, args: &[&str]) -> Command {
    let mut c = command(program);
    c.args(args).env("PATH", path_env());
    c
}

/// A Python of at least 3.10: the first that has headroom, else the first.
async fn find_python() -> Option<String> {
    let mut fallback = None;
    let mut tried = Vec::new();
    for candidate in python_candidates() {
        let path = Path::new(&candidate);
        if tried.contains(&candidate) || (path.is_absolute() && !is_executable(path)) {
            continue;
        }
        tried.push(candidate.clone());
        let Some(version) = output(python(&candidate, &["--version"]), PIP_LIMIT).await else { continue };
        let Some(m) = re!(r"(\d+)\.(\d+)").exec(&version) else { continue };
        let part = |i: usize| m.s(i).parse::<u32>().unwrap_or(0);
        if (part(1), part(2)) < (3, 10) {
            continue;
        }
        if succeeds(python(&candidate, &["-m", "pip", "show", "headroom-ai"]), PIP_LIMIT).await {
            return Some(candidate);
        }
        fallback.get_or_insert(candidate);
    }
    fallback
}

/// `{ installed, version, extras }` of the headroom package.
async fn installed_extras(python_program: Option<&str>) -> Value {
    let none = || json!({"installed": false, "version": null, "extras": {"code": false, "ml": false}});
    let list = async {
        let args = ["-m", "pip", "list", "--format=json", "--disable-pip-version-check"];
        jsval::parse(&output(python(python_program?, &args), PIP_LIMIT).await?)
    };
    let Some(packages) = list.await else { return none() };
    let find = |name: &str| packages.items().iter().find(|p| p.at("name").text().to_lowercase() == name);
    let Some(headroom) = find("headroom-ai") else { return none() };
    let mut extras = json!({});
    for (extra, markers) in EXTRAS {
        extras.set(extra, markers.iter().any(|m| find(m).is_some()));
    }
    let version = headroom.at("version");
    json!({"installed": true, "version": if version.truthy() { version } else { &Value::Null }, "extras": extras})
}

async fn is_answering(url: &str) -> bool {
    let health = fetch(Fetch::get(format!("{}/health", url.strip_suffix('/').unwrap_or(url)), json!({})), &Value::Null);
    matches!(timeout(Duration::from_millis(1500), health).await, Ok(Ok(res)) if res.ok())
}

fn is_loopback(url: &str) -> bool {
    Url::parse(url)
        .is_ok_and(|u| matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]" | "0.0.0.0")))
}

fn url_of(settings: &Value) -> String {
    let default = || {
        let env = std::env::var("HEADROOM_URL").ok().filter(|u| !u.is_empty());
        env.unwrap_or_else(|| "http://localhost:8787".into())
    };
    let url = settings.at("headroomUrl");
    if url.truthy() { js_string(url) } else { default() }
}

fn settings() -> Result<Value> {
    get_settings().map_err(|e| Failure::from(e.to_string()))
}

// ---- lib/headroom/process.js ----

fn managed_pid() -> Option<i32> {
    read_pid(&pid_file()).filter(|pid| runs(*pid, "headroom"))
}

fn open_log(path: &Path, append: bool) -> std::io::Result<[File; 2]> {
    std::fs::create_dir_all(dir())?;
    let file = OpenOptions::new().create(true).write(true).append(append).truncate(!append).open(path)?;
    Ok([file.try_clone()?, file])
}

/// The proxy on `port`; it outlives this server.
async fn launch(settings: &Value, port: u16) -> Result<Value> {
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    let Some(binary) = find_binary() else {
        return Err(failure("NOT_INSTALLED", "Headroom CLI not installed"));
    };
    let mut c = command(binary);
    c.args(["proxy", "--port", &port.to_string()]);
    if settings.at("headroomCodeAware") == &Value::Bool(true) {
        c.arg("--code-aware");
    }
    if settings.at("headroomKompress") == &Value::Bool(false) {
        c.arg("--disable-kompress");
    }
    detach(&mut c);
    let mut child = {
        let _guard = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pid) = managed_pid() {
            return Ok(json!({"pid": pid, "alreadyRunning": true}));
        }
        let [out, err] = open_log(&dir().join("proxy.log"), true).map_err(|e| e.to_string())?;
        let child = c.stdout(out).stderr(err).spawn();
        let child = child.map_err(|_| failure("SPAWN_FAILED", "Failed to spawn headroom proxy"))?;
        std::fs::write(pid_file(), id(&child).to_string()).map_err(|e| e.to_string())?;
        child
    };
    let pid = id(&child);
    let (gone, early) = oneshot::channel();
    tokio::spawn(async move {
        let code = child.wait().await.ok().and_then(|s| s.code());
        clear_pid(&pid_file(), Some(pid));
        let _ = gone.send(code.map_or("null".into(), |c| c.to_string()));
    });
    // Alive after a while means it works.
    if let Ok(code) = timeout(STARTUP, early).await {
        let code = code.unwrap_or_default();
        return Err(failure("EARLY_EXIT", format!("headroom proxy exited early (code={code}) — see proxy.log")));
    }
    Ok(json!({"pid": pid, "alreadyRunning": false}))
}

/// Ends the proxy we started and waits until it is gone.
async fn end_and_wait() {
    let Some(pid) = managed_pid() else { return };
    let _ = kill(pid, Signal::Term);
    for _ in 0..30 {
        if !runs(pid, "headroom") {
            break;
        }
        sleep(Duration::from_millis(100)).await;
    }
    if runs(pid, "headroom") {
        let _ = kill(pid, Signal::Kill);
        sleep(Duration::from_millis(300)).await;
    }
    clear_pid(&pid_file(), None);
}

async fn start_with(restart: bool) -> Response {
    let work = async move {
        let settings = settings()?;
        let url = url_of(&settings);
        if !is_loopback(&url) {
            return Err(failure("EXTERNAL_PROXY", "External Headroom proxies must be started outside ROrchestrator"));
        }
        let port = Url::parse(&url).ok().and_then(|u| u.port()).filter(|p| *p != 0).unwrap_or(8787);
        if restart {
            end_and_wait().await;
        }
        let started = launch(&settings, port).await?;
        Ok(json!({"success": true, "pid": started.at("pid"), "alreadyRunning": started.at("alreadyRunning")}))
    };
    answer(to_the_end(work).await, &["NOT_INSTALLED", "EXTERNAL_PROXY"])
}

pub async fn start() -> Response {
    start_with(false).await
}

pub async fn restart() -> Response {
    start_with(true).await
}

pub async fn stop() -> Response {
    let Some(pid) = managed_pid() else {
        return json(StatusCode::CONFLICT, &json!({"stopped": false, "reason": "not_running"}));
    };
    let ended = kill(pid, Signal::Term);
    clear_pid(&pid_file(), None);
    if let Err(e) = ended {
        return answer(Err(failure("STOP_FAILED", format!("Failed to stop headroom proxy: {e}"))), &[]);
    }
    tokio::spawn(async move {
        sleep(Duration::from_secs(2)).await;
        if runs(pid, "headroom") {
            let _ = kill(pid, Signal::Kill);
        }
    });
    json(StatusCode::OK, &json!({"stopped": true, "pid": pid}))
}

pub async fn status() -> Response {
    let status = async {
        let url = url_of(&settings()?);
        let path = find_binary();
        let python = find_python().await;
        let running = is_answering(&url).await;
        let local = is_loopback(&url);
        let extras = installed_extras(python.as_deref().filter(|_| path.is_some())).await;
        Ok(json!({
            "installed": path.is_some(),
            "path": path,
            "running": running,
            "python": python,
            "localUrl": local,
            "canStart": path.is_some() && local,
            "version": extras.at("version"),
            "extras": extras.at("extras"),
            "url": url,
            "managedPid": managed_pid(),
            "installing": INSTALLING.load(Ordering::Acquire),
        }))
    };
    reply(status.await.map_err(|e: Failure| e.message))
}

// ---- api/headroom/extras ----

/// The end of the install log, for the progress display.
fn log_tail() -> String {
    let text = std::fs::read(install_log()).unwrap_or_default();
    let text = String::from_utf8_lossy(&text);
    let lines: Vec<&str> = text.lines().filter(|l| !l.is_empty()).collect();
    lines.get(lines.len().saturating_sub(15)..).unwrap_or_default().join("\n")
}

pub async fn extras(RawQuery(query): RawQuery) -> Response {
    let query = query.unwrap_or_default();
    let log = form_urlencoded::parse(query.as_bytes()).find(|(k, _)| k == "log");
    if log.is_some_and(|(_, v)| v == "1") {
        return json(StatusCode::OK, &json!({"log": log_tail(), "installing": INSTALLING.load(Ordering::Acquire)}));
    }
    let python = find_python().await;
    let status = installed_extras(python.as_deref()).await;
    json(
        StatusCode::OK,
        &json!({
            "available": EXTRAS.map(|e| e.0),
            "installed": status.at("installed"),
            "version": status.at("version"),
            "extras": status.at("extras"),
        }),
    )
}

/// Runs pip to its end, its output going to the log. `result` gets what is
/// installed afterwards.
async fn pip(python: &str, verb: &str, args: &[&str], code: &'static str, mut result: Value) -> Result<Value> {
    let [out, err] = open_log(&install_log(), false).map_err(|e| e.to_string())?;
    let mut c = command(python);
    // A bar that redraws itself fills the log.
    c.args(["-m", "pip", verb]).args(args).env("PIP_PROGRESS_BAR", "off").stdin(Stdio::null()).stdout(out).stderr(err);
    let status = c.status().await.map_err(|e| format!("spawn {python}: {e}"))?;
    if !status.success() {
        let exit = status.code().map_or("null".into(), |c| c.to_string());
        return Err(failure(code, format!("pip {verb} exited with code={exit} — see headroom/install.log")));
    }
    let status = installed_extras(Some(python)).await;
    for key in ["extras", "installed", "version"] {
        result.set(key, status.at(key).clone());
    }
    Ok(result)
}

/// The known names in `{ extras: [...] }`.
fn requested(body: &Bytes) -> Vec<&'static str> {
    let body = jsval::parse_body(body).unwrap_or_default();
    let known = |v: &Value| EXTRAS.iter().map(|e| e.0).find(|e| v.eq_str(e));
    body.at("extras").items().iter().filter_map(known).collect()
}

/// Makes [`own_env`] with the Python `from`; its own Python.
async fn make_env(from: &str) -> Result<String> {
    let [out, err] = open_log(&install_log(), false).map_err(|e| e.to_string())?;
    let mut c = python(from, &["-m", "venv", "--clear"]);
    c.arg(own_env()).stdout(out).stderr(err);
    let made = c.status().await.map_err(|e| format!("spawn {from}: {e}"))?.success();
    if !made {
        // Debian and Ubuntu leave this part of Python out.
        return Err(failure("INSTALL_FAILED", "Python could not make an environment for Headroom. On Debian or Ubuntu install the package python3-venv, then try again."));
    }
    Ok(own_program("python").to_string_lossy().into_owned())
}

fn no_python() -> Failure {
    failure("NO_PYTHON", "Python >= 3.10 not found")
}

/// Installs Headroom if it is not there, and the extras. The JS only does the latter.
pub async fn install(body: Bytes) -> Response {
    let work = async move {
        let _busy = Installing::begin()?;
        let extras = requested(&body);
        let mut python = find_python().await.ok_or_else(no_python)?;
        if find_binary().is_none() {
            python = make_env(&python).await?;
        }
        let spec = format!("headroom-ai[{}]", [&["proxy"], extras.as_slice()].concat().join(","));
        let result = json!({"success": true, "code": 0, "spec": spec, "extras": null});
        pip(&python, "install", &["--upgrade", &spec], "INSTALL_FAILED", result).await
    };
    answer(to_the_end(work).await, &["NO_PYTHON"])
}

pub async fn uninstall(body: Bytes) -> Response {
    let work = async move {
        let _busy = Installing::begin()?;
        let extras = requested(&body);
        let python = find_python().await.ok_or_else(no_python)?;
        let packages: Vec<&str> =
            EXTRAS.iter().filter(|(name, _)| extras.contains(name)).flat_map(|(_, markers)| *markers).collect();
        if packages.is_empty() {
            return Err(failure("INVALID_EXTRAS", "No valid extras to remove"));
        }
        let result = json!({"success": true, "code": 0, "removed": packages, "extras": null});
        pip(&python, "uninstall", &[&["-y"], packages.as_slice()].concat(), "UNINSTALL_FAILED", result).await
    };
    answer(to_the_end(work).await, &["NO_PYTHON", "INVALID_EXTRAS"])
}

// ---- api/headroom/proxy ----

const PREFIX: &str = "/api/headroom/proxy";

/// Bytes pass as they are, compressed or not; a redirect goes to the browser.
static HTTP: LazyLock<reqwest::Client> = LazyLock::new(|| {
    let b = super::http_client().no_proxy().redirect(reqwest::redirect::Policy::none());
    b.no_gzip().no_brotli().no_deflate().no_zstd().build().unwrap_or_default()
});

fn strip_hop_by_hop(headers: &mut HeaderMap) {
    for name in [
        "connection", "keep-alive", "proxy-authenticate", "proxy-authorization", "te", "trailer", "transfer-encoding",
        "upgrade",
    ] {
        headers.remove(name);
    }
}

/// The browser's headers without what is only meant for this server: its session
/// cookie and own headers never, other credentials only to this machine.
fn forwarded(mut headers: HeaderMap, target: &Url) -> HeaderMap {
    strip_hop_by_hop(&mut headers);
    headers.remove(header::HOST);
    let ours: Vec<HeaderName> = headers.keys().filter(|n| n.as_str().starts_with("x-9r-")).cloned().collect();
    ours.iter().for_each(|name| drop(headers.remove(name)));
    let cookies: Vec<String> = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .map(|c| c.trim().to_string())
        .filter(|c| !c.is_empty() && !c.starts_with("auth_token="))
        .collect();
    headers.remove(header::COOKIE);
    if !matches!(target.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")) {
        headers.remove(header::AUTHORIZATION);
    } else if let Ok(cookies) = HeaderValue::from_str(&cookies.join("; "))
        && !cookies.is_empty()
    {
        headers.insert(header::COOKIE, cookies);
    }
    headers
}

async fn pass_on(req: Request) -> std::result::Result<Response, String> {
    let settings = settings().map_err(|e| e.message)?;
    let mut target = Url::parse(&url_of(&settings)).map_err(|_| "Invalid URL")?;
    if !matches!(target.scheme(), "http" | "https") {
        return Err("Headroom URL must use http or https".into());
    }
    let (parts, body) = req.into_parts();
    let path = parts.uri.path().strip_prefix(PREFIX).unwrap_or("/");
    target.set_path(path);
    target.set_query(parts.uri.query());
    let mut headers = forwarded(parts.headers, &target);
    let is_page = path == "/dashboard";
    if is_page {
        // Its text is changed below.
        headers.insert(header::ACCEPT_ENCODING, HeaderValue::from_static("identity"));
    }
    let mut request = HTTP.request(parts.method.clone(), target).headers(headers);
    if !matches!(parts.method, http::Method::GET | http::Method::HEAD) {
        request = request.body(reqwest::Body::wrap_stream(body.into_data_stream()));
    }
    let res = request.send().await.map_err(|e| {
        tracing::warn!("headroom proxy: {}", e.without_url());
        "fetch failed"
    })?;
    let status = res.status();
    let mut headers = res.headers().clone();
    strip_hop_by_hop(&mut headers);
    let is_html = headers.get(header::CONTENT_TYPE).is_some_and(|v| String::from_utf8_lossy(v.as_bytes()).contains("text/html"));
    let body = if is_page && is_html {
        headers.remove(header::CONTENT_LENGTH);
        let page = res.text().await.map_err(|_| "terminated")?;
        // The page asks its server; from here these calls have to come back to us.
        let calls = re!(r"fetch\('(?=\/(?:stats|health|stats-history|transformations\/feed))", "g");
        Body::from(calls.sub(&page, &format!("fetch('{PREFIX}")))
    } else {
        Body::from_stream(res.bytes_stream())
    };
    let mut out = Response::new(body);
    *out.status_mut() = status;
    *out.headers_mut() = headers;
    Ok(out)
}

pub async fn proxy(req: Request) -> Response {
    pass_on(req).await.unwrap_or_else(|e| reply(Err(e)))
}
