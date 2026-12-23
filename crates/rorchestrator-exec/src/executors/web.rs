//! What the providers behind a web page have in common: answers in the format of OpenAI.

use crate::browser;
use crate::executors::{ExecRequest, ExecResponse};
use crate::http::{ExecError, Response};
use bytes::Bytes;
use futures_util::StreamExt;
use http::HeaderValue;
use jsval::{Value, env, json, stringify};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

pub const SERVED: [&str; 7] = [
    "chatgpt-web",
    "deepseek-web",
    "gemini-web",
    "grok-web",
    "muse-web",
    "perplexity-web",
    "uc-web",
];

/// Why a request failed, with the status that decides about another account.
pub struct Failed(pub u16, pub String);

impl From<ExecError> for Failed {
    fn from(e: ExecError) -> Self {
        let message = e.cause.map_or(e.message.clone(), |cause| format!("{}: {cause}", e.message));
        // Without a browser no account works. A page that looks different will not heal by itself.
        let status = if message == browser::NO_BROWSER { 503 } else if message.contains("Timeout") { 400 } else { 502 };
        Failed(status, message)
    }
}

pub fn error(status: u16, message: &str) -> Response {
    Response::local(status, "application/json", stringify(&json!({"error": {"message": message, "type": "upstream_error"}})))
}

pub fn answer(result: Result<Response, Failed>, req: ExecRequest, url: &str) -> ExecResponse {
    let response = result.unwrap_or_else(|Failed(status, message)| error(status, &message));
    ExecResponse { response, url: url.into(), headers: json!({}), body: req.body }
}

pub fn completion(id: &str, model: &str, message: Value, usage: (usize, usize)) -> Response {
    let body = json!({
        "id": id, "object": "chat.completion", "created": env::now_secs(), "model": model,
        "choices": [{"index": 0, "message": message, "finish_reason": "stop", "logprobs": null}],
        "usage": {"prompt_tokens": usage.0, "completion_tokens": usage.1, "total_tokens": usage.0 + usage.1},
    });
    Response::local(200, "application/json", stringify(&body))
}

/// Sends the parts of an answer. It fails when the client is gone.
pub struct Chunks {
    out: UnboundedSender<Bytes>,
    id: String,
    model: String,
    created: i64,
}

impl Chunks {
    pub fn new(id: String, model: &str) -> (Self, Response) {
        let (out, parts) = unbounded_channel();
        (Chunks { out, id, model: model.into(), created: env::now_secs() }, streamed(parts))
    }

    pub fn open(&self) -> bool {
        !self.out.is_closed()
    }

    fn raw(&self, value: &Value) {
        let _ = self.out.send(format!("data: {}\n\n", stringify(value)).into());
    }

    pub fn delta(&self, delta: Value) {
        self.part(delta, None);
    }

    fn part(&self, delta: Value, reason: Option<&str>) {
        self.raw(&json!({
            "id": self.id, "object": "chat.completion.chunk", "created": self.created, "model": self.model,
            "choices": [{"index": 0, "delta": delta, "finish_reason": reason}],
        }));
    }

    pub fn end(self, failed: Option<&str>) {
        match failed {
            Some(message) => self.raw(&json!({"error": {"message": message}})),
            None => self.part(json!({}), Some("stop")),
        }
        let _ = self.out.send("data: [DONE]\n\n".into());
    }
}

fn streamed(parts: UnboundedReceiver<Bytes>) -> Response {
    let mut response = Response::local(200, "text/event-stream", String::new());
    response.headers.insert(http::header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    let body = futures_util::stream::unfold(parts, |mut parts| async { Some((Ok(parts.recv().await?), parts)) });
    response.body = body.boxed();
    response
}

/// `chatcmpl-<kind>-<12 characters>`
pub fn new_id(kind: &str) -> String {
    format!("chatcmpl-{kind}-{}", &env::uuid()[..12])
}

/// These pages have tools of their own and cannot be given others.
pub fn refuse_tools(body: &Value, name: &str) -> Result<(), Failed> {
    use jsval::Js;
    for (key, kind) in [("tools", "OpenAI function"), ("functions", "legacy function")] {
        let asked = body.at(key);
        if !asked.is_null() && asked.as_array().is_none_or(|list| !list.is_empty()) {
            return Err(Failed(400, format!("{name} does not support {kind} tools")));
        }
    }
    Ok(())
}

/// The browser connects directly. An account that must not be seen without its proxy stays off.
pub fn refuse_proxy(proxy: &Value, url: &str) -> Result<(), Failed> {
    if crate::http::required_proxy(url, proxy).is_ok_and(|p| p.is_none()) && !crate::http::wants_proxy(proxy) {
        return Ok(());
    }
    Err(Failed(400, "Web sessions cannot use the proxy of this account".into()))
}

/// A picture or video out of a page.
pub struct Media {
    pub data: String,
    pub mime: String,
    pub size: (u64, u64),
}
