//! The files of one request, for debugging (`open-sse/utils/requestLogger.js`):
//! `logs/<source>_<target>_<model>_<time>/`, only with `ENABLE_REQUEST_LOGS=true`.
//! The JS writes headers with their tokens; nothing secret is written here.

use super::log;
use jsval::{JsMut, Value, date, json, len16, parse, re, stringify, stringify_pretty, trim};
use rorchestrator_exec::http::Response as Upstream;
use rorchestrator_providers::runtime::thinking_limits::FRAME_CHARS;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;

pub fn enabled() -> bool {
    std::env::var("ENABLE_REQUEST_LOGS").is_ok_and(|v| v == "true")
}

#[derive(Clone)]
pub struct RequestLog {
    dir: PathBuf,
    secrets: Vec<String>,
}

impl RequestLog {
    /// `known`: values whose tokens must not turn up in any file.
    pub fn new(source: &str, target: &str, model: &str, known: &[&Value]) -> Option<Self> {
        if !enabled() {
            return None;
        }
        let model = re!(r"[/:\\]", "g").sub(if model.is_empty() { "unknown" } else { model }, "-");
        let time = chrono::Local::now().format("%Y%m%d_%H%M%S_%3f");
        let dir = PathBuf::from("logs").join(format!("{source}_{target}_{model}_{time}"));
        if let Err(e) = fs::create_dir_all(&dir) {
            log::warn("LOG", &format!("Failed to create log session: {e}"));
            return None;
        }
        let mut secrets = Vec::new();
        known.iter().for_each(|v| collect(v, false, &mut secrets));
        Some(RequestLog { dir, secrets })
    }

    pub fn json(&self, name: &str, fields: Value) {
        let mut out = json!({"timestamp": date::now_iso()});
        for (k, v) in fields.as_object().into_iter().flatten() {
            out.set(k, v.clone());
        }
        rorchestrator_db::request_details::redact_reasoning(&mut out);
        for (k, v) in out.get_mut("headers").and_then(Value::as_object_mut).into_iter().flatten() {
            if is_secret(k) {
                *v = "[redacted]".into();
            }
        }
        if let Err(e) = fs::write(self.dir.join(name), self.clean(stringify_pretty(&out, 2))) {
            log::warn("LOG", &format!("Failed to write {name}: {e}"));
        }
    }

    pub fn provider_response(&self, upstream: &(u16, Value), body: &Value) {
        let (status, headers) = upstream;
        let text = http::StatusCode::from_u16(*status).ok().and_then(|s| s.canonical_reason());
        let fields = json!({"status": status, "statusText": text.unwrap_or(""), "headers": headers, "body": body});
        self.json("5_res_provider.json", fields);
    }

    pub fn stream(&self, name: &str) -> StreamLog {
        StreamLog { log: self.clone(), name: name.to_string(), pending: Vec::new(), skipping: false }
    }

    fn clean(&self, mut text: String) -> String {
        for secret in &self.secrets {
            text = text.replace(secret, "[redacted]");
        }
        re!(r"([?&](?:key|[\w-]*token|api[_-]?key)=)[^&\s\x22\\]+", "gi").sub(&text, "$1[redacted]")
    }
}

fn is_secret(name: &str) -> bool {
    re!("auth|cookie|secret|token(?!s)|key", "i").test(name)
}

fn collect(v: &Value, secret: bool, out: &mut Vec<String>) {
    match v {
        Value::Object(m) => m.iter().for_each(|(k, v)| collect(v, is_secret(k), out)),
        Value::String(s) if secret && s.len() >= 8 => {
            out.push(s.clone());
            out.extend(s.strip_prefix("Bearer ").filter(|t| t.len() >= 8).map(str::to_string));
        }
        _ => {}
    }
}

/// Status and headers, kept before the body is read.
pub fn head(upstream: &Upstream) -> (u16, Value) {
    let mut headers = json!({});
    for (k, v) in &upstream.headers {
        headers.set(k.as_str(), String::from_utf8_lossy(v.as_bytes()).as_ref());
    }
    (upstream.status, headers)
}

/// `createReasoningLogFilter`: only whole lines are written, because a chunk
/// can split even the name of a field with private reasoning.
pub struct StreamLog {
    log: RequestLog,
    name: String,
    pending: Vec<u8>,
    skipping: bool,
}

impl StreamLog {
    pub fn push(&mut self, chunk: &[u8]) {
        let mut out = String::new();
        for piece in chunk.split_inclusive(|b| *b == b'\n') {
            self.pending.extend_from_slice(piece);
            if piece.last() == Some(&b'\n') {
                let line = std::mem::take(&mut self.pending);
                if !std::mem::take(&mut self.skipping) {
                    out += &safe_line(&String::from_utf8_lossy(&line[..line.len() - 1]));
                }
            } else if self.skipping || self.pending.len() > FRAME_CHARS {
                self.pending.clear();
                self.skipping = true;
            }
        }
        if !out.is_empty() {
            let file = OpenOptions::new().create(true).append(true).open(self.log.dir.join(&self.name));
            // A failed append is ignored, like in the JS.
            let _ = file.and_then(|mut f| f.write_all(self.log.clean(out).as_bytes()));
        }
    }
}

fn safe_line(line: &str) -> String {
    let text = trim(line);
    if len16(line) > FRAME_CHARS {
        String::new()
    } else if text.is_empty() || text == "data: [DONE]" || re!(r"^event: *[\w.-]+$").test(text) {
        format!("{line}\n")
    } else if let Some(data) = text.strip_prefix("data:") {
        match parse(data) {
            Some(mut v) => {
                rorchestrator_db::request_details::redact_reasoning(&mut v);
                format!("data: {}\n", stringify(&v))
            }
            None => "data: [omitted]\n".into(),
        }
    } else {
        String::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_token_reaches_a_file() {
        let account = json!({"apiKey": "sk-abcdefgh", "providerSpecificData": {"copilotToken": "tid=1234567"}, "name": "a name here"});
        let mut secrets = Vec::new();
        collect(&account, false, &mut secrets);
        collect(&json!({"authorization": "Bearer client-key-1"}), false, &mut secrets);
        let log = RequestLog { dir: PathBuf::new(), secrets };
        let text = "sk-abcdefgh tid=1234567 client-key-1 a name here https://x/?a=1&key=zzz&b=2 \"?key=q\",";
        assert_eq!(log.clean(text.into()), "[redacted] [redacted] [redacted] a name here https://x/?a=1&key=[redacted]&b=2 \"?key=[redacted]\",");
        for name in ["Authorization", "x-api-key", "x-goog-api-key", "Cookie", "set-cookie", "x-amz-security-token"] {
            assert!(is_secret(name), "{name}");
        }
        assert!(!is_secret("anthropic-ratelimit-tokens-limit"));
    }
}
