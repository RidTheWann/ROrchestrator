//! Sign-in and requests with the JavaScript of 9Router itself, for the services where its code
//! is newer than ours. `tools/9router/sync.mjs` makes the engine and the list of these services;
//! `tools/9router/host.mjs` is the other side of the conversation here.
//!
//! The engine is a program for Node.js. It runs in a process of its own that may use the network
//! but no files, no other programs and none of our environment. It starts with the first call
//! and ends when nobody has used it for a while. Without Node.js the Rust code goes on.

use crate::executors::{ExecRequest, ExecResponse};
use crate::http::{ExecError, Response, proxy_env};
use base64::Engine as _;
use base64::prelude::BASE64_STANDARD;
use bytes::Bytes;
use futures_util::StreamExt;
use http::{HeaderMap, HeaderName, HeaderValue};
use jsval::{Js, Value, env::now_ms, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

/// `{version, commit, js: [service], new: [service], flows: {service: flow}, sha256}`
static INFO: LazyLock<Value> = LazyLock::new(|| jsval::parse(include_str!("../assets/9router/engine.json")).unwrap_or_default());
static CODE: &[u8] = include_bytes!("../assets/9router/engine.mjs.gz");
/// The first version whose permissions hold without a warning.
const OLDEST_NODE: (u32, u32) = (22, 13);
const START: Duration = Duration::from_secs(30);
const CALL: Duration = Duration::from_secs(120);
const IDLE_MS: i64 = 10 * 60 * 1000;

/// Whether 9Router has newer code for `provider` than we do.
pub fn is_newer(provider: &str) -> bool {
    // Tests choose for themselves.
    if cfg!(debug_assertions) && let Ok(list) = std::env::var("RORCHESTRATOR_JS") {
        return list.split(',').any(|p| p == provider);
    }
    INFO.at("js").items().iter().any(|p| p.eq_str(provider))
}

/// Whether there is no Rust code for it at all.
pub fn is_only_here(provider: &str) -> bool {
    INFO.at("new").items().iter().any(|p| p.eq_str(provider))
}

/// How a service signs in that the Rust code does not know.
pub fn flow(provider: &str) -> Option<&'static str> {
    INFO.at("flows").at(provider).non_empty()
}

/// Whether calls for `provider` go to the engine.
pub async fn serves(provider: &str) -> Result<bool, ExecError> {
    if !is_newer(provider) {
        return Ok(false);
    }
    if node().await.is_some() {
        return Ok(true);
    }
    if is_only_here(provider) { Err(ExecError::new(needs_node())) } else { Ok(false) }
}

pub fn needs_node() -> String {
    format!("This service needs Node.js {}.{} or newer on the computer of ROrchestrator: https://nodejs.org", OLDEST_NODE.0, OLDEST_NODE.1)
}

/// Whether the engine can run here.
pub async fn is_available() -> bool {
    node().await.is_some()
}

#[derive(Clone)]
struct Node {
    file: PathBuf,
    version: (u32, u32),
}

/// The installed Node.js. A missing one is looked for again after a minute.
async fn node() -> Option<Node> {
    static FOUND: tokio::sync::Mutex<Option<(Instant, Option<Node>)>> = tokio::sync::Mutex::const_new(None);
    let mut found = FOUND.lock().await;
    if let Some((_, node)) = found.as_ref().filter(|(at, node)| node.is_some() || at.elapsed() < Duration::from_secs(60)) {
        return node.clone();
    }
    let name = if cfg!(windows) { "node.exe" } else { "node" };
    let usual: &[&str] = if cfg!(windows) { &["C:\\Program Files\\nodejs"] } else { &["/usr/local/bin", "/opt/homebrew/bin", "/usr/bin"] };
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut places: Vec<PathBuf> = std::env::split_paths(&path).filter(|d| d.is_absolute()).chain(usual.iter().map(PathBuf::from)).collect();
    // Tests need a computer without it.
    if cfg!(debug_assertions) && std::env::var_os("RORCHESTRATOR_NO_NODE").is_some() {
        places.clear();
    }
    let mut best = None;
    for file in places.into_iter().map(|d| d.join(name)).filter(|f| f.is_file()) {
        let mut c = Command::new(&file);
        c.arg("--version").stdin(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true);
        #[cfg(windows)]
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        let Ok(Ok(out)) = tokio::time::timeout(Duration::from_secs(10), c.output()).await else { continue };
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let mut numbers = text.trim().trim_start_matches('v').split('.').map(|n| n.parse::<u32>().unwrap_or(0));
        let version = (numbers.next().unwrap_or(0), numbers.next().unwrap_or(0));
        if version >= OLDEST_NODE {
            best = Some(Node { file, version });
            break;
        }
    }
    *found = Some((Instant::now(), best.clone()));
    best
}

type Calls = Arc<Mutex<HashMap<u64, UnboundedSender<Value>>>>;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A running engine. It ends when the last of these goes, because its input closes.
struct Running {
    to: UnboundedSender<String>,
    calls: Calls,
    next: AtomicU64,
    used: AtomicI64,
    alive: Arc<AtomicBool>,
    proxies: Vec<(&'static str, String)>,
}

static ENGINE: tokio::sync::Mutex<Option<Arc<Running>>> = tokio::sync::Mutex::const_new(None);

async fn engine() -> Result<Arc<Running>, ExecError> {
    let mut slot = ENGINE.lock().await;
    let proxies = proxy_env();
    if let Some(running) = slot.as_ref().filter(|r| r.alive.load(Ordering::Acquire) && r.proxies == proxies) {
        return Ok(running.clone());
    }
    // Calls that still run keep the old one until they are done.
    let running = start(proxies).await.map_err(|e| ExecError::new(format!("The JavaScript of 9Router does not start: {e}")))?;
    *slot = Some(running.clone());
    Ok(running)
}

/// Unpacks the engine into the data directory, unless it is there already as it should be.
fn unpack() -> Result<PathBuf, String> {
    let wanted = INFO.at("sha256").text();
    let sum = |bytes: &[u8]| hex(&Sha256::digest(bytes));
    let dir = rorchestrator_db::data_dir::data_dir().join("engine");
    let file = dir.join(format!("9router-{}.mjs", wanted.get(..16).ok_or("no engine")?));
    if std::fs::read(&file).is_ok_and(|b| sum(&b) == wanted) {
        return Ok(file);
    }
    let mut code = Vec::new();
    flate2::read::GzDecoder::new(CODE).read_to_end(&mut code).map_err(|e| e.to_string())?;
    if sum(&code) != wanted {
        return Err("the engine is damaged".into());
    }
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    for old in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        let _ = std::fs::remove_file(old.path());
    }
    let part = dir.join(format!("{}.part", jsval::env::uuid()));
    std::fs::write(&part, code).and_then(|()| std::fs::rename(&part, &file)).map_err(|e| e.to_string())?;
    Ok(file)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn command(node: &Node, file: &Path, proxies: &[(&'static str, String)]) -> Command {
    let mut c = Command::new(&node.file);
    // No files but itself, no programs, no threads, no add-ons.
    c.arg("--permission").arg(format!("--allow-fs-read={}", file.display())).arg("--no-warnings");
    if node.version.0 >= 25 {
        c.arg("--allow-net");
    }
    if node.version >= (22, 15) && node.version.0 != 23 {
        // Behind an antivirus or a company proxy.
        c.arg("--use-system-ca");
    }
    c.arg(file).current_dir(file.parent().unwrap_or(file)).env_clear();
    for name in ["SystemRoot", "SYSTEMROOT", "TZ", "LANG", "NODE_EXTRA_CA_CERTS"] {
        if let Some(value) = std::env::var_os(name) {
            c.env(name, value);
        }
    }
    c.envs(proxies.iter().map(|(name, value)| (name, value)));
    c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
    #[cfg(windows)]
    c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    c
}

async fn start(proxies: Vec<(&'static str, String)>) -> Result<Arc<Running>, String> {
    let node = node().await.ok_or_else(needs_node)?;
    let file = tokio::task::spawn_blocking(unpack).await.map_err(|e| e.to_string())??;
    let mut child = command(&node, &file, &proxies).spawn().map_err(|e| e.to_string())?;
    let (mut input, output) = (child.stdin.take().ok_or("no input")?, child.stdout.take().ok_or("no output")?);
    let mut lines = BufReader::new(output).lines();
    let first = tokio::time::timeout(START, lines.next_line()).await.map_err(|_| "it does not answer")?;
    let first = first.map_err(|e| e.to_string())?.and_then(|l| jsval::parse(&l)).unwrap_or_default();
    if !first.at("ready").truthy() {
        return Err("it ended at once".into());
    }

    let (to, mut from) = unbounded_channel::<String>();
    let (calls, alive) = (Calls::default(), Arc::new(AtomicBool::new(true)));
    tokio::spawn(async move {
        while let Some(line) = from.recv().await {
            if input.write_all(line.as_bytes()).await.is_err() || input.flush().await.is_err() {
                break;
            }
        }
    });
    let (waiting, running) = (calls.clone(), alive.clone());
    tokio::spawn(async move {
        while let Ok(Some(line)) = lines.next_line().await {
            let Some(answer) = jsval::parse(&line) else { continue };
            let id = answer.at("id").as_u64().unwrap_or(0);
            let last = answer.has("done") || answer.has("error");
            let mut all = lock(&waiting);
            let to = if last { all.remove(&id) } else { all.get(&id).cloned() };
            drop(all);
            if let Some(to) = to {
                let _ = to.send(answer);
            }
        }
        running.store(false, Ordering::Release);
        // Whoever still waits learns that nothing more comes.
        lock(&waiting).clear();
        let _ = child.kill().await;
    });
    let engine = Arc::new(Running { to, calls, next: AtomicU64::new(1), used: AtomicI64::new(now_ms()), alive, proxies });
    tokio::spawn(end_when_idle(Arc::downgrade(&engine)));
    Ok(engine)
}

async fn end_when_idle(engine: Weak<Running>) {
    loop {
        tokio::time::sleep(Duration::from_secs(60)).await;
        let mut slot = ENGINE.lock().await;
        let Some(running) = engine.upgrade() else { return };
        if lock(&running.calls).is_empty() && now_ms() - running.used.load(Ordering::Relaxed) > IDLE_MS {
            if slot.as_ref().is_some_and(|s| Arc::ptr_eq(s, &running)) {
                *slot = None;
            }
            return;
        }
    }
}

/// One call. When it is dropped early, the engine stops working on it.
struct Turn {
    id: u64,
    answers: UnboundedReceiver<Value>,
    engine: Arc<Running>,
    done: bool,
}

impl Turn {
    async fn new(call: &str, args: Value) -> Result<Self, ExecError> {
        let engine = engine().await?;
        let id = engine.next.fetch_add(1, Ordering::Relaxed);
        let (to, answers) = unbounded_channel();
        lock(&engine.calls).insert(id, to);
        let turn = Turn { id, answers, engine, done: false };
        let line = jsval::stringify(&json!({"id": id, "call": call, "args": args}));
        turn.engine.to.send(line + "\n").map_err(|_| ExecError::new("The JavaScript of 9Router has ended"))?;
        Ok(turn)
    }

    /// The next part, or why there is none.
    async fn next(&mut self) -> Result<Value, String> {
        let Some(answer) = self.answers.recv().await else {
            self.done = true;
            return Err("The JavaScript of 9Router has ended".into());
        };
        self.done = answer.has("done") || answer.has("error");
        match answer.at("error").as_str() {
            Some(problem) => Err(problem.to_string()),
            None => Ok(answer),
        }
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        self.engine.used.store(now_ms(), Ordering::Relaxed);
        if !self.done {
            lock(&self.engine.calls).remove(&self.id);
            let _ = self.engine.to.send(format!("{{\"id\":{},\"cancel\":true}}\n", self.id));
        }
    }
}

/// Asks for one value: `refresh`, `authorize`, `exchange`, `device` or `poll`.
pub async fn call(name: &str, args: Value) -> Result<Value, ExecError> {
    let work = async {
        let mut turn = Turn::new(name, args).await?;
        turn.next().await.map(|v| v.at("done").clone()).map_err(ExecError::new)
    };
    tokio::time::timeout(CALL, work).await.unwrap_or_else(|_| Err(ExecError::new("The service did not answer in time")))
}

/// `executor.execute(args)`
pub async fn execute(req: ExecRequest) -> Result<ExecResponse, ExecError> {
    let args = json!({
        "provider": req.provider, "model": req.model, "body": req.body, "stream": req.stream, "credentials": req.credentials, "proxy": req.proxy,
        "overrides": req.overrides, "sessionId": req.session_id, "clientTool": req.client_tool, "buffersJson": req.buffers_json,
    });
    let mut turn = Turn::new("execute", args).await?;
    let first = turn.next().await.map_err(ExecError::new)?;
    let head = first.at("head");
    let status = head.at("status").as_u64().and_then(|s| u16::try_from(s).ok()).filter(|s| (200..600).contains(s));
    let status = status.ok_or_else(|| ExecError::new("The JavaScript of 9Router gave no answer"))?;
    let mut headers = HeaderMap::new();
    for pair in head.at("headers").items() {
        if let (Ok(name), Ok(value)) = (HeaderName::try_from(pair.nth(0).text()), HeaderValue::from_str(pair.nth(1).text())) {
            headers.append(name, value);
        }
    }
    let body = futures_util::stream::unfold(Some(turn), |turn| async move {
        let mut turn = turn?;
        match turn.next().await {
            Ok(part) if part.has("chunk") => {
                let bytes = BASE64_STANDARD.decode(part.at("chunk").text()).unwrap_or_default();
                Some((Ok(Bytes::from(bytes)), Some(turn)))
            }
            Ok(_) => None,
            Err(problem) => Some((Err(problem), None)),
        }
    });
    Ok(ExecResponse {
        response: Response { status, headers, body: body.boxed() },
        url: head.at("url").text().into(),
        headers: head.at("sent").clone(),
        body: head.at("body").clone(),
    })
}
