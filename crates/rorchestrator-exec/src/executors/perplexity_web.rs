//! `open-sse/executors/perplexity-web.js`: the stream behind perplexity.ai with the session of
//! the user. It says that ROrchestrator asks; the original claims to be Chrome.

use super::web::{Chunks, Failed, answer, completion, error, new_id};
use super::{ExecRequest, ExecResponse, default};
use crate::browser::normalize;
use crate::http::{Body, Request, Response, fetch};
use futures_util::StreamExt;
use jsval::{Js, Value, env, json, len16, re, slice16, stringify, trim};
use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex};

const VERSION: &str = "2.18";
const COOKIE: &str = "__Secure-next-auth.session-token";
const PPLX_USER_AGENT: &str =
    "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36";
const HOUR_MS: i64 = 3_600_000;

type Result<T> = std::result::Result<T, Failed>;

/// Conversations by a hash of their turns: when, and the id to go on with.
static CONVERSATIONS: LazyLock<Mutex<HashMap<String, (i64, String)>>> = LazyLock::new(Default::default);

type Turn = (String, String);

fn key(turns: &[Turn]) -> String {
    use sha2::Digest;
    let text: Vec<_> = turns.iter().map(|(role, text)| format!("{role}:{text}")).collect();
    format!("{:x}", sha2::Sha256::digest(text.join("\n")))
}

fn known(turns: &[Turn]) -> Option<String> {
    let map = CONVERSATIONS.lock().unwrap_or_else(|e| e.into_inner());
    map.get(&key(turns)).filter(|(at, _)| !turns.is_empty() && env::now_ms() - at < HOUR_MS).map(|(_, id)| id.clone())
}

fn remember(mut turns: Vec<Turn>, ask: String, reply: String, id: Option<String>) {
    let Some(id) = id else { return };
    turns.extend([("user".into(), ask), ("assistant".into(), reply)]);
    let mut map = CONVERSATIONS.lock().unwrap_or_else(|e| e.into_inner());
    map.insert(key(&turns), (env::now_ms(), id));
    if map.len() > 200
        && let Some(oldest) = map.iter().min_by_key(|(_, (at, _))| *at).map(|(k, _)| k.clone())
    {
        map.remove(&oldest);
    }
}

/// Mode and model of the page.
fn preference(model: &str, thinking: bool) -> (&'static str, String) {
    let found = match (model, thinking) {
        ("pplx-gpt", true) => "gpt54_thinking",
        ("pplx-sonnet", true) => "claude46sonnetthinking",
        ("pplx-opus", true) => "claude46opusthinking",
        ("pplx-auto", _) => return ("concise", "pplx_pro".into()),
        ("pplx-sonar", _) => "experimental",
        ("pplx-gpt", _) => "gpt54",
        ("pplx-gemini", _) => "gemini31pro_high",
        ("pplx-sonnet", _) => "claude46sonnet",
        ("pplx-opus", _) => "claude46opus",
        ("pplx-nemotron", _) => "nv_nemotron_3_super",
        (own, _) => own,
    };
    ("copilot", found.into())
}

struct Asked {
    system: String,
    turns: Vec<Turn>,
    ask: String,
}

fn read(messages: &[Value]) -> Asked {
    let (mut system, mut turns) = (String::new(), Vec::new());
    for message in messages {
        let text = match message.at("content") {
            Value::String(text) => text.clone(),
            content => {
                let texts = content.items().iter().filter(|p| p.at("type").eq_str("text")).map(|p| p.at("text").text());
                texts.collect::<Vec<_>>().join(" ")
            }
        };
        match message.at("role").non_empty().unwrap_or("user") {
            _ if trim(&text).is_empty() => {}
            "system" | "developer" => system += &(text + "\n"),
            role @ ("user" | "assistant") => turns.push((role.to_owned(), text)),
            _ => {}
        }
    }
    let ask = turns.pop_if(|(role, _)| role == "user").map(|(_, text)| text).unwrap_or_default();
    Asked { system, turns, ask }
}

fn query(asked: &Asked, follows: bool, tools: &Value) -> String {
    if follows {
        return asked.ask.clone();
    }
    let mut instructions = Vec::new();
    if !trim(&asked.system).is_empty() {
        instructions.push(trim(&asked.system).to_owned());
    }
    if !tools.items().is_empty() {
        let line = |tool: &Value| {
            let own = if tool.at("function").truthy() { tool.at("function") } else { tool };
            let about = own.at("description").text().split('\n').next().unwrap_or_default();
            format!("- {}: {}", own.at("name").non_empty().unwrap_or("unnamed"), slice16(about, 0, Some(200)))
        };
        let list: Vec<_> = tools.items().iter().map(line).collect();
        instructions.push(format!("Available tools (reference only, cannot invoke):\n{}", list.join("\n")));
    }
    instructions.push("You have built-in web search. Answer questions directly using search results.".into());
    let mut out = json!({"instructions": instructions});
    if !asked.turns.is_empty() {
        out["history"] = asked.turns.iter().map(|(role, text)| json!({"role": role, "content": text})).collect();
    }
    if !asked.ask.is_empty() || asked.turns.is_empty() {
        out["query"] = asked.ask.as_str().into();
    }
    let text = stringify(&out);
    if len16(&text) > 96_000 { slice16(&text, -96_000, None) } else { text }
}

pub fn headers(credentials: &Value) -> Value {
    let mut headers = json!({
        "Content-Type": "application/json", "Accept": "text/event-stream", "Origin": "https://www.perplexity.ai",
        "Referer": "https://www.perplexity.ai/", "User-Agent": PPLX_USER_AGENT,
        "X-App-ApiClient": "default", "X-App-ApiVersion": VERSION,
    });
    if let Some(token) = credentials.at("accessToken").non_empty() {
        headers["Authorization"] = format!("Bearer {token}").into();
    } else if let Some(cookie) = credentials.at("apiKey").non_empty() {
        headers["Cookie"] = normalize(cookie, Some(COOKIE)).unwrap_or_default().into();
    }
    headers
}

fn request(text: &str, model: (&str, String), follows: Option<String>) -> Value {
    json!({"query_str": text, "params": {
        "query_str": text, "search_focus": "internet", "mode": model.0, "model_preference": model.1, "sources": ["web"],
        "attachments": [], "frontend_uuid": env::uuid(), "frontend_context_uuid": env::uuid(), "version": VERSION,
        "language": "en-US", "timezone": iana_time_zone::get_timezone().unwrap_or("UTC".into()), "search_recency_filter": null,
        "is_incognito": true, "use_schematized_api": true, "last_backend_uuid": follows,
    }})
}

pub async fn execute(mut req: ExecRequest) -> ExecResponse {
    let url = &crate::browser::address(default::config("perplexity-web").at("baseUrl").text());
    let effort = req.body.at("reasoning_effort");
    let thinking = req.body.at("thinking") == &Value::Bool(true) || !(effort.is_null() || effort.eq_str("none"));
    let asked = read(req.body.at("messages").items());
    let follows = known(&asked.turns);
    let text = query(&asked, follows.is_some(), req.body.at("tools"));
    if req.body.at("messages").items().is_empty() || trim(&text).is_empty() {
        return answer(Err(Failed(400, "Missing or empty messages array".into())), req, url);
    }
    let body = request(&text, preference(&req.model, thinking), follows);
    let headers = headers(&req.credentials);
    let result = send(&req, url, &headers, &body, asked).await;
    req.body = body;
    let mut out = answer(result, req, url);
    out.headers = headers;
    out
}

async fn send(req: &ExecRequest, url: &str, headers: &Value, body: &Value, asked: Asked) -> Result<Response> {
    let sent = fetch(Request::post(url, headers.clone(), stringify(body)), &req.proxy).await;
    let sent = sent.map_err(|e| Failed(502, format!("Perplexity connection failed: {}", e.message)))?;
    match sent.status {
        200..300 => {}
        status @ (401 | 403) => {
            return Err(Failed(status, "Perplexity auth failed — the session cookie may be expired. Sign in again or paste it again.".into()));
        }
        429 => return Err(Failed(429, "Perplexity rate limited. Wait a moment and retry.".into())),
        status => return Err(Failed(status, format!("Perplexity returned HTTP {status}"))),
    }
    let events = Events::new(sent.body);
    let id = new_id("pplx");
    if !req.stream {
        return Ok(whole(events, &id, &req.model, asked).await);
    }
    let (chunks, response) = Chunks::new(id, &req.model);
    tokio::spawn(async move {
        chunks.delta(json!({"role": "assistant"}));
        let mut events = events;
        while let Some(part) = events.next().await {
            match part {
                Part::Thinking(text) => chunks.delta(json!({"reasoning_content": text + "\n"})),
                Part::Text(text) => {
                    let text = clean(&text, false);
                    if !text.is_empty() {
                        chunks.delta(json!({"content": text}));
                    }
                }
                Part::Error(text) => {
                    chunks.delta(json!({"content": format!("[Error: {text}]")}));
                    break;
                }
            }
            if !chunks.open() {
                return;
            }
        }
        chunks.end(None);
        remember(asked.turns, asked.ask, clean(&events.answer, true), events.id);
    });
    Ok(response)
}

async fn whole(mut events: Events, id: &str, model: &str, asked: Asked) -> Response {
    let mut thinking = Vec::new();
    while let Some(part) = events.next().await {
        match part {
            Part::Thinking(text) => thinking.push(text),
            Part::Error(text) => return error(502, &text),
            Part::Text(_) => {}
        }
    }
    let text = clean(&events.answer, true);
    let usage = (len16(&asked.ask).div_ceil(4), len16(&text).div_ceil(4));
    let mut message = json!({"role": "assistant", "content": text});
    if !thinking.is_empty() {
        message["reasoning_content"] = thinking.join("\n").into();
    }
    remember(asked.turns, asked.ask, text, events.id);
    completion(id, model, message, usage)
}

/// Without the numbers of sources and other marks of the page.
fn clean(text: &str, strip: bool) -> String {
    let mut out = re!(r"<[?]xml[^?]*[?]>", "g").sub(text, "");
    for mark in [re!(r"\[\d+\]", "g"), re!(r"<grok:[^>]*>.*?<\/grok:[^>]*>", "gs"), re!(r"<grok:[^>]*\/>", "g"), re!(r"<\/?response\b[^>]*>", "gi")] {
        out = mark.sub(&out, "");
    }
    if strip {
        out = re!(" {2,}", "g").sub(&out, " ");
        out = re!(r"\n{3,}", "g").sub(&out, "\n\n");
        out = trim(&out).to_owned();
    }
    out
}

enum Part {
    Thinking(String),
    Text(String),
    Error(String),
}

/// `extractContent`: the new parts of a stream that repeats itself.
struct Events {
    body: Body,
    buffer: Vec<u8>,
    data: Vec<String>,
    ended: bool,
    ready: std::collections::VecDeque<Part>,
    seen: HashSet<String>,
    sent: usize,
    answer: String,
    id: Option<String>,
}

impl Events {
    fn new(body: Body) -> Self {
        Events { body, buffer: Vec::new(), data: Vec::new(), ended: false, ready: Default::default(), seen: HashSet::new(), sent: 0, answer: String::new(), id: None }
    }

    async fn next(&mut self) -> Option<Part> {
        loop {
            if let Some(part) = self.ready.pop_front() {
                return Some(part);
            }
            if self.ended {
                return None;
            }
            match self.body.next().await {
                Some(Ok(bytes)) => self.buffer.extend_from_slice(&bytes),
                Some(Err(e)) => {
                    self.ended = true;
                    return Some(Part::Error(e));
                }
                None => {
                    self.buffer.extend_from_slice(b"\n\n");
                    self.ended = true;
                }
            }
            while let Some(end) = self.buffer.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = self.buffer.drain(..=end).collect();
                self.line(String::from_utf8_lossy(&line).trim_end_matches(['\n', '\r']));
            }
        }
    }

    fn line(&mut self, line: &str) {
        if let Some(data) = line.strip_prefix("data:") {
            self.data.push(data.trim_start().to_owned());
        } else if line == "event: end_of_stream" {
            self.ended = true;
        } else if line.is_empty() && !self.data.is_empty() {
            let text = std::mem::take(&mut self.data).join("\n");
            match text.trim() {
                "" | "[DONE]" => self.ended = true,
                text => {
                    if let Some(event) = jsval::parse(text) {
                        self.event(&event);
                    }
                }
            }
        }
    }

    fn think(&mut self, key: &str, text: String) {
        if !key.is_empty() && self.seen.insert(key.to_owned()) {
            self.ready.push_back(Part::Thinking(text));
        }
    }

    fn event(&mut self, event: &Value) {
        if event.at("error_code").truthy() || event.at("error_message").truthy() {
            let code = jsval::js_string(event.at("error_code"));
            let message = event.at("error_message").non_empty().map_or(format!("Perplexity error: {code}"), str::to_owned);
            self.ready.push_back(Part::Error(message));
            self.ended = true;
            return;
        }
        self.id = event.at("backend_uuid").non_empty().map(str::to_owned).or(self.id.take());
        let blocks = event.at("blocks").items();
        for block in blocks {
            let usage = block.at("intended_usage").text();
            let plan = block.at("plan_block");
            if usage == "pro_search_steps" {
                for step in plan.at("steps").items() {
                    match step.at("step_type").text() {
                        "SEARCH_WEB" => {
                            for query in step.at("search_web_content").at("queries").items() {
                                let query = query.at("query").text();
                                self.think(query, format!("Searching: {query}"));
                            }
                        }
                        "READ_RESULTS" => {
                            for url in step.at("read_results_content").at("urls").items().iter().take(3) {
                                self.think(url.text(), format!("Reading: {}", url.text()));
                            }
                        }
                        _ => {}
                    }
                }
            }
            if usage == "plan" {
                for goal in plan.at("goals").items() {
                    let about = goal.at("description").text();
                    self.think(about, about.to_owned());
                }
            }
            let chunks = block.at("markdown_block").at("chunks").items();
            if !usage.contains("markdown") || chunks.is_empty() {
                continue;
            }
            let text: String = chunks.iter().map(Value::text).collect();
            if block.at("markdown_block").at("progress").eq_str("DONE") {
                self.answer = text;
            } else {
                self.grow(format!("{}{text}", self.answer));
            }
        }
        if blocks.is_empty() && event.at("text").truthy() {
            self.grow(trim(event.at("text").text()).to_owned());
        }
        self.ended |= event.at("final").truthy() || event.at("status").eq_str("COMPLETED");
    }

    fn grow(&mut self, text: String) {
        let length = len16(&text);
        if length > self.sent {
            self.ready.push_back(Part::Text(slice16(&text, self.sent as i64, None)));
            (self.answer, self.sent) = (text, length);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn parts_of_a_stream() {
        let lines = [
            r#"{"backend_uuid":"b1","blocks":[{"intended_usage":"pro_search_steps","plan_block":{"steps":[{"step_type":"SEARCH_WEB","search_web_content":{"queries":[{"query":"q"},{"query":"q"}]}}]}}]}"#,
            r#"{"blocks":[{"intended_usage":"ask_text_0_markdown","markdown_block":{"progress":"IN_PROGRESS","chunks":["Hel","lo [1]"]}}]}"#,
            r#"{"blocks":[{"intended_usage":"ask_text_0_markdown","markdown_block":{"progress":"IN_PROGRESS","chunks":[" wörld"]}}]}"#,
            r#"{"blocks":[{"intended_usage":"ask_text_0_markdown","markdown_block":{"progress":"DONE","chunks":["Hello [1] wörld"]}}],"final":true}"#,
        ];
        let text: String = lines.iter().map(|l| format!("event: message\r\ndata: {l}\r\n\r\n")).collect();
        // Split in the middle of a character.
        let at = text.find('ö').unwrap() + 1;
        let parts = [&text.as_bytes()[..at], &text.as_bytes()[at..]].map(|b| Ok(bytes::Bytes::copy_from_slice(b)));
        let mut events = Events::new(futures_util::stream::iter(parts).boxed());
        let mut out = String::new();
        while let Some(part) = events.next().await {
            out += &match part {
                Part::Thinking(t) => format!("<{t}>"),
                Part::Text(t) => t,
                Part::Error(t) => format!("!{t}"),
            };
        }
        assert_eq!(out, "<Searching: q>Hello [1] wörld");
        assert_eq!((clean(&events.answer, true).as_str(), events.id.as_deref()), ("Hello wörld", Some("b1")));
    }

    #[test]
    fn what_is_asked() {
        let asked = read(json!([{"role": "system", "content": "S"}, {"role": "user", "content": "a"}, {"role": "assistant", "content": "b"}, {"role": "user", "content": "c"}]).items());
        let text = query(&asked, false, &json!([{"function": {"name": "f", "description": "does\nmore"}}]));
        assert_eq!(text, r#"{"instructions":["S","Available tools (reference only, cannot invoke):\n- f: does","You have built-in web search. Answer questions directly using search results."],"history":[{"role":"user","content":"a"},{"role":"assistant","content":"b"}],"query":"c"}"#);
        remember(asked.turns.clone(), "c".into(), "d".into(), Some("id".into()));
        let mut turns = asked.turns;
        turns.extend([("user".into(), "c".into()), ("assistant".into(), "d".into())]);
        assert_eq!(known(&turns).as_deref(), Some("id"));
        assert!(known(&[]).is_none());
    }
}
