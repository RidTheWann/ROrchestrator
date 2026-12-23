//! `open-sse/shared/qoder/sse.js` and the reading half of the executor: Qoder
//! wraps OpenAI chunks in `{statusCodeValue, body}` and sends the token counts
//! after the chunk that ends the answer, where clients do not look for them.

use super::lines::take_lines;
use crate::http::Body;
use bytes::Bytes;
use futures_util::{StreamExt, stream};
use jsval::env::{now_ms, now_secs};
use jsval::text::trim_start;
use jsval::{Js, JsMut, js_string, len16, num, or, re, slice16, stringify, to_number, trim};
use serde_json::{Value, json};

const DONE: &str = "data: [DONE]\n\n";

/// `truncate(s, n)`
pub fn truncate(s: &str, n: usize) -> String {
    if len16(s) > n { format!("{}...", slice16(s, 0, Some(n as i64))) } else { s.into() }
}

/// `isBillingBlock(inner)`: the account has no quota left.
pub fn is_billing_block(inner: &str) -> bool {
    let code = jsval::parse(inner).map(|v| v.at("code").clone()).filter(|c| !c.is_null());
    inner.to_lowercase().contains("pricingurl")
        || code.is_some_and(|c| matches!(js_string(&c).as_str(), "110" | "112"))
        || re!(r#""code"\s*:\s*"112""#).test(inner)
}

/// The `body` of an envelope as text.
fn inner_of(envelope: &Value) -> String {
    match envelope.at("body") {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        v => stringify(v),
    }
}

/// An error in the first frame, while the answer can still have a status.
#[derive(Debug, PartialEq)]
pub struct FirstError {
    pub status: f64,
    pub message: String,
    pub billing: bool,
}

impl FirstError {
    pub fn http_status(&self) -> u16 {
        match self.status {
            _ if self.billing => 403,
            s if s.fract() == 0.0 && (400.0..=599.0).contains(&s) => s as u16,
            _ => 502,
        }
    }
}

/// `peekFirstQoderFrame(reader)`: reads up to the first event. What was read is
/// returned for [`unwrap`].
pub async fn peek(body: &mut Body) -> Result<(Vec<u8>, Option<FirstError>), String> {
    let (mut seen, mut at) = (Vec::new(), 0);
    loop {
        let end = seen[at..].iter().position(|b| *b == b'\n').map(|i| at + i);
        let line = match end {
            Some(end) => &seen[at..end],
            None => match body.next().await {
                Some(bytes) => {
                    seen.extend_from_slice(&bytes?);
                    continue;
                }
                None => &seen[at..],
            },
        };
        let error = first_error(&String::from_utf8_lossy(line));
        match (error, end) {
            (Some(verdict), _) => return Ok((seen, verdict)),
            (None, Some(end)) => at = end + 1,
            (None, None) => return Ok((seen, None)),
        }
    }
}

/// `None` for a line that is no event.
fn first_error(line: &str) -> Option<Option<FirstError>> {
    let data = trim_start(trim(line).strip_prefix("data:")?);
    let Some(envelope) = jsval::parse(data).filter(|_| data != "[DONE]") else { return Some(None) };
    let status = envelope.get("statusCodeValue").map_or(200.0, to_number);
    if status == 200.0 || status.is_nan() {
        return Some(None);
    }
    let inner = inner_of(&envelope);
    let billing = is_billing_block(&inner);
    let message = if inner.is_empty() { format!("upstream status {}", jsval::fmt_num(status)) } else { inner };
    Some(Some(FirstError { status, message, billing }))
}

/// `a ?? b ?? …`, where the last one may be null.
fn first_known<'a>(values: &[Option<&'a Value>]) -> Option<&'a Value> {
    values.iter().copied().flatten().find(|v| !v.is_null()).or(values.last().copied().flatten())
}

/// `num(v)`
fn finite(v: Option<&Value>) -> Option<f64> {
    v.map(to_number).filter(|n| n.is_finite())
}

/// `canonicalizeQoderUsage(usage)`
pub fn canonical_usage(usage: &Value) -> Option<Value> {
    if !usage.is_object() {
        return None;
    }
    let count = |keys: &[&str]| finite(first_known(&keys.iter().map(|k| usage.get(*k)).collect::<Vec<_>>()));
    let prompt = count(&["prompt_tokens", "input_tokens"]);
    let completion = count(&["completion_tokens", "output_tokens"]);
    if prompt.is_none() && completion.is_none() {
        return None;
    }
    let (prompt, completion) = (prompt.unwrap_or(0.0), completion.unwrap_or(0.0));
    let mut details = Some(usage.at("prompt_tokens_details")).filter(|d| d.is_object()).cloned().unwrap_or(json!({}));
    let own = |name: &str| details.get(name).cloned();
    let (own_cached, own_created) = (own("cached_tokens"), own("cache_creation_tokens"));
    let cached = finite(first_known(&[
        own_cached.as_ref(),
        usage.get("cached_tokens"),
        usage.get("prompt_cache_hit_tokens"),
        usage.get("cache_read_input_tokens"),
    ]));
    let created = finite(first_known(&[own_created.as_ref(), usage.get("cache_creation_input_tokens")]));
    let mut out = json!({
        "prompt_tokens": num(prompt),
        "completion_tokens": num(completion),
        "total_tokens": num(finite(usage.get("total_tokens")).unwrap_or(prompt + completion)),
    });
    if let Some(cached) = cached {
        out.set("cached_tokens", num(cached));
        details.set("cached_tokens", num(cached));
    }
    if let Some(created) = created {
        details.set("cache_creation_tokens", num(created));
    }
    if details.as_object().is_some_and(|d| !d.is_empty()) {
        out.set("prompt_tokens_details", details);
    }
    let spent = usage.at("completion_tokens_details");
    if spent.is_object() || spent.is_array() {
        out.set("completion_tokens_details", spent.clone());
    }
    if let Some(n) = finite(first_known(&[usage.get("reasoning_tokens"), spent.get("reasoning_tokens")])) {
        out.set("reasoning_tokens", num(n));
    }
    Some(out)
}

/// `createQoderSseCoalescer({ model })`: holds the end of the answer back until
/// the token counts are there.
struct Unwrapper {
    label: String,
    id: Value,
    created: Value,
    model: Value,
    finish: Value,
    usage: Option<Value>,
    /// The end went out with the last piece of the answer.
    finish_sent: bool,
    done: bool,
    out: Vec<u8>,
}

impl Unwrapper {
    fn emit(&mut self, data: &str) {
        self.out.extend_from_slice(format!("data: {}\n\n", re!(r"\r?\n", "g").sub(data, "")).as_bytes());
    }

    fn emit_done(&mut self) {
        self.out.extend_from_slice(DONE.as_bytes());
        self.done = true;
    }

    fn emit_end(&mut self) {
        let mut end = json!({
            "id": or(&self.id, &format!("qoder-{}", now_ms()).into()),
            "object": "chat.completion.chunk",
            "created": or(&self.created, &now_secs().into()),
            "model": or(&self.model, &self.label.as_str().into()),
            "choices": [{"index": 0, "delta": {}, "finish_reason": or(&self.finish, &"stop".into())}],
        });
        end.set_opt("usage", self.usage.take());
        self.finish = Value::Null;
        self.emit(&stringify(&end));
    }

    /// The end of the answer, whether it was announced or not.
    fn flush(&mut self) {
        if self.done {
            return;
        }
        if self.usage.is_some() || (self.finish.truthy() && !self.finish_sent) {
            self.emit_end();
        }
        self.emit_done();
    }

    /// `processLine(line)`
    fn line(&mut self, line: &str) {
        let Some(data) = trim(line).strip_prefix("data:").filter(|_| !self.done) else { return };
        let data = trim_start(data);
        if data == "[DONE]" {
            return self.flush();
        }
        let Some(envelope) = jsval::parse(data) else { return };
        let status = to_number(envelope.at("statusCodeValue"));
        let inner = inner_of(&envelope);
        if status == 200.0 || status == 0.0 || status.is_nan() {
            if !inner.is_empty() {
                self.chunk(&inner);
            }
            return;
        }
        let status = jsval::fmt_num(status);
        tracing::error!("Qoder error envelope, status {status}: {}", truncate(&inner, 300));
        let error = if is_billing_block(&inner) {
            // Not as text: the account must be seen to be blocked.
            json!({"error": {
                "message": if inner.is_empty() { format!("qoder billing block ({status})") } else { inner },
                "code": "qoder_billing_block",
                "status": 403,
                "type": "quota_error",
            }})
        } else {
            let message = if inner.is_empty() { format!("upstream status {status}") } else { truncate(&inner, 200) };
            json!({
                "id": format!("qoder-error-{}", now_ms()),
                "object": "chat.completion.chunk",
                "created": now_secs(),
                "model": self.label,
                "choices": [{
                    "index": 0,
                    "delta": {"content": format!("\n[qoder error {status}: {message}]")},
                    "finish_reason": "stop",
                }],
            })
        };
        self.emit(&stringify(&error));
        self.emit_done();
    }

    /// `handleInner(inner)`
    fn chunk(&mut self, inner: &str) {
        if inner == "[DONE]" {
            return self.flush();
        }
        let Some(chunk) = jsval::parse(inner) else { return self.emit(inner) };
        if !chunk.is_object() && !chunk.is_array() {
            return;
        }
        if let Some(id) = chunk.at("id").non_empty() {
            self.id = id.into();
        }
        if chunk.at("created").is_number() {
            self.created = chunk.at("created").clone();
        }
        if let Some(model) = chunk.at("model").non_empty() {
            self.model = model.into();
        }
        if let Some(usage) = canonical_usage(chunk.at("usage")) {
            self.usage = Some(usage);
        }
        let choice = chunk.at("choices").nth(0);
        let delta = choice.at("delta");
        let finish = or(or(choice.at("finish_reason"), delta.at("finish_reason")), chunk.at("finish_reason"));
        let says_something = delta.at("content").non_empty().is_some()
            || delta.at("reasoning_content").non_empty().is_some()
            || !delta.at("tool_calls").items().is_empty()
            || delta.at("role").truthy();
        if says_something {
            self.emit(inner);
            if finish.truthy() {
                self.finish_sent = true;
                self.finish = if self.usage.is_some() { finish.clone() } else { Value::Null };
            }
            if self.finish.truthy() && self.usage.is_some() {
                self.emit_end();
                self.emit_done();
            }
            return;
        }
        if finish.truthy() {
            self.finish = finish.clone();
        }
        // Usually the end and then the counts; no need to wait for more.
        if (self.finish.truthy() || self.finish_sent) && self.usage.is_some() {
            self.emit_end();
            self.emit_done();
        }
    }
}

/// `wrapQoderSSE(response, model)`: plain OpenAI events. `seen` was read from
/// `body` before. It ends with the answer: Qoder keeps the connection open.
pub fn unwrap(body: Body, seen: Vec<u8>, label: String) -> Body {
    let unwrapper = Unwrapper {
        label,
        id: Value::Null,
        created: Value::Null,
        model: Value::Null,
        finish: Value::Null,
        usage: None,
        finish_sent: false,
        done: false,
        out: Vec::new(),
    };
    stream::unfold(Some((body, seen, unwrapper)), |state| async move {
        let (mut body, mut buffer, mut to) = state?;
        loop {
            for line in take_lines(&mut buffer) {
                to.line(&line);
            }
            if to.done {
                return Some((Ok(Bytes::from(to.out)), None));
            }
            if !to.out.is_empty() {
                let out = std::mem::take(&mut to.out);
                return Some((Ok(Bytes::from(out)), Some((body, buffer, to))));
            }
            let Some(Ok(bytes)) = body.next().await else {
                to.line(&String::from_utf8_lossy(&buffer));
                to.flush();
                return Some((Ok(Bytes::from(to.out)), None));
            };
            buffer.extend_from_slice(&bytes);
        }
    })
    .boxed()
}
