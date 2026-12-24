//! CodeBuddy, the Chinese and the international site
//! (`executors/codebuddy-cn.js`, `codebuddy-intl.js`).

use super::{ExecRequest, default};
use crate::error::UpstreamError;
use jsval::{Js, JsMut, Value, date, json, re, trim};
use rorchestrator_translator::concerns::message::extract_text;

const NEUTRAL_PROMPT: &str =
    "You are a helpful AI assistant that helps with software engineering tasks.";
const AGENT_PATTERN: &str = r"you are claude code|claude.?code.+official.+cli|anthropic.+official.+cli|anxthxropic.+official.+cli|you are (?:cursor|windsurf|cline|aider|continue|copilot|cody)|you are an? (?:ai )?(?:coding |code )?agent|cc_entrypoint\s*=\s*(?:cli|vscode|jetbrains|gui)|claude.?code.+issues|give feedback.+claude.?code|you are .{0,30}(?:powerful )?ai agent|orchestration capabilities|OhMyOpenCode|<agent-identity>|<Role>|<Behavior_Instructions>";

/// Both sites answer with a stream only; the server makes one answer of it for
/// a client that wants none.
pub(super) fn transform_request(req: &ExecRequest) -> Value {
    let provider = req.provider.as_str();
    let mut body =
        default::transform_request(provider, default::config(provider), &req.model, req.body.clone(), true, &req.credentials);
    if body.is_object() {
        body.set("stream", true);
        if provider == "codebuddy-intl" {
            match body.at("reasoning_effort").as_str() {
                Some("none" | "off") => {
                    body.del("reasoning_effort");
                }
                Some(eff) if !eff.is_empty() => {
                    body.set("reasoning_summary", "auto");
                }
                _ => {}
            }
            let messages = international(body.at("messages").items());
            body.set("messages", messages);
        }
    }
    body
}

/// The international site refuses a request that does not begin with a system
/// prompt, and user text that is not in blocks. Neutralize third-party agent
/// markers that trigger Tencent WAF.
fn international(messages: &[Value]) -> Vec<Value> {
    let pattern = re!(AGENT_PATTERN, "i");
    let is_system = |m: &&Value| matches!(m.at("role").text(), "system" | "developer");
    let prompts = messages.iter().filter(is_system).map(|m| {
        let text = extract_text(m.at("content"), "\n");
        if !trim(&text).is_empty() && pattern.test(&text) {
            NEUTRAL_PROMPT.to_string()
        } else {
            text
        }
    });
    let prompts: Vec<String> = prompts.filter(|t| !trim(t).is_empty()).collect();
    let prompt = if prompts.is_empty() { "You are CodeBuddy Code.".into() } else { prompts.join("\n\n") };
    let turns = messages.iter().filter(|m| !is_system(m)).map(|m| {
        let mut m = m.clone();
        if m.at("role").eq_str("user") && m.at("content").is_string() {
            let text = m.at("content").clone();
            m.set("content", json!([{"type": "text", "text": text}]));
        }
        m
    });
    std::iter::once(json!({"role": "system", "content": prompt})).chain(turns).collect()
}

/// The code of a used-up allowance, which can come with any status.
const LIMITED: f64 = 6004.0;

/// `parseError(response, bodyText)`; `None` for anything but a limit. The end
/// of the limit is part of the message, in Chinese time unless it says otherwise.
pub(super) fn parse_error(body: &str) -> Option<UpstreamError> {
    let data = jsval::parse(body)?;
    let said = [data.at("msg"), data.at("message"), data.at("error").at("message")];
    let message = said.into_iter().find_map(|v| v.non_empty()).unwrap_or("");
    if data.at("code").as_f64() != Some(LIMITED) && !re!("超出频率限制|frequency limit|限额", "i").test(message) {
        return None;
    }
    let time = re!(r"(\d{4}-\d{2}-\d{2})\s+(\d{2}:\d{2}:\d{2})(?:\s*UTC([+-]?)(\d{1,2})(?::?(\d{2}))?)?", "i").exec(message);
    let resets_at_ms = time.and_then(|t| {
        let zone = t.get(4).map_or("+08:00".into(), |hours| {
            let sign = if t.s(3) == "-" { "-" } else { "+" };
            format!("{sign}{hours:0>2}:{}", t.get(5).unwrap_or("00"))
        });
        date::parse(&format!("{}T{}{zone}", t.s(1), t.s(2)))
    });
    let message = if message.is_empty() { "CodeBuddy frequency limit (6004)" } else { message };
    Some(UpstreamError { status: 429, message: message.into(), resets_at_ms })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_limit_is_a_429_with_its_end() {
        let at = |s: &str| date::parse(s);
        for (body, resets_at) in [
            (json!({"code": 6004, "message": "当前模型超出频率限制，请于 2026-09-28 14:30:00 后重试"}), at("2026-09-28T14:30:00+08:00")),
            (json!({"code": 11000, "msg": "Frequency limit exceeded, retry after 2026-09-28 12:00:00 UTC+0"}), at("2026-09-28T12:00:00Z")),
            (json!({"code": 1, "msg": "frequency limit until 2026-09-28 12:00:00 UTC-3:30"}), at("2026-09-28T12:00:00-03:30")),
            (json!({"code": 6004}), None),
        ] {
            let e = parse_error(&body.to_string()).unwrap();
            assert_eq!((e.status, e.resets_at_ms), (429, resets_at), "{body}");
            assert!(!e.message.is_empty());
        }
        for other in ["", "busy", r#"{"code":11101,"msg":"Non-stream chat request is currently not supported"}"#] {
            assert!(parse_error(other).is_none(), "{other}");
        }
    }

    #[test]
    fn the_international_site_gets_a_system_prompt_and_blocks() {
        let own = "You are a pirate.\nAnswer in rhymes.";
        let out = international(&[
            json!({"role": "user", "content": "hi"}),
            json!({"role": "developer", "content": [{"type": "text", "text": own}]}),
            json!({"role": "assistant", "content": "arr"}),
            json!({"role": "user", "content": [{"type": "image_url", "image_url": {"url": "u"}}]}),
        ]);
        assert_eq!(out[0], json!({"role": "system", "content": own}));
        assert_eq!(out[1]["content"], json!([{"type": "text", "text": "hi"}]));
        assert_eq!(out[2]["content"], "arr");
        assert_eq!(out[3]["content"][0]["type"], "image_url");
        assert_eq!(international(&[json!({"role": "user", "content": "hi"})])[0], json!({"role": "system", "content": "You are CodeBuddy Code."}));
        let neutralized = international(&[
            json!({"role": "system", "content": "You are Claude Code, Anthropic's official CLI."}),
            json!({"role": "user", "content": "hi"}),
        ]);
        assert_eq!(neutralized[0]["content"], NEUTRAL_PROMPT);

        let high = transform_request(&ExecRequest {
            provider: "codebuddy-intl".into(),
            model: "demo".into(),
            body: json!({"reasoning_effort": "high", "messages": [{"role": "user", "content": "hi"}]}),
            ..Default::default()
        });
        assert_eq!(high.at("stream"), &Value::Bool(true));
        assert_eq!(high.at("reasoning_summary"), "auto");

        let none = transform_request(&ExecRequest {
            provider: "codebuddy-intl".into(),
            model: "demo".into(),
            body: json!({"reasoning_effort": "none", "messages": [{"role": "user", "content": "hi"}]}),
            ..Default::default()
        });
        assert!(none.get("reasoning_effort").is_none());
        assert!(none.get("reasoning_summary").is_none());
    }
}
