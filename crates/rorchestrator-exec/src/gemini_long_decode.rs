//! `open-sse/utils/geminiLongDecode.js`: Gemini returns at most 64K tokens per
//! request; longer answers are fetched by repeating it with a continuation
//! token and joined into one.

use crate::executors::{ExecRequest, base};
use crate::http::{Body, Response, once};
use bytes::Bytes;
use futures_util::{StreamExt, stream};
use jsval::{Js, JsMut, num, or, stringify, to_number};
use rorchestrator_providers::capabilities::capabilities_for;
use serde_json::{Value, json};

const HOP_TOKENS: f64 = 65_536.0;
const MAX_OUTPUT: f64 = 1_048_576.0;
const MAX_HOPS: usize = 20;

/// `getGeminiLongDecodeHops`: zero when one request is enough.
pub fn hops(provider: &str, model: &str, config: &Value, stream: bool) -> usize {
    let requested = to_number(config.at("maxOutputTokens"));
    let caps = capabilities_for(Some(provider), model);
    let limit = match caps.at("nonStreamingHopTokens").as_f64() {
        Some(n) if !stream => n,
        _ => HOP_TOKENS,
    };
    if caps.at("longDecode") != &Value::Bool(true) || requested.is_nan() || requested <= limit {
        return 0;
    }
    MAX_HOPS.max((MAX_OUTPUT / limit).ceil() as usize)
}

/// Some endpoints wrap the answer in `{ response }`.
fn is_wrapped(v: &Value) -> bool {
    v.is_object() && !v.at("candidates").truthy() && (v.at("response").is_object() || v.at("response").is_array())
}

/// The token to continue with, if this answer is not the end.
fn continuation(resp: &Value) -> Option<Value> {
    let cand = resp.at("candidates").nth(0);
    if !cand.at("finishReason").eq_str("CONTINUATION") {
        return None;
    }
    let token = or(cand.at("continuationToken"), resp.at("continuationToken"));
    token.truthy().then(|| token.clone())
}

/// `addGeminiUsage(total, usage)`
pub fn add_usage(total: &Value, usage: &Value) -> Value {
    let mut out = if total.is_object() { total.clone() } else { json!({}) };
    for (key, value) in usage.as_object().into_iter().flatten() {
        let sum = value.as_f64().map(|n| num(out.at(key).as_f64().unwrap_or(0.0) + n));
        out.set(key, sum.unwrap_or_else(|| value.clone()));
    }
    out
}

/// Sends the same request again with the token.
async fn next_hop(req: &ExecRequest, token: Value) -> Option<Response> {
    let mut req = req.clone();
    // Cloud Code takes it inside of its envelope.
    let body = if req.provider == "antigravity" { req.body.slot("request") } else { &mut req.body };
    body.set("continuationToken", token);
    match base::execute(&mut req).await {
        Ok(r) if r.response.ok() => return Some(r.response),
        Ok(r) => tracing::warn!("long decode hop failed: HTTP {}", r.response.status),
        Err(e) => tracing::warn!("long decode hop error: {e}"),
    }
    None
}

/// `withGeminiLongDecode`
pub async fn run(req: ExecRequest, mut first: Response, max_hops: usize) -> Response {
    first.headers.remove(http::header::CONTENT_LENGTH);
    first.headers.remove(http::header::CONTENT_ENCODING);
    if req.stream {
        first.body = stream_hops(req, first.body);
        return first;
    }
    let Response { status, headers, body } = first;
    let first = Response { status, headers: Default::default(), body };
    let body = match first.bytes().await {
        Ok(b) => once(join_hops(&req, b, max_hops).await),
        Err(e) => stream::iter([Err(e)]).boxed(),
    };
    Response { status, headers, body }
}

/// `continueGeminiJson`
async fn join_hops(req: &ExecRequest, body: Bytes, max_hops: usize) -> Bytes {
    let Some(root) = jsval::parse_body(&body) else { return body };
    let wrapped = is_wrapped(&root);
    let first = if wrapped { root.at("response") } else { &root };
    let parts_of = |v: &Value| v.at("candidates").nth(0).at("content").at("parts").items().to_vec();
    let mut parts = parts_of(first);
    let role = first.at("candidates").nth(0).at("content").at("role").clone();
    let mut usage = add_usage(&Value::Null, first.at("usageMetadata"));
    let mut token = continuation(first);
    let mut last = first.clone();
    let mut hops = 1;
    while let Some(t) = token.take()
        && hops < max_hops
    {
        let Some(response) = next_hop(req, t).await else { break };
        let Some(next) = response.json().await else {
            tracing::warn!("long decode hop returned invalid JSON");
            break;
        };
        let next = if is_wrapped(&next) { next.at("response").clone() } else { next };
        hops += 1;
        token = continuation(&next);
        parts.extend(parts_of(&next));
        usage = add_usage(&usage, next.at("usageMetadata"));
        last = next;
    }

    let mut candidates = last.at("candidates").items().to_vec();
    if candidates.is_empty() {
        candidates.push(json!({}));
    }
    let cand = &mut candidates[0];
    if cand.at("finishReason").eq_str("CONTINUATION") {
        cand.set("finishReason", "MAX_TOKENS");
    }
    let content = cand.slot("content");
    content.set("role", or(&role, &"model".into()).clone());
    content.set("parts", parts);
    last.set("candidates", candidates);
    if usage.as_object().is_some_and(|u| !u.is_empty()) {
        last.set("usageMetadata", usage);
    }
    let out = if wrapped {
        let mut root = root.clone();
        root.set("response", last);
        root
    } else {
        last
    };
    stringify(&out).into()
}

struct Hops {
    req: ExecRequest,
    body: Body,
    buffer: Vec<u8>,
    token: Option<Value>,
    usage_before: Value,
    usage: Value,
    wrapped: bool,
    count: usize,
    done: bool,
}

/// `continueGeminiStream`: passes every hop's events on, without the finish of
/// the ones in between.
fn stream_hops(req: ExecRequest, body: Body) -> Body {
    let state = Hops {
        req,
        body,
        buffer: Vec::new(),
        token: None,
        usage_before: json!({}),
        usage: Value::Null,
        wrapped: false,
        count: 1,
        done: false,
    };
    stream::unfold(state, |mut s| async move {
        let chunk = s.next().await?;
        s.done |= chunk.is_err();
        Some((chunk, s))
    })
    .boxed()
}

impl Hops {
    async fn next(&mut self) -> Option<Result<Bytes, String>> {
        while !self.done {
            match self.body.next().await {
                Some(Err(e)) => return Some(Err(e)),
                Some(Ok(chunk)) => {
                    self.buffer.extend_from_slice(&chunk);
                    if let Some(end) = self.buffer.iter().rposition(|b| *b == b'\n') {
                        let rest = self.buffer.split_off(end + 1);
                        let mut full = std::mem::replace(&mut self.buffer, rest);
                        full.pop();
                        return Some(Ok(self.lines(&full)));
                    }
                }
                None if !self.buffer.is_empty() => {
                    let rest = std::mem::take(&mut self.buffer);
                    return Some(Ok(self.lines(&rest)));
                }
                None => {
                    let token = self.token.take()?;
                    let next = match self.count < MAX_HOPS {
                        true => next_hop(&self.req, token).await,
                        false => None,
                    };
                    let Some(next) = next else {
                        self.done = true;
                        return Some(Ok(self.truncated_finish()));
                    };
                    self.usage_before = add_usage(&self.usage_before, &self.usage);
                    self.usage = Value::Null;
                    self.body = next.body;
                    self.count += 1;
                }
            }
        }
        None
    }

    fn lines(&mut self, bytes: &[u8]) -> Bytes {
        let text = String::from_utf8_lossy(bytes);
        text.split('\n').map(|l| self.line(l)).collect::<String>().into()
    }

    fn line(&mut self, raw: &str) -> String {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        let data = line.strip_prefix("data:").and_then(|d| jsval::parse(jsval::text::trim_start(d)));
        let Some(mut event) = data.filter(|e| e.is_object() || e.is_array()) else {
            return format!("{line}\n");
        };
        let wrapped = is_wrapped(&event);
        self.wrapped |= wrapped;
        let resp = if wrapped { event.slot("response") } else { &mut event };
        let token = continuation(resp);
        if let Some(cand) = resp.get_mut("candidates").and_then(|c| c.get_mut(0)) {
            if token.is_some() {
                cand.del("finishReason");
            } else if cand.at("finishReason").eq_str("CONTINUATION") {
                cand.set("finishReason", "MAX_TOKENS");
            }
            cand.del("continuationToken");
        }
        if token.is_some() {
            self.token = token;
        }
        resp.del("continuationToken");
        if resp.at("usageMetadata").truthy() {
            self.usage = resp.at("usageMetadata").clone();
            resp.set("usageMetadata", add_usage(&self.usage_before, &self.usage));
        }
        format!("data: {}\n", stringify(&event))
    }

    /// The end of a turn that stopped before the model did.
    fn truncated_finish(&self) -> Bytes {
        let mut resp = json!({"candidates": [{"finishReason": "MAX_TOKENS", "index": 0}]});
        let usage = add_usage(&self.usage_before, &self.usage);
        if usage.as_object().is_some_and(|u| !u.is_empty()) {
            resp.set("usageMetadata", usage);
        }
        let event = if self.wrapped { json!({"response": resp}) } else { resp };
        format!("data: {}\n\n", stringify(&event)).into()
    }
}
