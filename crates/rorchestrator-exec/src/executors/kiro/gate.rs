//! Holds an answer of Kiro back until it is complete, and asks once more when
//! it is broken, empty or only an announcement (`runIntegrityRecovery` of
//! `executors/kiro.js`).

use super::events::{Reader, error_event};
use crate::http::{Body, ExecError, Response};
use bytes::Bytes;
use futures_util::{StreamExt, stream};
use jsval::{Js, JsMut, Value, json, len16, re, trim};
use rorchestrator_providers::runtime::STREAM_FIRST_CHUNK_TIMEOUT_MS;
use std::collections::HashMap;
use std::time::Duration;
use tokio::time::timeout;

const MAX_BYTES: usize = 8 * 1024 * 1024;
const HEARTBEAT: Duration = Duration::from_secs(10);
const SHORT_FINAL_MAX: usize = 800;

pub struct Options {
    /// Ask again after a tool call that cannot be used.
    pub repair: bool,
    pub max_bytes: usize,
    /// How long to wait for the first bytes, and for more.
    pub first: Duration,
    pub stall: Duration,
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

/// `KIRO_INTEGRITY_GATE=off` passes an answer on as it comes.
pub fn enabled() -> bool {
    env("KIRO_INTEGRITY_GATE").as_deref() != Some("off")
}

impl Options {
    pub fn of(credentials: &Value) -> Self {
        let number = |name: &str| env(name).and_then(|v| v.trim().parse::<u64>().ok()).filter(|n| *n > 0);
        let both = number("KIRO_TOOL_CALL_REPAIR_TIMEOUT_MS").unwrap_or(*STREAM_FIRST_CHUNK_TIMEOUT_MS);
        let wait = |name: &str| Duration::from_millis(number(name).unwrap_or(both));
        Options {
            repair: credentials.at("providerSpecificData").at("kiroToolCallRepair") != &Value::Bool(false)
                && env("KIRO_TOOL_CALL_REPAIR").as_deref() != Some("false"),
            max_bytes: number("KIRO_TOOL_CALL_REPAIR_BUFFER_MAX_BYTES").map_or(MAX_BYTES, |n| n as usize),
            first: wait("KIRO_TOOL_CALL_REPAIR_TTFT_TIMEOUT_MS"),
            stall: wait("KIRO_TOOL_CALL_REPAIR_STALL_TIMEOUT_MS"),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Complete,
    /// Only "...".
    Ellipsis,
    /// "Next I'll check the logs."
    ShortFinal,
    InvalidTool,
    RetryableStop,
    MissingTerminal,
    TerminalStop,
    UpstreamError,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Complete => "complete",
            Kind::Ellipsis => "ellipsis",
            Kind::ShortFinal => "short_final",
            Kind::InvalidTool => "invalid_tool",
            Kind::RetryableStop => "retryable_stop",
            Kind::MissingTerminal => "missing_terminal",
            Kind::TerminalStop => "terminal_stop",
            Kind::UpstreamError => "upstream_error",
        }
    }

    /// Goes to the end of the user's turn when the request is sent again.
    fn instruction(self) -> Option<&'static str> {
        Some(match self {
            Kind::InvalidTool => "Retry the previous response because its Kiro tool_call wrapper was malformed. If you use the wrapper tool named tool_call, its input must contain a non-empty name and an arguments field.",
            Kind::Ellipsis => "Retry the previous response because it ended with only an ellipsis. Return the complete final answer, not only ... or ….",
            Kind::ShortFinal => "Retry the previous response because its final only announced a future action. Complete the check now and return the result or a concrete blocker.",
            _ => return None,
        })
    }
}

struct Attempt {
    kind: Kind,
    message: String,
    details: Value,
    sse: String,
}

impl Attempt {
    fn is_final(&self) -> bool {
        matches!(self.kind, Kind::TerminalStop | Kind::UpstreamError)
    }

    fn failure(&self) -> String {
        let code = if self.details.at("terminal_provenance").eq_str("integrity_buffer_exceeded") {
            "kiro_integrity_buffer_exceeded"
        } else if self.kind == Kind::UpstreamError {
            "kiro_upstream_eventstream_error"
        } else {
            match self.details.at("stop_disposition").text() {
                "terminal_refusal" => "kiro_terminal_refusal",
                "terminal_incomplete" => "kiro_terminal_incomplete",
                _ => "kiro_unknown_stop_reason",
            }
        };
        let message = if self.message.is_empty() { "Kiro stream ended with a terminal failure" } else { &self.message };
        error_event(code, message, Some(self.details.clone()))
    }
}

fn is_ellipsis(text: &str) -> bool {
    matches!(trim(text), "..." | "…")
}

/// Whether the whole answer only says what comes next. Kept narrow: a wrong
/// yes would throw away a good answer.
fn only_announces(text: &str) -> bool {
    let text = trim(text).replace('’', "'");
    // One answer that was seen in practice, by its form.
    if re!(r"^目前證據顯示[\s\S]{1,700}[。.!？?；;]\s*最後補查\s+504\s+access\s+log[，,]\s*確認\s+host[／/]路徑與是否為集中流量[。.!]?$", "iu").test(&text) {
        return true;
    }
    let english = re!(r"^(?:(?:next|now|then)\b[\s,:-]*)?(?:i(?:'ll| will| am going to| need to)|let me)\s+(?:verify|check|confirm|validate|investigate|trace|continue|follow up|test)\b", "iu");
    let english_result = re!(r"(?:[:;\n]|[.!?]\s+\S|\b(?:status|checksum|response|deployment)\s+(?:is|are|was|were|matches?|equals?|returned)\b)", "iu");
    if english.test(&text) && english_result.test(&text) {
        return false;
    }
    let chinese = re!(r"^(?:(?:現在|接著|接下來|下一步)[，,:：\s]*(?:我(?:只)?(?:會|要|將|再)?\s*)?|我只再|我(?:會|要|將)(?:再|重新)?)(?:補|抓取|查|確認|驗證|追|繼續|檢查|測試)", "u");
    let chinese_result = re!(r"(?:[。！？]\s*\S|(?:版本|狀態|回應|結果|部署|校驗碼)(?:是|為|等於|顯示))", "u");
    if chinese.test(&text) && chinese_result.test(&text) {
        return false;
    }
    let announces = re!(r"^(?:(?:(?:現在|接著|接下來|下一步)[，,:：\s]*(?:我(?:只)?(?:會|要|將|再)?\s*)?|我只再)(?:補|查|確認|驗證|追(?:查|蹤)?|繼續|檢查|測試)|我(?:會|要|將)(?:再|重新)?(?:補(?:齊|查)?|抓取|查(?:詢)?|確認|驗證|追(?:查|蹤)?|繼續|檢查|測試)|(?:(?:next|now|then)\b[\s,:-]*)?(?:i(?:'ll| will| am going to| need to)|let me)\s+(?:verify|check|confirm|validate|investigate|trace|continue|follow up|test)\b)", "iu");
    let waits = re!(r"(?:請(?:你|先)|你(?:先|需要|可以|提供|確認|批准|允許)|等待(?:你|使用者)|等你|核准|同意|授權|\b(?:after|when|once)\s+you\b|\byour\s+(?:approval|confirmation|permission|input)\b|\bwait(?:ing)?\s+for\s+you\b|\bplease\s+(?:approve|confirm|provide|send)\b)", "iu");
    let completed = re!(r"(?:已(?:經)?完成|完成(?:了|驗證|確認)|修復完成|確認無誤|驗證(?:完成|通過)|測試(?:均)?通過|結論|總結|\b(?:done|completed|fixed|verified|confirmed|passed|in conclusion|summary)\b|\b(?:is|are) complete\b)", "iu");
    let evidence = re!(r"(?:顯示|發現|因此|成功|失敗|正常|無錯誤|沒有錯誤|\b(?:found|shows?|showed|because|therefore|succeeded|failed|healthy|green|no errors?)\b)", "iu");
    !text.is_empty()
        && len16(&text) <= SHORT_FINAL_MAX
        && announces.test(&text)
        && !waits.test(&text)
        && !completed.test(&text)
        && !evidence.test(&text)
}

/// `readIntegrityAttempt`: one whole answer and what is wrong with it.
async fn attempt(mut body: Body, model: &str, names: &HashMap<String, String>, options: &Options, which: &str) -> Attempt {
    let mut reader = Reader::new(model, names, (options.max_bytes / 2).max(1));
    let mut sse = String::new();
    let mut wait = options.first;
    loop {
        let next = match timeout(wait, body.next()).await {
            Ok(next) => next,
            Err(_) => {
                let phase = if wait == options.first && sse.is_empty() { "timed out before first chunk" } else { "stalled" };
                let details = json!({
                    "attempt": which, "terminal_provenance": "transport_read_error", "transport_state": "upstream_error",
                    "stop_reason": null, "stop_disposition": "terminal_incomplete", "response_state": "no_semantic_output",
                    "event_counts": {}, "incomplete_frame_bytes": 0,
                });
                let message = format!("Kiro integrity validation {phase}");
                return Attempt { kind: Kind::MissingTerminal, message, details, sse: String::new() };
            }
        };
        wait = options.stall;
        sse += &match next {
            Some(Ok(bytes)) => reader.read(&bytes),
            Some(Err(e)) => reader.broken(&e),
            None => reader.finish(),
        };
        if sse.len() > options.max_bytes {
            return Attempt {
                kind: Kind::TerminalStop,
                message: format!("Kiro integrity buffer exceeded {} bytes", options.max_bytes),
                details: json!({"terminal_provenance": "integrity_buffer_exceeded"}),
                sse: String::new(),
            };
        }
        if reader.ending.is_some() {
            break;
        }
    }
    let ending = reader.ending.take().unwrap_or_default();
    let provenance = ending.provenance.as_str();
    let kind = match ending.disposition.as_str() {
        "retryable_protocol_failure" if provenance == "invalid_tool_call" => Kind::InvalidTool,
        "retryable_protocol_failure" => Kind::RetryableStop,
        "terminal_incomplete" | "terminal_refusal" | "unknown_failure" => match provenance {
            "upstream_eventstream_error" => Kind::UpstreamError,
            "integrity_buffer_exceeded" | "metadata_stop_reason" | "message_stop_event" => Kind::TerminalStop,
            _ => Kind::MissingTerminal,
        },
        _ if reader.has_tools => Kind::Complete,
        _ if is_ellipsis(&reader.content) || (trim(&reader.content).is_empty() && is_ellipsis(&reader.reasoning)) => Kind::Ellipsis,
        _ if only_announces(&reader.content) => Kind::ShortFinal,
        _ => Kind::Complete,
    };
    let mut details = json!({"attempt": which});
    for (key, value) in ending.details.as_object().into_iter().flatten() {
        details.set(key, value.clone());
    }
    Attempt { kind, message: reader.error.unwrap_or_default(), details, sse }
}

fn with_instruction(body: &Value, instruction: &str) -> Value {
    let mut out = body.clone();
    let message = out.get_mut("conversationState").and_then(|s| s.get_mut("currentMessage")).and_then(|m| m.get_mut("userInputMessage"));
    if let Some(message) = message {
        let content = message.at("content").text();
        let content = if content.is_empty() { instruction.into() } else { format!("{content}\n\n{instruction}") };
        message.set("content", content);
    }
    out
}

/// The start of an error page.
async fn head(response: Response, limit: usize, stall: Duration) -> String {
    let mut out = Vec::new();
    let mut body = response.body;
    while out.len() < limit {
        match timeout(stall, body.next()).await {
            Ok(Some(Ok(bytes))) => out.extend_from_slice(&bytes),
            Ok(None) => break,
            _ => return String::new(),
        }
    }
    out.truncate(limit);
    String::from_utf8_lossy(&out).into_owned()
}

/// `runIntegrityRecovery`: the events for the client. `again` sends a request
/// body and is called at most once.
pub async fn recover<F>(first: Body, body: &Value, model: &str, names: &HashMap<String, String>, options: &Options, again: F) -> Result<String, String>
where
    F: AsyncFnOnce(Value) -> Result<Response, ExecError>,
{
    let first = attempt(first, model, names, options, "initial").await;
    if first.kind == Kind::Complete {
        return Ok(first.sse);
    }
    if first.is_final() {
        return Ok(first.failure());
    }
    if first.kind == Kind::InvalidTool && !options.repair {
        return Ok(error_event("invalid_kiro_tool_call", &first.message, Some(first.details)));
    }
    tracing::debug!("[Kiro] asking again: {}", first.kind.name());
    let body = first.kind.instruction().map_or_else(|| body.clone(), |i| with_instruction(body, i));
    let retry = again(body).await.map_err(|e| e.message)?;
    if !retry.ok() {
        let status = retry.status;
        let text = head(retry, options.max_bytes.min(4096), options.stall).await;
        let text = if text.is_empty() { format!("Kiro integrity retry failed with HTTP {status}") } else { text };
        return Ok(error_event("kiro_integrity_retry_upstream_error", &text, Some(json!({"status": status}))));
    }
    let second = attempt(retry.body, model, names, options, "retry").await;
    if second.kind == Kind::Complete {
        return Ok(second.sse);
    }
    if second.is_final() {
        return Ok(second.failure());
    }
    let code = match second.kind {
        Kind::Ellipsis => "kiro_ellipsis_retry_failed",
        Kind::ShortFinal => "kiro_short_final_retry_failed",
        Kind::InvalidTool => "kiro_tool_call_repair_retry_failed",
        _ => "kiro_missing_terminal_retry_failed",
    };
    let why = if second.message.is_empty() { second.kind.name() } else { &second.message };
    let message = format!("Kiro integrity validation failed after one bounded retry: {why}");
    Ok(error_event(code, &message, Some(json!({"attempts": [first.details, second.details]}))))
}

/// The body for the client: signs of life until `answer` is there.
pub fn held(answer: impl Future<Output = Result<String, String>> + Send + 'static) -> Body {
    const ALIVE: &[u8] = b": kiro-validation\n\n";
    let waiting = stream::unfold(Some(Box::pin(answer)), |answer| async move {
        let mut answer = answer?;
        let text = match timeout(HEARTBEAT, &mut answer).await {
            Err(_) => return Some((Ok(Bytes::from_static(ALIVE)), Some(answer))),
            Ok(Ok(text)) => text,
            Ok(Err(e)) => {
                let message = if e.is_empty() { "Kiro integrity validation failed" } else { &e };
                error_event("kiro_integrity_gate_failed", message, None)
            }
        };
        Some((Ok(Bytes::from(text)), None))
    });
    stream::iter([Ok(Bytes::from_static(ALIVE))]).chain(waiting).boxed()
}

/// An answer passed on as it comes, without a second try.
pub fn direct(body: Body, model: String, names: HashMap<String, String>) -> Body {
    let (send, receive) = tokio::sync::mpsc::channel::<Result<Bytes, String>>(16);
    tokio::spawn(async move {
        let mut body = body;
        let mut reader = Reader::new(&model, &names, MAX_BYTES / 2);
        while reader.ending.is_none() {
            let text = tokio::select! {
                () = send.closed() => return,
                next = body.next() => match next {
                    Some(Ok(bytes)) => reader.read(&bytes),
                    Some(Err(e)) => reader.broken(&e),
                    None => reader.finish(),
                },
            };
            if !text.is_empty() && send.send(Ok(text.into())).await.is_err() {
                return;
            }
        }
    });
    stream::unfold(receive, |mut r| async move { r.recv().await.map(|v| (v, r)) }).boxed()
}
