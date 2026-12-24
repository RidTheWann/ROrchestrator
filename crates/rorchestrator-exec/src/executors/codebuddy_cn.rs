//! CodeBuddy CN executor (`open-sse/executors/codebuddy-cn.js`).

use super::codebuddy_stream::normalize_codebuddy_stream;
use super::{ExecRequest, ExecResponse, base, default};
use crate::error::UpstreamError;
use crate::http::ExecError;
use http::header;
use jsval::{Js, JsMut, Value, date, json, re};

const NEUTRAL_PROMPT: &str =
    "You are a helpful AI assistant that helps with software engineering tasks.";
const AGENT_PATTERN: &str = r"you are claude code|claude.?code.+official.+cli|anthropic.+official.+cli|anxthxropic.+official.+cli|you are (?:cursor|windsurf|cline|aider|continue|copilot|cody)|you are an? (?:ai )?(?:coding |code )?agent|cc_entrypoint\s*=\s*(?:cli|vscode|jetbrains|gui)|claude.?code.+issues|give feedback.+claude.?code|you are .{0,30}(?:powerful )?ai agent|orchestration capabilities|OhMyOpenCode|<agent-identity>|<Role>|<Behavior_Instructions>";

fn flatten_content(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(arr) => arr
            .iter()
            .filter_map(|b| b.at("text").as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// `CodeBuddyExecutor.transformRequest`
pub fn transform_request(req: &ExecRequest) -> Value {
    let config = default::config("codebuddy-cn");
    let mut transformed = default::transform_request(
        "codebuddy-cn",
        config,
        &req.model,
        req.body.clone(),
        req.stream,
        &req.credentials,
    );
    if !transformed.is_object() {
        return transformed;
    }
    transformed.set("stream", true);

    if let Some(messages) = transformed.get_mut("messages").and_then(Value::as_array_mut) {
        let pattern = re!(AGENT_PATTERN, "i");
        for message in messages.iter_mut() {
            if !message.is_object() || !message.at("role").eq_str("system") {
                continue;
            }
            let text = flatten_content(message.at("content"));
            if text.is_empty() {
                continue;
            }
            if text.len() > 2000 || pattern.test(&text) {
                if message.at("content").is_string() {
                    message.set("content", NEUTRAL_PROMPT);
                } else {
                    message.set("content", json!([{ "type": "text", "text": NEUTRAL_PROMPT }]));
                }
            }
        }
    }

    match transformed.at("reasoning_effort").as_str() {
        Some("none" | "off") => {
            transformed.del("reasoning_effort");
        }
        Some(eff) if !eff.is_empty() => {
            transformed.set("reasoning_summary", "auto");
        }
        _ => {}
    }
    transformed
}

/// `CodeBuddyExecutor.parseError` (shared with `codebuddy-intl`).
pub fn parse_error(_status: u16, body_text: &str) -> Option<UpstreamError> {
    if body_text.is_empty() {
        return None;
    }
    let data = jsval::parse(body_text)?;
    let msg = data
        .at("msg")
        .non_empty()
        .or_else(|| data.at("message").non_empty())
        .or_else(|| data.at("error").at("message").non_empty())
        .unwrap_or("");
    if data.at("code").as_i64() == Some(6004)
        || re!(r"超出频率限制|frequency limit|限额", "i").test(msg)
    {
        let mut resets_at_ms = None;
        if let Some(cap) =
            re!(r"(\d{4}-\d{2}-\d{2})\s+(\d{2}:\d{2}:\d{2})(?:\s*UTC\+?([0-9:]+))?", "i").exec(msg)
        {
            let dp = cap.s(1);
            let tp = cap.s(2);
            let tz = match cap.get(3) {
                Some(raw) if raw.contains(':') => {
                    if raw.starts_with('+') {
                        raw.to_string()
                    } else {
                        format!("+{raw}")
                    }
                }
                Some(raw) => format!("+{raw:0>2}:00"),
                None => "+08:00".to_string(),
            };
            resets_at_ms = date::parse(&format!("{dp}T{tp}{tz}"));
        }
        return Some(UpstreamError {
            status: 429,
            message: if msg.is_empty() {
                "CodeBuddy frequency limit (6004)".to_string()
            } else {
                msg.to_string()
            },
            resets_at_ms,
        });
    }
    None
}

/// `CodeBuddyExecutor.execute`
pub async fn execute(req: &mut ExecRequest) -> Result<ExecResponse, ExecError> {
    let mut result = base::execute(req).await?;
    let is_sse = result
        .response
        .header("content-type")
        .is_some_and(|ct| ct.contains("text/event-stream"));
    if result.response.ok() && is_sse {
        result.response.headers.remove(header::CONTENT_LENGTH);
        result.response.headers.remove(header::CONTENT_ENCODING);
        let body = std::mem::replace(&mut result.response.body, crate::http::once(bytes::Bytes::new()));
        result.response.body = normalize_codebuddy_stream(body);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neutralizes_agent_prompt_and_sets_reasoning_summary() {
        let req = ExecRequest {
            provider: "codebuddy-cn".into(),
            model: "demo".into(),
            body: json!({
                "stream": false,
                "reasoning_effort": "high",
                "messages": [
                    { "role": "system", "content": "You are Claude Code, Anthropic's official CLI." },
                    { "role": "user", "content": "hi" },
                ],
            }),
            ..Default::default()
        };
        let out = transform_request(&req);
        assert_eq!(out.at("stream"), &Value::Bool(true));
        assert_eq!(out.at("reasoning_summary"), "auto");
        assert_eq!(out.at("messages").nth(0).at("content"), NEUTRAL_PROMPT);
    }

    #[test]
    fn parses_codebuddy_6004_with_utc8_timestamp() {
        let e = parse_error(400, r#"{"code":6004,"msg":"超出频率限制，请在 2026-12-25 10:30:00 后重试"}"#).unwrap();
        assert_eq!(e.status, 429);
        assert_eq!(e.resets_at_ms, date::parse("2026-12-25T10:30:00+08:00"));
    }
}
