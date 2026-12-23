//! `open-sse/executors/cursor.js`: chat through a signed-in Cursor account.
//! Text goes to AgentService, one HTTP/2 stream on which both sides talk while
//! the turn runs; anything else goes to the older ChatService.

use super::cursor_chat::{self, SSE_DONE, chunk, is_composer, unpack, visible_after_thinking};
use super::cursor_proto::{self as proto, Host, Message};
use super::{ExecRequest, ExecResponse, cursor_models, cursor_session, default};
use crate::http::{self, Body, ExecError, Request, Response};
use bytes::Bytes;
use flate2::read::MultiGzDecoder;
use futures_util::future::BoxFuture;
use futures_util::{FutureExt, StreamExt, stream};
use jsval::env::{now_ms, now_secs, uuid};
use jsval::{Js, JsMut, js_string, len16, or, slice16, stringify, trim};
use rorchestrator_providers::data::provider_oauth;
use rorchestrator_providers::formats;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::LazyLock;
use std::time::Duration;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio::time::{sleep, timeout};

pub const RUN_PATH: &str = "/agent.v1.AgentService/Run";
/// ChatService sends everything at once, so it must not hang.
const CHAT_TIMEOUT: Duration = Duration::from_secs(60);

pub fn agent_url(path: &str) -> String {
    format!("{}{path}", provider_oauth("cursor").at("agentEndpoint").text())
}

pub fn chat_url() -> String {
    let config = default::config("cursor");
    format!("{}{}", config.at("baseUrl").text(), config.at("chatPath").text())
}

/// The format of an answer: AgentService's is OpenAI's already.
pub fn response_format(url: &str) -> &'static str {
    if url.ends_with(RUN_PATH) { formats::OPENAI } else { formats::CURSOR }
}

/// `isAgentCapableRequest(body)`: only text, which includes tools and their results.
pub fn is_agent_request(body: &Value) -> bool {
    let text = |part: &Value| !part.truthy() || part.is_string() || part.at("type").eq_str("text");
    let messages = body.at("messages").items();
    !messages.is_empty()
        && messages.iter().all(|m| match m.at("content") {
            Value::Array(parts) => parts.iter().all(text),
            content => content.is_null() || content.is_string(),
        })
}

/// Translated messages as ChatService wants them.
pub fn chat_request(body: &Value, model: &str, client_headers: &Value) -> Vec<u8> {
    let agent = client_headers.at("user-agent").text();
    let claude = ["claude-cli", "claude-code", "Claude Code"].iter().any(|name| agent.contains(name));
    let effort = body.at("reasoning_effort");
    proto::chat_body(body.at("messages").items(), model, body.at("tools").items(), effort, claude, &Host::here())
}

fn failure(status: u16, message: &str, kind: &str) -> Response {
    let error = json!({"error": {"message": message, "type": kind, "code": ""}});
    Response::local(status, "application/json", stringify(&error))
}

fn api_error(status: u16, message: &str) -> Response {
    let error = json!({"error": {"message": message, "type": "api_error"}});
    Response::local(status, "application/json", stringify(&error))
}

pub async fn execute(req: ExecRequest) -> Result<ExecResponse, ExecError> {
    let agent = agent_url(RUN_PATH);
    let refused = |response| ExecResponse { response, url: agent.clone(), headers: json!({}), body: req.body.clone() };
    if let Some(why) = cursor_session::unusable(&req.credentials) {
        return Ok(refused(failure(400, why, "invalid_request_error")));
    }
    if crate::refresh_providers::cursor::needs_refresh(&req.credentials) {
        // The caller renews the session on a 401 and tries again.
        return Ok(refused(failure(401, "Cursor session expired", "auth_error")));
    }
    if is_agent_request(&req.body) {
        return Ok(match run_agent(&req, &agent).await {
            Ok((response, headers)) => ExecResponse { headers, ..refused(response) },
            Err(e) => refused(failure(500, &e.message, "connection_error")),
        });
    }

    let url = chat_url();
    let headers = cursor_session::headers(&req.credentials)?;
    let model = &req.model;
    let request = Request::post(url.clone(), headers.clone(), chat_request(&req.body, model, req.credentials.at("rawHeaders")));
    let ask = async {
        let response = if http::wants_proxy(&req.proxy) {
            http::fetch(request, &req.proxy).await?
        } else {
            http::unary_h2(&request, None).await?
        };
        let status = response.status;
        response.bytes().await.map(|bytes| (status, bytes)).map_err(ExecError::new)
    };
    let answer = timeout(CHAT_TIMEOUT, ask).await.unwrap_or_else(|_| Err(ExecError::new("HTTP/2 request timed out")));
    let response = match answer {
        Ok((200, bytes)) if req.stream => cursor_chat::to_sse(&bytes, model, &req.body),
        Ok((200, bytes)) => cursor_chat::to_json(&bytes, model, &req.body),
        Ok((status, bytes)) => {
            let text = if bytes.is_empty() { "Unknown error".into() } else { String::from_utf8_lossy(&bytes) };
            failure(status, &format!("[{status}]: {text}"), "invalid_request_error")
        }
        Err(e) => failure(500, &reason(e), "connection_error"),
    };
    Ok(ExecResponse { response, url, headers, body: req.body })
}

/// `node:http2` reports the cause itself, without "fetch failed" around it.
fn reason(e: ExecError) -> String {
    e.cause.unwrap_or(e.message)
}

// ---- AgentService ----

/// The proxy to tunnel through. An account that must not be seen without one
/// gets an error when there is none; other accounts connect directly.
pub fn tunnel(proxy: &Value, url: &str) -> Result<Option<String>, ExecError> {
    let proxy = http::required_proxy(url, proxy).map_err(|()| {
        ExecError::new("Cursor AgentService requires a strict proxy that this HTTP/2 transport cannot honor; refusing to open a direct connection")
    })?;
    match proxy {
        Some(p) if !p.starts_with("http://") => {
            Err(ExecError::new("Cursor AgentService request failed: Cursor AgentService proxy must be an HTTP proxy"))
        }
        proxy => Ok(proxy),
    }
}

/// An open stream: what comes, and a way to send more. Dropping it ends it.
pub struct Session {
    pub status: u16,
    pub body: Body,
    pub input: UnboundedSender<Bytes>,
}

/// Opens a stream and sends the first frame.
pub type Open = Box<dyn Fn(Vec<u8>) -> BoxFuture<'static, Result<Session, ExecError>> + Send + Sync>;

fn opener(url: &str, headers: &Value, proxy: Option<String>) -> Open {
    let request = Request { method: "POST", ..Request::get(url, headers.clone()) };
    Box::new(move |first| {
        let (request, proxy) = (request.clone(), proxy.clone());
        async move {
            let (input, frames) = unbounded_channel::<Bytes>();
            let _ = input.send(first.into());
            let frames = stream::unfold(frames, |mut f| async { Some((Ok(f.recv().await?), f)) }).boxed();
            let response = http::duplex_h2(&request, frames, proxy.as_deref()).await?;
            Ok(Session { status: response.status, body: response.body, input })
        }
        .boxed()
    })
}

async fn run_agent(req: &ExecRequest, url: &str) -> Result<(Response, Value), ExecError> {
    let proxy = tunnel(&req.proxy, url)?;
    let headers = cursor_session::headers(&req.credentials)?;
    let mut model = req.model.clone();
    if matches!(req.model.as_str(), "default" | "auto") {
        let models = cursor_models::models(&req.credentials, &req.proxy, false).await.unwrap_or_default();
        if let Some(found) = cursor_models::auto_model(&models) {
            tracing::info!("Cursor picks {found} for {}", req.model);
            model = found.into();
        }
    }
    let answer = converse(opener(url, &headers, proxy), &req.body, &req.model, &model, req.stream).await?;
    Ok((answer, headers))
}

/// A number from the environment, as `Number(process.env[name])` takes it.
fn setting(name: &str, least: f64, default: u64) -> u64 {
    let given = std::env::var(name).ok().map(|v| jsval::num::parse_number(&v));
    given.filter(|n| n.is_finite() && *n >= least).map_or(default, |n| n as u64)
}

static EMPTY_TURN_RETRIES: LazyLock<u64> = LazyLock::new(|| setting("CURSOR_EMPTY_TURN_MAX_RETRIES", 0.0, 1));
static TAIL_ONLY_FROM: LazyLock<u64> = LazyLock::new(|| setting("CURSOR_TAIL_ONLY_THRESHOLD", f64::MIN_POSITIVE, 80));
static RETRY_DELAY_MS: LazyLock<u64> = LazyLock::new(|| setting("CURSOR_EMPTY_TURN_RETRY_DELAY_MS", 0.0, 400));

/// `tailOnlyCursorMessages(messages)`: the system prompts and the latest turn.
pub fn tail_only(messages: &[Value]) -> Vec<Value> {
    let is = |m: &Value, role: &str| m.at("role").eq_str(role);
    if messages.is_empty() {
        return Vec::new();
    }
    let ours = |m: &&Value| m.at("content").truthy() && js_string(m.at("content")).contains("[rorchestrator]");
    let system = messages.iter().filter(|m| is(m, "system") && !ours(m));
    let chat: Vec<&Value> = messages.iter().filter(|m| !is(m, "system")).collect();
    let anchor = chat.iter().rposition(|m| is(m, "user") || is(m, "tool")).unwrap_or(chat.len().saturating_sub(1));
    let start = if anchor > 0 && is(chat[anchor - 1], "assistant") { anchor - 1 } else { anchor };
    let note = format!(
        "[rorchestrator] Long session: {} messages trimmed to the latest turn. Answer the current request; re-read files if needed.",
        messages.len()
    );
    let mut out: Vec<Value> = system.cloned().collect();
    out.push(json!({"role": "system", "content": note}));
    out.extend(chat[start..].iter().map(|m| (*m).clone()));
    out
}

#[derive(Debug)]
enum Event {
    Text(String),
    Call(Value),
    Done(&'static str),
    Failed { message: String, auth: bool },
}

/// `cursorConnectTrailerError(payload)`: message, and whether the login is to blame.
pub fn trailer_error(payload: &[u8]) -> Option<(String, bool)> {
    let unpacked;
    let payload = if payload.starts_with(&[0x1f, 0x8b]) {
        unpacked = unpack(MultiGzDecoder::new(payload)).ok()?;
        &unpacked
    } else {
        payload
    };
    let text = String::from_utf8_lossy(payload);
    let parsed = Some(trim(&text)).filter(|t| t.starts_with('{')).and_then(jsval::parse)?;
    let error = parsed.at("error");
    if !error.is_object() && !error.is_array() {
        return None;
    }
    let debug = error.at("details").nth(0).at("debug");
    let said = |v: &Value| if v.truthy() { js_string(v) } else { String::new() };
    let code = said(or(debug.at("error"), error.at("code")));
    let details = debug.at("details");
    let detail = said(or(details.at("detail"), details.at("title")));
    let parts: Vec<&str> = [&*code, &*detail].into_iter().filter(|p| !p.is_empty() && *p != "Error").collect();
    let own = said(error.at("message"));
    let message = [parts.join(": "), if own == "Error" { String::new() } else { own }, code.clone()];
    let message = message.into_iter().find(|m| !m.is_empty())?;
    Some((message, code == "ERROR_NOT_LOGGED_IN" || error.at("code").eq_str("unauthenticated")))
}

/// One try at the turn.
struct Turn {
    session: Session,
    pending: Vec<u8>,
    composer: bool,
    thinking: String,
    /// UTF-16 length of what was shown of `thinking`.
    shown: usize,
    /// Some text was emitted.
    spoke: bool,
    trailer: Option<(String, bool)>,
    finished: bool,
    events: VecDeque<Event>,
}

impl Turn {
    fn new(session: Session, composer: bool) -> Self {
        Turn {
            session,
            pending: Vec::new(),
            composer,
            thinking: String::new(),
            shown: 0,
            spoke: false,
            trailer: None,
            finished: false,
            events: VecDeque::new(),
        }
    }

    /// The next bytes from the service, or its end.
    async fn read(&mut self) -> Result<(), String> {
        let Some(bytes) = self.session.body.next().await else {
            self.finish();
            return Ok(());
        };
        self.pending.extend_from_slice(&bytes?);
        while !self.finished
            && let Some((head, rest)) = self.pending.split_first_chunk::<5>()
        {
            let len = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
            let Some(payload) = rest.get(..len) else { break };
            let flags = head[0];
            let payload = if flags & 1 != 0 {
                unpack(MultiGzDecoder::new(payload)).map_err(|e| e.to_string())?
            } else {
                payload.to_vec()
            };
            self.pending.drain(..5 + len);
            if flags & 2 == 0 {
                self.message(&Message::read(&payload));
            } else if let Some(error) = trailer_error(&payload) {
                self.trailer = Some(error);
            }
        }
        Ok(())
    }

    fn say(&mut self, text: String) {
        self.spoke = true;
        self.events.push_back(Event::Text(text));
    }

    fn fail(&mut self, message: impl Into<String>, auth: bool) {
        self.finished = true;
        self.events.push_back(Event::Failed { message: message.into(), auth });
    }

    /// The turn is over: what there is only as thinking is the answer then.
    fn finish(&mut self) {
        if !self.spoke {
            let hidden = if self.composer { visible_after_thinking(&self.thinking) } else { trim(&self.thinking) };
            if !hidden.is_empty() {
                self.say(hidden.to_string());
            }
        }
        self.finished = true;
        if self.spoke {
            self.events.push_back(Event::Done("stop"));
        } else {
            let (message, auth) =
                self.trailer.take().unwrap_or(("Cursor AgentService returned an empty turn".into(), false));
            self.fail(message, auth);
        }
    }

    fn send(&self, frame: Vec<u8>) {
        let _ = self.session.input.send(frame.into());
    }

    /// An `AgentServerMessage`
    fn message(&mut self, message: &Message) {
        if message.has(1) {
            self.update(&message.message(1));
        }
        if message.has(4) {
            // Reads and writes of the conversation store, which starts empty.
            let request = message.message(4);
            let field = [2, 3].into_iter().find(|f| request.has(*f));
            if let Some(field) = field {
                let payload = if field == 2 { proto::bytes(1, []) } else { Vec::new() };
                self.send(proto::kv_answer(request.int(1), field, &payload, request.bytes(4)));
            }
        }
        if message.has(2) && !self.finished {
            self.exec(&message.message(2));
        }
    }

    /// An `InteractionUpdate`
    fn update(&mut self, update: &Message) {
        let text = update.message(1).text(1);
        if !text.is_empty() {
            self.say(text);
        }
        let thinking = update.message(4).text(1);
        if !thinking.is_empty() {
            self.thinking += &thinking;
            // Composer and some Grok models answer in here, after `</think>`.
            // Any other thinking stays here: it has no signature to show.
            if self.composer {
                let visible = visible_after_thinking(&self.thinking);
                if len16(visible) > self.shown {
                    let fresh = slice16(visible, self.shown as i64, None);
                    self.shown = len16(visible);
                    self.say(fresh);
                }
            }
        }
        if update.has(14) {
            self.finish();
        }
    }

    /// An `ExecServerMessage`: the service wants something done on this side.
    fn exec(&mut self, request: &Message) {
        const UNSUPPORTED: &str = "Cursor AgentService requested an unsupported IDE tool";
        if request.has(10) {
            self.send(proto::context_answer(request));
        } else if request.has(11) {
            // A tool of the client, which runs it and comes back with a new request.
            let call = proto::read_mcp_call(request.bytes(11));
            let name = if call.tool_name.is_empty() { call.name } else { call.tool_name };
            if name.is_empty() {
                return self.fail(UNSUPPORTED, false);
            }
            let id = if call.tool_call_id.is_empty() { format!("call_{}", uuid()) } else { call.tool_call_id };
            self.finished = true;
            self.events.push_back(Event::Call(json!({
                "id": id,
                "type": "function",
                "function": {"name": name, "arguments": stringify(&call.args)},
            })));
            self.events.push_back(Event::Done("tool_calls"));
        } else if let Some(rejection) = proto::exec_rejection(request) {
            self.send(rejection);
        } else {
            self.fail(UNSUPPORTED, false);
        }
    }
}

/// `runWithRetry`: the events of a turn. A long conversation sometimes gets an
/// empty answer; then its latest turn is sent alone, once.
struct Conversation {
    open: Open,
    body: Value,
    model: String,
    composer: bool,
    turn: Option<Turn>,
    tries: u64,
    /// The client has seen something, so there is no way back.
    started: bool,
    failed: Option<(String, bool)>,
}

impl Conversation {
    fn frame(&self, messages: &[Value]) -> Vec<u8> {
        let effort = or(self.body.at("reasoning_effort"), self.body.at("reasoning").at("effort"));
        proto::run_frame(messages, &self.model, self.body.at("tools").items(), effort)
    }

    async fn next(&mut self) -> Result<Option<Event>, String> {
        loop {
            let Some(turn) = &mut self.turn else { return Ok(None) };
            match turn.events.pop_front() {
                Some(Event::Failed { message, auth }) => self.failed = Some((message, auth)),
                Some(event) => {
                    self.started |= !matches!(event, Event::Done(_));
                    return Ok(Some(event));
                }
                None if !turn.finished => {
                    if let Err(e) = turn.read().await {
                        self.turn = None;
                        return Err(e);
                    }
                }
                None => {
                    self.turn = None;
                    let Some((message, auth)) = self.failed.take() else { return Ok(None) };
                    let messages = self.body.at("messages").items();
                    let long = messages.len() as u64 >= *TAIL_ONLY_FROM;
                    if long && !auth && !self.started && self.tries < *EMPTY_TURN_RETRIES {
                        self.tries += 1;
                        tracing::info!("Cursor answered nothing to {} messages, sending the latest turn", messages.len());
                        let session = (self.open)(self.frame(&tail_only(messages))).await.map_err(reason)?;
                        if session.status == 200 {
                            sleep(Duration::from_millis(*RETRY_DELAY_MS)).await;
                            self.turn = Some(Turn::new(session, self.composer));
                            continue;
                        }
                    }
                    return Ok(Some(Event::Failed { message, auth }));
                }
            }
        }
    }
}

/// `executeAgent`, from the first frame on. `named` is the model the client
/// asked for and `model` the one that answers.
pub async fn converse(open: Open, body: &Value, named: &str, model: &str, stream: bool) -> Result<Response, ExecError> {
    let mut talk = Conversation {
        open,
        body: body.clone(),
        model: model.into(),
        composer: is_composer(named),
        turn: None,
        tries: 0,
        started: false,
        failed: None,
    };
    let first = talk.frame(body.at("messages").items());
    let failed = |e| ExecError::new(format!("Cursor AgentService request failed: {}", reason(e)));
    let session = (talk.open)(first).await.map_err(failed)?;
    if session.status != 200 {
        let status = session.status;
        let text = Response { status, headers: Default::default(), body: session.body }.text().await.unwrap_or_default();
        let text = if text.is_empty() { "request failed" } else { &text };
        return Ok(api_error(status, &format!("Cursor AgentService {status}: {text}")));
    }
    talk.turn = Some(Turn::new(session, talk.composer));
    // Without "msg_" after the prefix some Claude clients refuse the answer.
    let (id, created) = (format!("chatcmpl-msg_{}", now_ms()), now_secs());
    if !stream {
        return whole(talk, &id, created, named).await;
    }
    let model = named.to_string();
    let mut response = Response::local(200, "text/event-stream", String::new());
    response.body = stream::unfold(Some((talk, id, model)), move |state| async move {
        let (mut talk, id, model) = state?;
        let send = |delta, finish| chunk(&id, created, &model, delta, finish);
        let (text, last) = match talk.next().await {
            Err(e) => return Some((Err(e), None)),
            Ok(None) => return None,
            Ok(Some(Event::Text(text))) => (send(json!({"content": text}), None), false),
            Ok(Some(Event::Call(call))) => {
                let mut indexed = json!({"index": 0});
                default::assign(&mut indexed, &call);
                (send(json!({"tool_calls": [indexed]}), None), false)
            }
            Ok(Some(Event::Done(finish))) => (send(json!({}), Some(finish)) + SSE_DONE, true),
            // Not as text: it is no answer of the model.
            Ok(Some(Event::Failed { message, .. })) => {
                let error = json!({"error": {"message": message, "type": "api_error"}});
                (format!("data: {}\n\n{SSE_DONE}", stringify(&error)), true)
            }
        };
        Some((Ok(Bytes::from(text)), (!last).then_some((talk, id, model))))
    })
    .boxed();
    Ok(response)
}

/// The answer of a turn as one JSON object.
async fn whole(mut talk: Conversation, id: &str, created: i64, model: &str) -> Result<Response, ExecError> {
    let (mut content, mut calls, mut finish) = (String::new(), Vec::new(), "stop");
    while let Some(event) = talk.next().await.map_err(ExecError::new)? {
        match event {
            Event::Text(text) => content += &text,
            Event::Call(call) => calls.push(call),
            Event::Done(reason) => finish = reason,
            Event::Failed { message, auth } => return Ok(api_error(if auth { 401 } else { 400 }, &message)),
        }
    }
    let mut message = json!({"role": "assistant", "content": Some(&content).filter(|c| !c.is_empty())});
    if !calls.is_empty() {
        message.set("tool_calls", calls);
    }
    let completion = json!({
        "id": id,
        "object": "chat.completion",
        "created": created,
        "model": model,
        "choices": [{"index": 0, "message": message, "finish_reason": finish}],
        "usage": rorchestrator_stream::usage::estimate(&talk.body, len16(&content), formats::OPENAI),
    });
    Ok(Response::local(200, "application/json", stringify(&completion)))
}
