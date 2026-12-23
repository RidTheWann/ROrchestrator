//! A client for MCP servers: programs that talk over their input and output, and
//! addresses that answer HTTP. One connection per server, shared by all chats.

use super::extensions::{Launch, Server};
use crate::api::system::process::{command, detach, id, kill_group, which};
use futures_util::StreamExt;
use jsval::{Js, JsMut, Value, json, stringify};
use rorchestrator_exec::http::{Request, fetch};
use std::collections::HashMap;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;

const VERSION: &str = "2025-06-18";
/// The first start may download the program.
const START: Duration = Duration::from_secs(90);
const CALL: Duration = Duration::from_secs(600);
/// Of the server's own configuration, never for a program it starts.
pub const PRIVATE: [&str; 6] = ["JWT_SECRET", "INITIAL_PASSWORD", "API_KEY_SECRET", "MACHINE_ID_SALT", "DATA_DIR", "PORT"];

pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

enum Wire {
    Program { pid: i32, input: mpsc::UnboundedSender<String>, waiting: Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>> },
    Http { url: String, headers: Vec<(String, String)>, session: Mutex<Option<String>> },
}

pub struct Connection {
    pub name: String,
    pub tools: Vec<Value>,
    wire: Wire,
    next: AtomicU64,
}

impl Drop for Connection {
    fn drop(&mut self) {
        if let Wire::Program { pid, .. } = &self.wire {
            kill_group(*pid);
        }
    }
}

#[derive(Clone)]
pub enum State {
    Starting,
    Ready(Arc<Connection>),
    Failed(String),
}

struct Entry {
    print: String,
    state: State,
}

static ENTRIES: LazyLock<Mutex<HashMap<String, Entry>>> = LazyLock::new(Mutex::default);

/// How a server is doing, for the panel.
pub fn status(id: &str) -> Value {
    match lock(&ENTRIES).get(id).map(|e| &e.state) {
        None => json!({"state": "off"}),
        Some(State::Starting) => json!({"state": "starting"}),
        Some(State::Ready(c)) => json!({"state": "ready", "tools": c.tools.iter().map(|t| t.at("name")).collect::<Vec<_>>()}),
        Some(State::Failed(e)) => json!({"state": "failed", "error": e}),
    }
}

pub fn disconnect(id: &str) {
    lock(&ENTRIES).remove(id);
}

/// Before the server exits.
pub fn end_all() {
    lock(&ENTRIES).clear();
}

/// The connection, made now if there is none. A failure is kept until `again`.
pub async fn connect(server: &Server, again: bool) -> Result<Arc<Connection>, String> {
    let print = server.fingerprint();
    loop {
        {
            let mut entries = lock(&ENTRIES);
            match entries.get(&server.id).filter(|e| e.print == print).map(|e| e.state.clone()) {
                Some(State::Ready(c)) if c.alive() => return Ok(c),
                Some(State::Failed(e)) if !again => return Err(e),
                Some(State::Starting) => {}
                _ => {
                    entries.insert(server.id.clone(), Entry { print: print.clone(), state: State::Starting });
                    break;
                }
            }
        }
        // Another chat is starting it.
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    // A stopped chat must not leave it "starting" for ever.
    let server = server.clone();
    let task = tokio::spawn(async move {
        let made = timeout(START, start(&server)).await.unwrap_or_else(|_| Err("It did not answer in time".into())).map(Arc::new);
        let mut entries = lock(&ENTRIES);
        // Switched off meanwhile.
        if let Some(entry) = entries.get_mut(&server.id) {
            entry.state = match &made {
                Ok(c) => State::Ready(c.clone()),
                Err(e) => State::Failed(e.clone()),
            };
        }
        made
    });
    task.await.unwrap_or_else(|e| Err(e.to_string()))
}

async fn start(server: &Server) -> Result<Connection, String> {
    if !server.missing.is_empty() {
        return Err(format!("Needs a value for {}. Set it up in {}, or as an environment variable.", server.missing.join(", "), server.sources.join(" or ")));
    }
    let wire = match &server.launch {
        Launch::Not(why) => return Err(why.clone()),
        Launch::Http { url, headers } => Wire::Http { url: url.clone(), headers: headers.clone(), session: Mutex::default() },
        Launch::Program { command, args, env, cwd } => program(&server.name, command, args, env, cwd.as_deref())?,
    };
    let mut c = Connection { name: server.name.clone(), tools: Vec::new(), wire, next: AtomicU64::new(1) };
    let hello = json!({"protocolVersion": VERSION, "capabilities": {}, "clientInfo": {"name": "ROrchestrator", "version": env!("CARGO_PKG_VERSION")}});
    c.request("initialize", hello).await?;
    c.notify("notifications/initialized").await;
    let mut cursor = Value::Null;
    for _ in 0..20 {
        let page = c.request("tools/list", if cursor.is_null() { json!({}) } else { json!({"cursor": cursor}) }).await?;
        c.tools.extend(page.at("tools").items().iter().filter(|t| t.at("name").non_empty().is_some()).cloned());
        cursor = page.at("nextCursor").clone();
        if !cursor.truthy() {
            break;
        }
    }
    Ok(c)
}

fn program(name: &str, program: &str, args: &[String], env: &[(String, String)], cwd: Option<&std::path::Path>) -> Result<Wire, String> {
    let path = env.iter().find(|(k, _)| k.eq_ignore_ascii_case("PATH")).map(|e| e.1.clone()).or_else(|| std::env::var("PATH").ok()).unwrap_or_default();
    // `npx` is `npx.cmd` on Windows, which only a full path finds.
    let file = if program.contains(['/', '\\']) { None } else { which(program.trim_end_matches(".exe"), &path) };
    let mut c = command(file.as_deref().unwrap_or(program));
    detach(&mut c);
    for name in PRIVATE {
        c.env_remove(name);
    }
    c.args(args).envs(env.iter().map(|(k, v)| (k, v))).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    if let Some(dir) = cwd.filter(|d| d.is_dir()) {
        c.current_dir(dir);
    }
    let mut child = c.spawn().map_err(|e| format!("Cannot start {program}: {e}"))?;
    let pid = id(&child);
    let (Some(mut stdin), Some(stdout), Some(stderr)) = (child.stdin.take(), child.stdout.take(), child.stderr.take()) else {
        return Err("Cannot talk to the program".into());
    };
    let (input, mut lines) = mpsc::unbounded_channel::<String>();
    tokio::spawn(async move {
        while let Some(line) = lines.recv().await {
            if stdin.write_all(line.as_bytes()).await.is_err() || stdin.flush().await.is_err() {
                break;
            }
        }
    });
    let label = name.to_string();
    tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            tracing::debug!("[mcp:{label}] {line}");
        }
    });
    let waiting: Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>> = Arc::default();
    let (answers, back) = (waiting.clone(), input.clone());
    tokio::spawn(async move {
        let mut out = BufReader::new(stdout);
        let mut line = Vec::new();
        while let Ok(1..) = out.read_until(b'\n', &mut line).await {
            // Some programs also print other things.
            if let Some(message) = jsval::parse_body(&line) {
                receive(&message, &answers, &back);
            }
            line.clear();
        }
        let _ = child.wait().await;
        // Whoever waits learns that there is no answer.
        lock(&answers).clear();
    });
    Ok(Wire::Program { pid, input, waiting })
}

fn receive(message: &Value, waiting: &Mutex<HashMap<u64, oneshot::Sender<Value>>>, back: &mpsc::UnboundedSender<String>) {
    let id = message.at("id");
    if message.at("method").is_string() {
        if !id.is_null() {
            let _ = back.send(stringify(&reply(message)) + "\n");
        }
    } else if let Some(answer) = id.as_u64().and_then(|id| lock(waiting).remove(&id)) {
        let _ = answer.send(message.clone());
    }
}

/// What the server asks of us: we have nothing to offer but that we are here.
fn reply(message: &Value) -> Value {
    let id = message.at("id");
    match message.at("method").text() {
        "ping" => json!({"jsonrpc": "2.0", "id": id, "result": {}}),
        "roots/list" => json!({"jsonrpc": "2.0", "id": id, "result": {"roots": []}}),
        _ => json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "Method not found"}}),
    }
}

impl Connection {
    fn alive(&self) -> bool {
        match &self.wire {
            Wire::Program { input, .. } => !input.is_closed(),
            Wire::Http { .. } => true,
        }
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let message = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let answer = match &self.wire {
            Wire::Program { input, waiting, .. } => {
                let (tx, rx) = oneshot::channel();
                lock(waiting).insert(id, tx);
                input.send(stringify(&message) + "\n").map_err(|_| "The program has ended")?;
                rx.await.map_err(|_| "The program has ended")?
            }
            Wire::Http { .. } => self.post(&message, Some(id)).await?,
        };
        if answer.at("error").truthy() {
            return Err(answer.at("error").at("message").non_empty().unwrap_or("The server reported an error").to_string());
        }
        Ok(answer.at("result").clone())
    }

    async fn notify(&self, method: &str) {
        let message = json!({"jsonrpc": "2.0", "method": method});
        match &self.wire {
            Wire::Program { input, .. } => {
                let _ = input.send(stringify(&message) + "\n");
            }
            Wire::Http { .. } => {
                let _ = self.post(&message, None).await;
            }
        }
    }

    /// Streamable HTTP: the answer is JSON, or an event stream that has it.
    async fn post(&self, message: &Value, id: Option<u64>) -> Result<Value, String> {
        let Wire::Http { url, headers, session } = &self.wire else { return Err("Not an address".into()) };
        let mut all = json!({
            "Content-Type": "application/json", "Accept": "application/json, text/event-stream",
            "User-Agent": "ROrchestrator", "MCP-Protocol-Version": VERSION,
        });
        for (name, value) in headers {
            all.set(name, value.clone());
        }
        if let Some(session) = lock(session).clone() {
            all.set("Mcp-Session-Id", session);
        }
        let res = fetch(Request::post(url.clone(), all, stringify(message)), &Value::Null).await.map_err(|e| format!("Cannot reach it: {}", e.message))?;
        if let Some(new) = res.header("mcp-session-id") {
            *lock(session) = Some(new.to_string());
        }
        match res.status {
            200..300 => {}
            401 | 403 => return Err("It asks for a sign-in, which only the program that set it up can do".into()),
            404 if lock(session).take().is_some() => return Err("Its session has ended. Try again.".into()),
            status => return Err(format!("It answered HTTP {status}")),
        }
        let Some(id) = id else { return Ok(Value::Null) };
        let mine = |v: &Value| v.at("id").as_u64() == Some(id) && !v.at("method").is_string();
        if !res.header("content-type").unwrap_or_default().contains("event-stream") {
            let found = res.json().await.ok_or("It did not answer with JSON")?;
            return if found.is_array() { found.items().iter().find(|v| mine(v)).cloned() } else { Some(found) }.ok_or_else(|| "It did not answer".into());
        }
        let (mut body, mut buffer) = (res.body, Vec::new());
        while let Some(chunk) = body.next().await {
            buffer.extend_from_slice(&chunk?);
            while let Some(end) = buffer.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = buffer.drain(..=end).collect();
                let line = String::from_utf8_lossy(&line);
                if let Some(found) = line.trim_end().strip_prefix("data:").and_then(jsval::parse).filter(mine) {
                    return Ok(found);
                }
            }
        }
        Err("It ended without an answer".into())
    }

    /// `tools/call`: the text of the answer, its pictures as data URLs, and whether it is an error.
    pub async fn call(&self, tool: &str, args: Value) -> Result<(String, Vec<String>, bool), String> {
        let args = if args.is_object() { args } else { json!({}) };
        let result = timeout(CALL, self.request("tools/call", json!({"name": tool, "arguments": args}))).await.map_err(|_| "It did not answer in time")??;
        let (mut texts, mut images) = (Vec::new(), Vec::new());
        for part in result.at("content").items() {
            match part.at("type").text() {
                "text" => texts.push(part.at("text").text().to_string()),
                "image" => images.push(format!("data:{};base64,{}", part.at("mimeType").non_empty().unwrap_or("image/png"), part.at("data").text())),
                "resource" => texts.push(part.at("resource").at("text").non_empty().unwrap_or(part.at("resource").at("uri").text()).to_string()),
                "resource_link" => texts.push(part.at("uri").text().to_string()),
                other => texts.push(format!("[{other}]")),
            }
        }
        if texts.is_empty() && result.at("structuredContent").truthy() {
            texts.push(stringify(result.at("structuredContent")));
        }
        Ok((texts.join("\n"), images, result.at("isError").truthy()))
    }
}
