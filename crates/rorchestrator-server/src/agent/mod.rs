//! Agent Chat: a coding agent in the dashboard and in the desktop program. It works in
//! a folder of this computer, with any model of the gateway, and with the skills,
//! plugins and MCP servers that the user has installed for other agents.
//!
//! What it may do depends on who asks. Files, commands, skills and MCP servers are for
//! a user on this computer; everyone else gets a plain chat. Changes and commands wait
//! for a yes unless the user chose otherwise, see [`tools::permit`]. A phone that the user has
//! paired goes on with the chats of this computer, see [`remote`].

mod chats;
mod enhance;
mod extensions;
mod files;
mod mcp;
mod proof;
pub mod remote;
mod rgecosystem;
mod room;
mod run;
mod team;
mod tools;
mod voice;
mod web;

use crate::client_ip::{Client, first, is_loopback_name};
use crate::{auth, json as reply, json_error};
use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, Path, Query, Request};
use axum::middleware::{Next, from_fn};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Router};
pub use chats::is_busy;
use chats::{Answer, Chat, Input};
use extensions::Launch;
use http::{HeaderMap, Method, StatusCode, header};
use jsval::{Js, JsMut, Value, json};
use std::collections::HashMap;
use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;
use tokio::sync::broadcast::error::{RecvError, TryRecvError};

/// Tells browsers on other computers apart.
pub const COOKIE: &str = "ror_agent_session";
const MAX_TEXT: usize = 200_000;
const MAX_IMAGE: usize = 7 << 20;

pub fn routes() -> Router {
    Router::new()
        .route("/api/agent/threads", get(threads))
        .route("/api/agent/threads/{id}", post(change).delete(delete))
        .route("/api/agent/threads/{id}/events", get(events))
        .route("/api/agent/threads/{id}/send", post(send).layer(DefaultBodyLimit::max(6 * MAX_IMAGE + 8 * MAX_TEXT)))
        .route("/api/agent/threads/{id}/answer", post(answer))
        .route("/api/agent/threads/{id}/stop", post(stop_turn))
        .route("/api/agent/threads/{id}/retry", post(retry))
        .route("/api/agent/threads/{id}/undo", post(undo))
        .route("/api/agent/threads/{id}/rewind", post(rewind))
        .route("/api/agent/threads/{id}/compact", post(compact))
        .route("/api/agent/voice", get(voice::list))
        .route("/api/agent/voice/hear", post(voice::hear).layer(DefaultBodyLimit::max(voice::MAX_SOUND)))
        .route("/api/agent/voice/speak", post(voice::speak))
        .route("/api/agent/enhance", post(enhance_draft))
        .route("/api/agent/folders", get(folders).post(new_folder))
        .route("/api/agent/files", get(find))
        .route("/api/agent/extensions", get(installed).post(switch))
        .route("/api/agent/browser", post(browser))
        .route("/api/agent/threads/{id}/next", get(next))
        .route("/api/agent/remote", get(remote::show).post(remote::turn))
        .route("/api/agent/remote/code", post(remote::code))
        .route("/api/agent/remote/devices/{id}", axum::routing::delete(remote::remove))
        .route_layer(from_fn(own_page))
        // Whoever asks here has no chats yet, or none any more.
        .route("/api/remote/pair", post(remote::pair))
        .route("/api/remote/leave", post(remote::leave))
}

/// The setting for [`rgecosystem`].
pub use rgecosystem::{SETTING as SHELL_HELP, is_on as helps_with_shell};

/// Before the server exits.
pub fn stop() {
    mcp::end_all();
    tools::end_background(None);
}

/// Who asks. On this computer the browser and the desktop program see the same chats.
#[derive(Clone)]
pub struct Who {
    pub owner: String,
    /// The work is done with the files and programs of this computer.
    pub local: bool,
    /// A phone that the user has paired asks, and not somebody at this computer.
    pub device: Option<remote::Device>,
}

impl Who {
    /// The user sits at this computer.
    pub fn here(&self) -> bool {
        self.local && self.device.is_none()
    }

    /// The folder to work in. A paired device gets only those in which there are chats already.
    fn folder(&self, path: &str) -> Result<PathBuf, String> {
        if self.device.is_some() && !list(self).iter().any(|c| c.at("folder").eq_str(path)) {
            return Err("Choose this folder on the computer first".into());
        }
        working_folder(path)
    }
}

pub fn who(headers: &HeaderMap, local: bool) -> Option<Who> {
    let claims = auth::session(headers).unwrap_or_default();
    let name = ["samlEmail", "samlName", "oidcEmail", "oidcName"].iter().find_map(|k| claims.at(k).non_empty()).unwrap_or_default();
    let place = if local { "here".to_string() } else { auth::cookie(headers, COOKIE).filter(|c| chats::valid_id(c))? };
    Some(Who { owner: format!("{place}:{name}"), local, device: None })
}

/// The user sits at this computer, and the page is not another site under a name that points here.
pub fn is_here(client: &Client, headers: &HeaderMap) -> bool {
    client.is_local(headers) && first(headers, header::HOST).is_some_and(|h| is_loopback_name(&h))
}

/// Whether a page of this dashboard asks. Another program on this computer has the same host name,
/// so its port must match too.
fn is_own(headers: &HeaderMap, client: &Client, method: &Method) -> bool {
    let host = first(headers, header::HOST).unwrap_or_default();
    let own = match first(headers, header::ORIGIN) {
        Some(origin) => origin.split_once("://").is_some_and(|(_, h)| h.eq_ignore_ascii_case(&host)),
        None => *method == Method::GET && first(headers, "sec-fetch-site").is_none_or(|s| matches!(s.as_str(), "same-origin" | "none")),
    };
    own && (!client.is_direct_loopback() || is_loopback_name(&host))
}

/// Only pages of this dashboard may use these routes.
async fn own_page(Extension(client): Extension<Client>, mut req: Request, next: Next) -> Response {
    let headers = req.headers();
    if !is_own(headers, &client, req.method()) {
        return json_error(StatusCode::FORBIDDEN, "Open Agent Chat in the dashboard");
    }
    let who = match req.extensions().get::<remote::Device>() {
        Some(device) => Some(device.who()),
        None => who(headers, is_here(&client, headers)),
    };
    let Some(who) = who else {
        return json_error(StatusCode::FORBIDDEN, "Reopen Agent Chat to start a new session");
    };
    req.extensions_mut().insert(who);
    next.run(req).await
}

type Reply = Result<Response, (StatusCode, String)>;

fn bad(message: impl Into<String>) -> (StatusCode, String) {
    (StatusCode::BAD_REQUEST, message.into())
}

fn answered(r: Reply) -> Response {
    r.unwrap_or_else(|(status, message)| json_error(status, &message))
}

fn ok(v: &Value) -> Response {
    reply(StatusCode::OK, v)
}

fn body(bytes: &Bytes) -> Value {
    jsval::parse_body(bytes).unwrap_or_default()
}

fn chat(who: &Who, id: &str) -> Result<Chat, (StatusCode, String)> {
    chats::open(&who.owner, id).ok_or((StatusCode::NOT_FOUND, "This chat does not exist any more".into()))
}

/// `{id, title, updated, folder, busy}` for the sidebar.
pub fn list(who: &Who) -> Vec<Value> {
    chats::list(&who.owner)
}

/// Messages and answers, for a page without scripts.
pub fn transcript(who: &Who, id: &str) -> Option<Value> {
    let chat = chats::open(&who.owner, id)?;
    Some(chat.with(|l| json!({"title": l.thread.title, "model": l.thread.model, "keyId": l.thread.key_id, "mode": l.thread.mode, "folder": l.thread.folder, "items": l.thread.items})))
}

pub fn remove(who: &Who, id: &str) {
    chats::delete(&who.owner, id);
}

async fn threads(Extension(who): Extension<Who>) -> Response {
    ok(&json!({"threads": list(&who)}))
}

/// `{title}`, `{mode}` or `{model}`
async fn change(Extension(who): Extension<Who>, Path(id): Path<String>, bytes: Bytes) -> Response {
    let run = || -> Reply {
        let (chat, body) = (chat(&who, &id)?, body(&bytes));
        chat.with(|l| {
            if let Some(title) = body.at("title").non_empty() {
                l.thread.title = title.trim().chars().take(120).collect();
            }
            if let Some(mode) = tools::MODES.iter().find(|m| body.at("mode").eq_str(m)) {
                l.set_mode(mode);
            }
        });
        chat.tell();
        if !chat.with(|l| l.busy) {
            chat.keep();
        }
        Ok(ok(&json!({"success": true})))
    };
    answered(run())
}

async fn delete(Extension(who): Extension<Who>, Path(id): Path<String>) -> Response {
    remove(&who, &id);
    ok(&json!({"success": true}))
}

async fn events(Extension(who): Extension<Who>, Path(id): Path<String>) -> Response {
    let chat = match chat(&who, &id) {
        Ok(c) => c,
        Err(e) => return answered(Err(e)),
    };
    let (all, receiver) = chat.watch();
    let stream = futures_util::stream::unfold((Some(all), receiver, chat), |(first, mut receiver, chat)| async move {
        if let Some(all) = first {
            return Some((Ok::<_, Infallible>(format!("data: {all}\n\n")), (None, receiver, chat)));
        }
        let text = match tokio::time::timeout(Duration::from_secs(15), receiver.recv()).await {
            Err(_) => ": still here\n\n".to_string(),
            Ok(Ok(event)) => format!("data: {event}\n\n"),
            // Too slow: start again from the whole chat.
            Ok(Err(RecvError::Lagged(_))) => {
                let (all, fresh) = chat.watch();
                receiver = fresh;
                format!("data: {all}\n\n")
            }
            Ok(Err(RecvError::Closed)) => return None,
        };
        Some((Ok(text), (None, receiver, chat)))
    });
    let headers = [(header::CONTENT_TYPE, "text/event-stream"), (header::CACHE_CONTROL, "no-store, no-transform"), (header::HeaderName::from_static("x-accel-buffering"), "no")];
    (headers, Body::from_stream(stream)).into_response()
}

/// Where a page is that asks again and again, see [`next`].
struct Line {
    chat: String,
    seq: u64,
    at: i64,
    events: tokio::sync::broadcast::Receiver<Arc<str>>,
}

static LINES: LazyLock<Mutex<HashMap<(String, String), Line>>> = LazyLock::new(Mutex::default);
/// No number is used twice, also not after a restart: a page that has missed an answer must not
/// look like one that has heard it.
static SEQ: LazyLock<AtomicU64> = LazyLock::new(|| AtomicU64::new(jsval::env::now_ms() as u64));
/// A page that did not ask for so long starts from the whole chat. It is long enough to get a chat
/// with many pictures over a slow line first.
const LINE_MS: i64 = 600_000;

/// `{seq, events}`: what has happened in a chat since the last question. It is for phones: on their
/// way here there may be a server that holds back an answer until it is complete, so they cannot
/// read an endless one as [`events`] is. `?client=` tells the pages apart and `after` is the last
/// `seq`. When there is nothing new, the answer waits for a while, but not with `now`, by which a
/// page finds out that it is connected again. Without a client it is the whole chat, once.
async fn next(Extension(who): Extension<Who>, Path(id): Path<String>, Query(q): Query<HashMap<String, String>>) -> Response {
    const WAIT: Duration = Duration::from_secs(20);
    const MOST: usize = 1 << 20;
    let answer = |seq: u64, events: &[Arc<str>]| {
        let text = format!(r#"{{"seq":{seq},"events":[{}]}}"#, events.join(","));
        ([(header::CONTENT_TYPE, "application/json"), (header::CACHE_CONTROL, "no-store")], text).into_response()
    };
    let chat = match chat(&who, &id) {
        Ok(c) => c,
        Err(e) => return answered(Err(e)),
    };
    let Some(client) = q.get("client").filter(|c| chats::valid_id(c)) else { return answer(0, &[chat.watch().0]) };
    let key = (who.device.as_ref().map_or(&who.owner, |d| &d.id).clone(), client.clone());
    let after = q.get("after").and_then(|a| a.parse::<u64>().ok()).unwrap_or(0);
    // Taken out while this waits: if the page goes away meanwhile, it begins anew.
    let line = mcp::lock(&LINES).remove(&key).filter(|l| l.chat == id && l.seq == after);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let (mut events, mut found) = match line {
        Some(l) => (l.events, Vec::new()),
        None => {
            let (all, events) = chat.watch();
            (events, vec![all])
        }
    };
    let whole = |found: &mut Vec<Arc<str>>, events: &mut _| {
        let (all, fresh) = chat.watch();
        (*found, *events) = (vec![all], fresh);
    };
    let end = tokio::time::Instant::now() + if q.contains_key("now") { Duration::ZERO } else { WAIT };
    let mut put_out = remote::put_out();
    while found.is_empty() {
        if who.device.as_ref().is_some_and(|d| !remote::is_welcome(&d.id)) {
            return json_error(StatusCode::UNAUTHORIZED, "This device is not connected any more");
        }
        tokio::select! {
            event = events.recv() => match event {
                Ok(event) => {
                    found.push(event);
                    // Words come one by one. They go together as long as nobody notices.
                    tokio::time::sleep(Duration::from_millis(80)).await;
                }
                // Too slow, or the chat was deleted and there is a new one in its place.
                Err(_) => whole(&mut found, &mut events),
            },
            _ = put_out.changed() => {}
            _ = tokio::time::sleep_until(end) => break,
        }
    }
    let mut size = 0;
    while size < MOST {
        match events.try_recv() {
            Ok(event) => {
                size += event.len();
                found.push(event);
            }
            Err(TryRecvError::Lagged(_)) => whole(&mut found, &mut events),
            Err(_) => break,
        }
    }
    let at = jsval::env::now_ms();
    mcp::lock(&LINES).insert(key.clone(), Line { chat: id, seq, at, events });
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(LINE_MS as u64)).await;
        let mut lines = mcp::lock(&LINES);
        if lines.get(&key).is_some_and(|l| l.at == at) {
            lines.remove(&key);
        }
    });
    answer(seq, &found)
}

/// A message, as the page sends it.
pub struct Message {
    pub id: String,
    pub text: String,
    pub draft: String,
    pub images: Vec<String>,
    /// Name and text of attached files.
    pub files: Vec<(String, String)>,
    pub model: String,
    pub key_id: String,
    pub mode: String,
    pub folder: Option<String>,
    /// It takes the place of the message at this index, with all that came after that. `true`: the
    /// files that the agent changed since are put back too.
    pub instead: Option<(usize, bool)>,
    /// It was said in a call, so the answer is read out.
    pub spoken: bool,
    /// Tells this message apart, so that it counts once however often it is sent. May be empty.
    pub once: String,
}

/// The title of a chat that has none: the first line of its first message.
fn first_line(text: &str) -> String {
    text.lines().find(|l| !l.trim().is_empty()).unwrap_or("Attachments").trim().chars().take(80).collect()
}

async fn send(Extension(who): Extension<Who>, Path(id): Path<String>, bytes: Bytes) -> Response {
    let body = body(&bytes);
    let text = |k: &str| body.at(k).text().to_string();
    let message = Message {
        id,
        text: text("text"),
        draft: text("draft"),
        images: body.at("images").items().iter().map(|i| i.text().to_string()).collect(),
        files: body.at("files").items().iter().map(|f| (f.at("name").text().to_string(), f.at("text").text().to_string())).collect(),
        model: text("model"),
        key_id: text("keyId"),
        mode: text("mode"),
        once: text("once"),
        spoken: body.at("spoken").truthy(),
        folder: body.at("folder").as_str().map(str::to_string),
        instead: body.at("instead").as_u64().map(|turn| (turn as usize, body.at("putBack").truthy())),
    };
    answered(accept(&who, message).await.map(|_| ok(&json!({"success": true}))).map_err(bad))
}

/// Takes a message and starts work on it. During work it is read at the next step.
pub async fn accept(who: &Who, m: Message) -> Result<Working, String> {
    let shown = m.text.trim().to_string();
    if m.model.trim().is_empty() || m.model.len() > 512 {
        return Err("Choose a model".into());
    }
    if shown.is_empty() && m.images.is_empty() && m.files.is_empty() {
        return Err("Enter a message".into());
    }
    if shown.len() > MAX_TEXT || m.draft.len() > MAX_TEXT || m.files.len() > 10 || m.files.iter().map(|f| f.1.len()).sum::<usize>() > 2 * MAX_TEXT {
        return Err("The message is too long".into());
    }
    let picture = |i: &String| i.len() <= MAX_IMAGE && ["png", "jpeg", "webp", "gif"].iter().any(|t| i.starts_with(&format!("data:image/{t};base64,")));
    if m.images.len() > 6 || !m.images.iter().all(picture) {
        return Err("Attach up to 6 pictures (PNG, JPEG, WebP or GIF) of at most 5 MB each".into());
    }
    run::key(&m.key_id)?;
    let folder = match m.folder.as_deref().map(str::trim).filter(|f| !f.is_empty() && who.local) {
        Some(f) => Some(who.folder(f)?),
        None => None,
    };
    let chat = match chats::open(&who.owner, &m.id) {
        Some(c) => c,
        None => chats::create(&who.owner, &m.id).ok_or("Invalid chat")?,
    };
    // A phone that did not hear the answer sends the same once more.
    if !m.once.is_empty() && chat.with(|l| l.once == m.once) {
        return Ok(Working(chat));
    }
    let mut text = if who.local { command(&chat, &shown, folder.clone()).await? } else { shown.clone() };
    // Last, so that nothing is lost if one of the things above is wrong.
    let (mut images, mut attached) = (m.images, m.files);
    if let Some((turn, files)) = m.instead {
        let old = run::rewind(&chat, turn, files && who.local, true)?;
        // What was attached stays attached.
        (images, attached) = (old.images, old.files);
    }
    let mut names = Vec::new();
    for (name, content) in &attached {
        let name: String = name.chars().filter(|c| !matches!(c, '"' | '<' | '>') && !c.is_control()).take(200).collect();
        text += &format!("\n\n<file name=\"{name}\">\n{content}\n</file>");
        names.push(name);
    }
    if m.spoken {
        text += voice::SPOKEN;
    }
    chat.with(|l| {
        if l.thread.title.is_empty() {
            l.thread.title = first_line(&shown);
        }
        l.thread.model = m.model.trim().into();
        l.thread.key_id = m.key_id.clone();
        if tools::MODES.contains(&m.mode.as_str()) {
            l.set_mode(&m.mode);
        }
        // The folder of a running turn stays.
        if !l.busy && l.thread.folder != folder {
            l.thread.folder = folder;
            l.seen.clear();
            l.always.clear();
        }
        l.once = m.once;
        l.queue.push(Input { text, shown, draft: m.draft.trim().into(), images, files: names });
    });
    run::start(&chat, who.local);
    Ok(Working(chat))
}

/// Work that goes on.
pub struct Working(Chat);

impl Working {
    /// Waits for the end; what went wrong, if anything.
    pub async fn end(self) -> Option<String> {
        let (_, mut events) = self.0.watch();
        while self.0.with(|l| l.busy) {
            let _ = tokio::time::timeout(Duration::from_secs(1), events.recv()).await;
        }
        self.0.with(|l| l.thread.items.last().filter(|i| i.at("type").eq_str("error")).map(|i| i.at("text").text().to_string()))
    }
}

fn working_folder(path: &str) -> Result<PathBuf, String> {
    let path = PathBuf::from(path);
    if !path.is_absolute() || !path.is_dir() {
        return Err("The working folder does not exist".into());
    }
    // The whole disk or the home directory is hardly what is meant.
    if path.parent().is_none() || Some(&path) == std::env::home_dir().as_ref() {
        return Err("Choose a project folder, not a whole disk or your home folder".into());
    }
    Ok(path)
}

/// What the model gets for `/name words`: a built-in command, or one that is installed.
async fn command(chat: &Chat, text: &str, folder: Option<PathBuf>) -> Result<String, String> {
    let Some((name, words)) = text.strip_prefix('/').map(|t| t.split_once(char::is_whitespace).unwrap_or((t, ""))) else { return Ok(text.into()) };
    let words = words.trim();
    let more = if words.is_empty() { String::new() } else { format!("\n\nFrom the user: {words}") };
    match name {
        "init" => return Ok(format!("Look through this project and write an AGENTS.md at its top that a coding agent needs to work here: what it is, the layout that is not obvious, the commands to build, run, test and lint, and the conventions that the code follows. Only what you have verified in the files. At most 60 lines. If there is one already, improve it.{more}")),
        "review" => return Ok(format!("Review the uncommitted changes of this repository, or if there are none, the last commit. Read enough of the surrounding code to judge them. Report bugs, security problems and broken behavior first, each with `path:line`, what goes wrong and in which case, and a suggested fix. Leave out matters of taste. If you find nothing, say so. Do not change files.{more}")),
        _ => {}
    }
    let catalog = extensions::scan(folder).await;
    if let Some(skill) = catalog.skills.iter().find(|s| s.on && s.name == name) {
        let done = run::use_skill(chat, skill);
        if done.failed {
            return Err(done.text);
        }
        return Ok(format!("{}\n\nUse this skill now.{more}", done.text));
    }
    match catalog.commands.iter().find(|c| c.name == name) {
        Some(c) => Ok(extensions::fill_command(&c.text, words)),
        // A path, or a word of another program.
        None => Ok(text.into()),
    }
}

async fn answer(Extension(who): Extension<Who>, Path(id): Path<String>, bytes: Bytes) -> Response {
    let run = || -> Reply {
        let (chat, body) = (chat(&who, &id)?, body(&bytes));
        let call = body.at("call").text();
        if body.at("decision").eq_str("end") {
            // A command in the background.
            let (_, ended) = tools::background_output(body.at("background").text(), &id, true).ok_or(bad("It has ended already"))?;
            let i = chat.with(|l| l.thread.items.iter().position(|i| i.at("id").eq_str(call)));
            chat.update(i.unwrap_or(usize::MAX), |item| {
                item.del("background");
                item.set("ended", ended);
            });
            return Ok(ok(&json!({"success": true})));
        }
        // Some models give each step the same id, so a page may also say which step it shows.
        let shown = body.at("item").as_u64().map(|i| i as usize);
        let same = |l: &mut chats::Live| shown.is_none_or(|i| l.thread.items.get(i).is_some_and(|i| i.at("id").eq_str(call) && i.at("state").eq_str("waiting")));
        let waiting = chat.with(|l| same(l).then(|| l.waiting.remove(call)).flatten()).ok_or(bad("This question has been answered already"))?;
        let _ = waiting.send(Answer { decision: body.at("decision").text().into(), text: body.at("text").text().chars().take(20_000).collect() });
        Ok(ok(&json!({"success": true})))
    };
    answered(run())
}

async fn stop_turn(Extension(who): Extension<Who>, Path(id): Path<String>) -> Response {
    answered(chat(&who, &id).map(|c| {
        c.with(|l| if l.busy { l.stop.notify_one() });
        ok(&json!({"success": true}))
    }))
}

/// Goes on after an error, with the same messages.
async fn retry(Extension(who): Extension<Who>, Path(id): Path<String>, bytes: Bytes) -> Response {
    answered(chat(&who, &id).map(|c| {
        let model = body(&bytes).at("model").text().to_string();
        c.with(|l| {
            if !l.busy {
                if !model.is_empty() {
                    l.thread.model = model;
                }
                while l.thread.items.last().is_some_and(|i| i.at("type").eq_str("error")) {
                    l.thread.items.pop();
                }
            }
        });
        c.refresh();
        run::start(&c, who.local);
        ok(&json!({"success": true}))
    }))
}

async fn undo(Extension(who): Extension<Who>, Path(id): Path<String>, bytes: Bytes) -> Response {
    let run = || -> Reply {
        let chat = chat(&who, &id)?;
        if !who.local {
            return Err(bad("There is nothing to undo"));
        }
        let turn = body(&bytes).at("turn").as_u64().ok_or(bad("Which request?"))? as usize;
        let files = run::undo(&chat, turn).map_err(bad)?;
        Ok(ok(&json!({"files": files})))
    };
    answered(run())
}

/// Goes back to before a message: `{turn, files}`. Returns the message, so that it can be changed.
async fn rewind(Extension(who): Extension<Who>, Path(id): Path<String>, bytes: Bytes) -> Response {
    let run = || -> Reply {
        let (chat, body) = (chat(&who, &id)?, body(&bytes));
        let turn = body.at("turn").as_u64().ok_or(bad("Which message?"))? as usize;
        let old = run::rewind(&chat, turn, body.at("files").truthy() && who.local, false).map_err(bad)?;
        let files: Vec<Value> = old.files.iter().map(|(name, text)| json!({"name": name, "text": text})).collect();
        Ok(ok(&json!({"text": old.text, "images": old.images, "files": files, "missing": old.missing, "restored": old.restored})))
    };
    answered(run())
}

async fn compact(Extension(who): Extension<Who>, Path(id): Path<String>) -> Response {
    let run = async || -> Reply {
        let chat = chat(&who, &id)?;
        let work = run::summarize(&chat, who.local).map_err(bad)?;
        work.await.unwrap_or_else(|e| Err(e.to_string())).map_err(|e| (StatusCode::BAD_GATEWAY, e))?;
        Ok(ok(&json!({"success": true})))
    };
    answered(run().await)
}

/// Rewrites a draft: `{text, model, keyId, folder, thread, original, answers: [{question, answer}]}`.
async fn enhance_draft(Extension(who): Extension<Who>, bytes: Bytes) -> Response {
    let run = async || -> Reply {
        let body = body(&bytes);
        let (text, original) = (body.at("text").text().trim(), body.at("original").text().trim());
        let draft = if original.is_empty() { text } else { original };
        if draft.is_empty() || draft.len() > enhance::MAX_DRAFT || text.len() > enhance::MAX_DRAFT {
            return Err(bad("Enter a message of at most 32 KB first"));
        }
        let model = body.at("model").non_empty().ok_or(bad("Choose a model"))?;
        let key = run::key(body.at("keyId").text()).map_err(bad)?;
        let project = match body.at("folder").non_empty().filter(|_| who.local) {
            Some(folder) => enhance::project(&who.folder(folder).map_err(bad)?, draft).await,
            None => enhance::Project::default(),
        };
        let items = chats::open(&who.owner, body.at("thread").text()).map(|c| c.with(|l| l.thread.items.clone())).unwrap_or_default();
        let talk = items.iter().filter_map(|i| {
            let who = match i.at("type").text() {
                "user" => "User",
                "text" => "Agent",
                _ => return None,
            };
            Some((who, tools::shorten(i.at("text").text().trim(), 900)))
        });
        let mut talk: Vec<(&str, String)> = talk.collect();
        talk.drain(..talk.len().saturating_sub(6));
        let answers: Vec<(String, String)> = body.at("answers").items().iter().take(6)
            .map(|a| (a.at("question").text().into(), a.at("answer").text().into())).filter(|a: &(String, String)| !a.1.trim().is_empty()).collect();
        let ask = enhance::Ask { draft, talk, previous: Some(text).filter(|t| !original.is_empty() && !t.is_empty()), answers };

        let mut messages = enhance::messages(&ask, &project);
        let fail = |e: String| (StatusCode::BAD_GATEWAY, e);
        let said = run::ask(model, messages.clone(), key.as_deref()).await.map_err(fail)?;
        let mut best = enhance::read(&said).ok_or_else(|| fail("The model did not return a prompt. Try another model.".into()))?;
        // What the user typed as an answer counts as part of the draft.
        let known = format!("{draft}\n{}", if ask.previous.is_some() { text } else { "" });
        let mut checked = enhance::check(draft, &best.prompt, &project);
        checked.unknown.retain(|p| !known.contains(p.as_str()));
        if !checked.fine() {
            messages.push(json!({"role": "assistant", "content": said}));
            messages.push(json!({"role": "user", "content": enhance::repair(&checked)}));
            // The first result is still useful if this fails.
            if let Some(second) = run::ask(model, messages, key.as_deref()).await.ok().and_then(|s| enhance::read(&s)) {
                let mut again = enhance::check(draft, &second.prompt, &project);
                again.unknown.retain(|p| !known.contains(p.as_str()));
                if again.lost.len() + again.unknown.len() < checked.lost.len() + checked.unknown.len() {
                    (best, checked) = (second, again);
                }
            }
        }
        Ok(ok(&enhance::public(&best, &checked, draft)))
    };
    answered(run().await)
}

/// Windows hides folders by an attribute. Many are old names like `My Documents`, which nobody may open.
#[cfg(windows)]
fn is_hidden(entry: &std::fs::DirEntry) -> bool {
    use std::os::windows::fs::MetadataExt;
    entry.metadata().is_ok_and(|m| m.file_attributes() & 2 != 0)
}

#[cfg(not(windows))]
fn is_hidden(_: &std::fs::DirEntry) -> bool {
    false
}

/// Opens the small browser of the desktop program, brings it up, or puts it away. `{dark, lang, words}`
/// is how its bar looks. It says nothing about an address: only the user types one, into that window.
async fn browser(Extension(who): Extension<Who>, bytes: Bytes) -> Response {
    if !who.here() || bytes.len() > 20_000 {
        return json_error(StatusCode::FORBIDDEN, "Only on the computer of the server");
    }
    let (Some(open), Ok(look)) = (crate::ON_BROWSER.get(), std::str::from_utf8(&bytes)) else {
        return json_error(StatusCode::NOT_FOUND, "The browser is a part of the desktop program");
    };
    open(look);
    ok(&json!({"success": true}))
}

/// The folders in `path`, to pick a working folder. Without a path: where to begin.
async fn folders(Extension(who): Extension<Who>, Query(q): Query<HashMap<String, String>>) -> Response {
    if !who.here() {
        return json_error(StatusCode::FORBIDDEN, "Only on the computer of the server");
    }
    let home = std::env::home_dir().unwrap_or_default();
    let path = q.get("path").filter(|p| !p.is_empty()).map_or(home.clone(), PathBuf::from);
    if !path.is_absolute() || !path.is_dir() {
        return json_error(StatusCode::NOT_FOUND, "There is no such folder");
    }
    let mut found: Vec<(String, bool)> = std::fs::read_dir(&path).into_iter().flatten().flatten()
        .filter(|e| e.path().is_dir() && !is_hidden(e)).map(|e| (e.file_name().to_string_lossy().into_owned(), e.path().join(".git").exists()))
        .filter(|(n, _)| !n.starts_with('.') && !n.starts_with('$')).take(1000).collect();
    found.sort_by_key(|(n, _)| n.to_lowercase());
    let mut places: Vec<(String, PathBuf)> = ["Desktop", "Documents", "Projects", "Developer", "source", "repos", "dev"].iter()
        .map(|n| (n.to_string(), home.join(n))).filter(|p| p.1.is_dir()).collect();
    places.insert(0, ("Home".into(), home));
    if cfg!(windows) {
        places.extend((b'A'..=b'Z').map(|c| format!("{}:\\", char::from(c))).filter(|d| std::path::Path::new(d).is_dir()).map(|d| (d.clone(), PathBuf::from(d))));
    } else {
        places.push(("/".into(), "/".into()));
    }
    let mut recent: Vec<String> = Vec::new();
    for folder in list(&who).iter().filter_map(|t| t.at("folder").non_empty()) {
        if !recent.iter().any(|r| r == folder) && std::path::Path::new(folder).is_dir() {
            recent.push(folder.into());
        }
    }
    recent.truncate(8);
    ok(&json!({
        "path": path, "parent": path.parent(), "usable": working_folder(&path.to_string_lossy()).is_ok(),
        "folders": found.iter().map(|(n, git)| json!({"name": n, "path": path.join(n), "git": git})).collect::<Vec<_>>(),
        "places": places.iter().map(|(n, p)| json!({"name": n, "path": p})).collect::<Vec<_>>(), "recent": recent,
    }))
}

async fn new_folder(Extension(who): Extension<Who>, bytes: Bytes) -> Response {
    let run = || -> Reply {
        let body = body(&bytes);
        let (parent, name) = (PathBuf::from(body.at("path").text()), body.at("name").text().trim().to_string());
        let plain = !name.is_empty() && name.len() <= 100 && !name.starts_with('.') && !name.ends_with(['.', ' ']) && !name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|']) && !name.chars().any(char::is_control);
        if !who.here() || !parent.is_absolute() || !parent.is_dir() || !plain {
            return Err(bad("Enter a name without special characters"));
        }
        let path = parent.join(name);
        std::fs::create_dir(&path).map_err(|e| bad(e.to_string()))?;
        Ok(ok(&json!({"path": path})))
    };
    answered(run())
}

/// Files of the working folder whose path has the letters of `q`, for `@`.
async fn find(Extension(who): Extension<Who>, Query(q): Query<HashMap<String, String>>) -> Response {
    let text = |k: &str| q.get(k).map(String::as_str).unwrap_or_default();
    let folder = match who.folder(text("folder")).ok().filter(|_| who.local) {
        Some(f) => f,
        None => return ok(&json!({"files": []})),
    };
    let words = text("q").to_lowercase();
    let mut found: Vec<(usize, String)> = files::list(&folder).await.into_iter().filter_map(|f| {
        let path = f.to_lowercase();
        let name = path.rsplit('/').next().unwrap_or(&path);
        let rank = if name.starts_with(&words) { 0 } else if name.contains(&words) { 1 } else if path.contains(&words) { 2 } else {
            let mut left = words.chars().peekable();
            path.chars().for_each(|c| { left.next_if_eq(&c); });
            if left.peek().is_some() { return None }
            3
        };
        Some((rank * 1000 + f.len().min(999), f))
    }).collect();
    found.sort();
    found.truncate(20);
    ok(&json!({"files": found.into_iter().map(|f| f.1).collect::<Vec<_>>()}))
}

async fn installed(Extension(who): Extension<Who>, Query(q): Query<HashMap<String, String>>) -> Response {
    if !who.here() {
        return json_error(StatusCode::FORBIDDEN, "Only on the computer of the server");
    }
    let folder = q.get("folder").and_then(|f| working_folder(f).ok());
    let mut all = extensions::public(&extensions::scan(folder).await);
    for server in all.slot("servers").as_array_mut().into_iter().flatten() {
        let state = mcp::status(server.at("id").text());
        server.set("status", state);
    }
    ok(&all)
}

/// `{kind: "skills" | "plugins" | "servers", id, on, folder}`. A server starts at once.
async fn switch(Extension(who): Extension<Who>, bytes: Bytes) -> Response {
    let run = async || -> Reply {
        let body = body(&bytes);
        let (kind, id, on) = (body.at("kind").text(), body.at("id").text(), body.at("on").truthy());
        if !who.here() || id.is_empty() || !matches!(kind, "skills" | "plugins" | "servers") {
            return Err(bad("Unknown entry"));
        }
        let folder = body.at("folder").non_empty().and_then(|f| working_folder(f).ok());
        let server = if kind == "servers" { extensions::scan(folder).await.servers.into_iter().find(|s| s.id == id) } else { None };
        if kind == "servers" && on && server.as_ref().is_none_or(|s| matches!(s.launch, Launch::Not(_))) {
            return Err(bad("This server cannot be used here"));
        }
        let mut all = extensions::choices();
        if !all.is_object() {
            all = json!({});
        }
        if kind == "servers" {
            if !all.at("servers").is_object() {
                all.set("servers", json!({}));
            }
            mcp::disconnect(id);
            match &server {
                Some(s) if on => all.slot("servers").set(id, s.fingerprint()),
                _ => {
                    all.slot("servers").del(id);
                }
            }
        } else {
            let mut off: Vec<Value> = all.at("off").at(kind).items().iter().filter(|v| !v.eq_str(id)).cloned().collect();
            if !on {
                off.push(id.into());
            }
            if !all.at("off").is_object() {
                all.set("off", json!({}));
            }
            all.slot("off").set(kind, off);
        }
        rorchestrator_db::settings::update_settings(&json!({"agentChat": all})).map_err(|e| bad(e.to_string()))?;
        if let Some(server) = server.filter(|_| on) {
            // The page asks for the result; a first start can take a minute.
            tokio::spawn(async move { mcp::connect(&server, true).await.map(drop) });
        }
        Ok(ok(&json!({"success": true})))
    };
    answered(run().await)
}
