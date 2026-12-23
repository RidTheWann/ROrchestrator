//! Local MCP servers over SSE (`lib/mcp/stdioSseBridge.js`, `api/mcp/*`): one
//! child per plugin, whose JSON-RPC lines go to every open session.

use super::process::{command, detach, id, kill_group, which};
use super::tunnel::lock;
use crate::json_error;
use axum::body::Body;
use axum::extract::Path;
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use futures_util::stream::unfold;
use http::{StatusCode, header};
use jsval::{Js, JsMut, Value, env::uuid, len16, re, slice16, stringify, trim};
use std::collections::HashMap;
use std::convert::Infallible;
use std::process::Stdio;
use std::sync::{LazyLock, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

/// `LOCAL_STDIO_PLUGINS`: name, program, arguments. Nothing else can be started.
const PLUGINS: [(&str, &str, &[&str]); 1] = [("browsermcp", "browsermcp", &[])];

struct Bridge {
    pid: i32,
    stdin: UnboundedSender<String>,
    sessions: HashMap<String, UnboundedSender<String>>,
}

static BRIDGES: LazyLock<Mutex<HashMap<&'static str, Bridge>>> = LazyLock::new(Default::default);

fn plugin_name(name: &str) -> Option<&'static str> {
    PLUGINS.iter().map(|p| p.0).find(|p| *p == name)
}

fn spawn(name: &'static str) -> Result<Bridge, String> {
    let (_, program, args) = PLUGINS.into_iter().find(|p| p.0 == name).ok_or("Unknown local plugin")?;
    let path = std::env::var("PATH").unwrap_or_default();
    let file = which(program, &path).ok_or_else(|| format!("spawn {program} ENOENT"))?;
    let mut c = command(file);
    c.args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    // End the plugin and its children together.
    detach(&mut c);
    let mut child = c.spawn().map_err(|e| format!("spawn {program}: {e}"))?;
    let pid = id(&child);

    let (stdin, mut lines) = unbounded_channel::<String>();
    if let Some(mut pipe) = child.stdin.take() {
        tokio::spawn(async move {
            while let Some(line) = lines.recv().await {
                if pipe.write_all(line.as_bytes()).await.is_err() {
                    break;
                }
            }
        });
    }
    if let Some(pipe) = child.stderr.take() {
        tokio::spawn(async move {
            let mut lines = BufReader::new(pipe).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                tracing::info!("[mcp:{name}] {line}");
            }
        });
    }
    let output = child.stdout.take();
    tokio::spawn(async move {
        if let Some(pipe) = output {
            let mut pipe = BufReader::new(pipe);
            let mut line = Vec::new();
            while let Ok(1..) = pipe.read_until(b'\n', &mut line).await {
                broadcast(name, pid, trim(&String::from_utf8_lossy(&line)));
                line.clear();
            }
        }
        let code = child.wait().await.ok().and_then(|s| s.code());
        tracing::info!("[mcp:{name}] exited {code:?}");
        let mut bridges = lock(&BRIDGES);
        if bridges.get(name).is_some_and(|b| b.pid == pid) {
            bridges.remove(name);
        }
    });
    Ok(Bridge { pid, stdin, sessions: HashMap::new() })
}

fn broadcast(name: &str, pid: i32, line: &str) {
    if line.is_empty() {
        return;
    }
    let frame = format!("event: message\ndata: {}\n\n", filter_frame(line));
    if let Some(bridge) = lock(&BRIDGES).get(name).filter(|b| b.pid == pid) {
        for session in bridge.sessions.values() {
            let _ = session.send(frame.clone());
        }
    }
}

/// One listening client. The last one to leave ends the child.
struct Session {
    name: &'static str,
    id: String,
    frames: UnboundedReceiver<String>,
    /// Keeps the stream open, silent, when the child ends by itself.
    _open: UnboundedSender<String>,
}

impl Drop for Session {
    fn drop(&mut self) {
        let mut bridges = lock(&BRIDGES);
        let Some(bridge) = bridges.get_mut(self.name) else { return };
        if bridge.sessions.remove(&self.id).is_some() && bridge.sessions.is_empty() {
            kill_group(bridge.pid);
            bridges.remove(self.name);
        }
    }
}

fn open_session(name: &'static str) -> Result<Session, String> {
    let mut bridges = lock(&BRIDGES);
    if !bridges.contains_key(name) {
        bridges.insert(name, spawn(name)?);
    }
    let (tx, frames) = unbounded_channel();
    let id = uuid();
    // Where the client posts its messages.
    let _ = tx.send(format!("event: endpoint\ndata: /api/mcp/{name}/message?sessionId={id}\n\n"));
    if let Some(bridge) = bridges.get_mut(name) {
        bridge.sessions.insert(id.clone(), tx.clone());
    }
    Ok(Session { name, id, frames, _open: tx })
}

/// Before the server exits.
pub fn end_all() {
    for (_, bridge) in lock(&BRIDGES).drain() {
        kill_group(bridge.pid);
    }
}

pub async fn sse(Path(plugin): Path<String>) -> Response {
    let Some(name) = plugin_name(&plugin) else {
        let text = [(header::CONTENT_TYPE, "text/plain;charset=UTF-8")];
        return (StatusCode::NOT_FOUND, text, format!("Unknown plugin: {plugin}")).into_response();
    };
    let session = match open_session(name) {
        Ok(session) => session,
        Err(e) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
    };
    let stream = unfold(session, |mut session| async {
        let frame = session.frames.recv().await?;
        Some((Ok::<_, Infallible>(frame), session))
    });
    let headers = [
        (header::CONTENT_TYPE, "text/event-stream"),
        (header::CACHE_CONTROL, "no-cache, no-transform"),
        (header::HeaderName::from_static("x-accel-buffering"), "no"),
    ];
    (headers, Body::from_stream(stream)).into_response()
}

pub async fn message(Path(plugin): Path<String>, body: Bytes) -> Response {
    let Some(name) = plugin_name(&plugin) else {
        return json_error(StatusCode::NOT_FOUND, &format!("Unknown plugin: {plugin}"));
    };
    let Some(message) = jsval::parse_body(&body) else {
        return json_error(StatusCode::INTERNAL_SERVER_ERROR, "Invalid JSON body");
    };
    let line = format!("{}\n", stringify(&message));
    let sent = lock(&BRIDGES).get(name).is_some_and(|b| b.stdin.send(line).is_ok());
    if sent {
        StatusCode::ACCEPTED.into_response()
    } else {
        json_error(StatusCode::INTERNAL_SERVER_ERROR, &format!("Bridge not running: {name}"))
    }
}

// ---- shorter page snapshots ----

const MAX_TEXT: usize = 50_000;
const COLLAPSE_THRESHOLD: usize = 30;
const KEEP_HEAD: usize = 10;
const KEEP_TAIL: usize = 5;

/// Shortens the text blocks of a tool result; other lines pass as they are.
fn filter_frame(line: &str) -> String {
    let Some(mut msg) = jsval::parse(line) else { return line.into() };
    let mut changed = false;
    if let Some(content) = msg.get_mut("result").and_then(|r| r.get_mut("content")).and_then(Value::as_array_mut) {
        for item in content.iter_mut().filter(|i| i.at("type").eq_str("text")) {
            let text = item.at("text").text();
            let short = filter_text(text);
            if short != text {
                item.set("text", short);
                changed = true;
            }
        }
    }
    if changed { stringify(&msg) } else { line.into() }
}

/// `smartFilterText`
fn filter_text(text: &str) -> String {
    if len16(text) < 2000 {
        return text.into();
    }
    let out = re!(r"^\s*-\s*generic:?\s*$", "gm").sub(text, "");
    let out = re!(r#"^\s*-\s*text:\s*""\s*$"#, "gm").sub(&out, "");
    let out = collapse_repeated(&out);
    if len16(&out) <= MAX_TEXT {
        return out;
    }
    let head = slice16(&out, 0, Some(MAX_TEXT as i64 - 300));
    let cut = len16(text) as i64 - len16(&head) as i64;
    format!(
        "{head}\n\n... [truncated {cut} chars by rorchestrator bridge. Page is large; ask user to scroll/navigate to a specific section, or click an element with the refs shown above]"
    )
}

/// Keeps the ends of a long run of siblings: list items with the same indent
/// and role, and whatever is nested in them.
fn collapse_repeated(text: &str) -> String {
    let lines: Vec<&str> = text.split('\n').collect();
    let items: Vec<Option<(&str, &str)>> = lines
        .iter()
        .map(|l| re!(r"^(\s*)-\s*([a-zA-Z]+)\b").exec(l).and_then(|m| Some((m.get(1)?, m.get(2)?))))
        .collect();
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let copy = |out: &mut Vec<String>, from: usize, to: usize| {
            out.extend(lines.iter().take(to).skip(from).map(|l| l.to_string()));
        };
        let Some(first @ (indent, role)) = items.get(i).copied().flatten() else {
            copy(&mut out, i, i + 1);
            i += 1;
            continue;
        };
        let nested = |l: &str| l.strip_prefix(indent).is_some_and(|rest| rest.starts_with([' ', '\t']));
        let len = lines.iter().zip(&items).skip(i).take_while(|(l, item)| **item == Some(first) || nested(l)).count();
        let end = i + len;
        if len >= COLLAPSE_THRESHOLD {
            let siblings = |from: usize| items.iter().enumerate().skip(from).filter(|(_, item)| **item == Some(first));
            let head_end = siblings(i).nth(KEEP_HEAD).map_or(lines.len(), |(k, _)| k);
            // Looks from the first line on, like the JS.
            let before: Vec<usize> = siblings(0).map(|(k, _)| k).take_while(|k| *k < end).collect();
            let tail = before.len().checked_sub(KEEP_TAIL).filter(|n| *n > 0);
            let tail_start = tail.and_then(|n| before.get(n).copied()).unwrap_or(end);
            copy(&mut out, i, head_end);
            out.push(format!(
                "{indent}... [{} similar \"{role}\" items omitted by rorchestrator bridge]",
                len - KEEP_HEAD - KEEP_TAIL
            ));
            copy(&mut out, tail_start, end);
        } else {
            copy(&mut out, i, end);
        }
        i = end;
    }
    out.join("\n")
}
