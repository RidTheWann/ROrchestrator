//! Media blocks a model cannot read become a short text
//! (`concerns/modality.js`). Runs before translation, on the client's format.

use jsval::{Js, Value, json};
use rorchestrator_providers::formats;

/// Capability a block needs, `None` for text and unknown blocks.
type Needs = fn(&Value) -> Option<&'static str>;

fn placeholder(cap: &str, current: bool) -> &'static str {
    match (cap, current) {
        ("vision", true) => "[image omitted: model has no vision support]",
        ("audioInput", true) => "[audio omitted: model has no audio support]",
        (_, true) => "[file omitted: model has no document support]",
        // A combo may use another model each turn, so earlier turns stay neutral.
        ("vision", false) => "[Previous image omitted from context.]",
        ("audioInput", false) => "[Previous audio omitted from context.]",
        (_, false) => "[Previous file omitted from context.]",
    }
}

fn openai_needs(b: &Value) -> Option<&'static str> {
    match b.at("type").text() {
        "image_url" | "image" => Some("vision"),
        "input_audio" | "audio_url" => Some("audioInput"),
        "file" => Some("pdf"),
        _ => None,
    }
}

fn claude_needs(b: &Value) -> Option<&'static str> {
    match b.at("type").text() {
        "image" => Some("vision"),
        "document" => Some("pdf"),
        _ => None,
    }
}

fn responses_needs(b: &Value) -> Option<&'static str> {
    match b.at("type").text() {
        "input_image" => Some("vision"),
        "input_file" => Some("pdf"),
        _ => None,
    }
}

fn gemini_needs(p: &Value) -> Option<&'static str> {
    let mime = jsval::or(p.at("inlineData").at("mimeType"), p.at("fileData").at("mimeType"));
    match mime.text() {
        m if m.starts_with("image/") => Some("vision"),
        m if m.starts_with("audio/") => Some("audioInput"),
        "application/pdf" => Some("pdf"),
        _ => None,
    }
}

fn lacks(caps: &Value, cap: &str) -> bool {
    caps.at(cap) == &Value::Bool(false)
}

/// Filters `turns[].key[]`, adding one text per kind of media removed.
fn strip_blocks(turns: Option<&mut Value>, key: &str, needs: Needs, caps: &Value, note: fn(&str) -> Value) {
    let Some(turns) = turns.and_then(Value::as_array_mut) else { return };
    let last = turns.len().wrapping_sub(1);
    for (i, turn) in turns.iter_mut().enumerate() {
        let Some(blocks) = turn.get_mut(key).and_then(Value::as_array_mut) else { continue };
        let mut removed: Vec<&str> = Vec::new();
        blocks.retain(|b| match needs(b).filter(|c| lacks(caps, c)) {
            Some(cap) => {
                if !removed.contains(&cap) {
                    removed.push(cap);
                }
                false
            }
            None => true,
        });
        blocks.extend(removed.iter().map(|cap| note(placeholder(cap, i == last))));
    }
}

/// Image lists some clients keep next to `content`.
fn strip_attachments(messages: Option<&mut Value>) {
    for m in messages.and_then(Value::as_array_mut).into_iter().flatten() {
        if m.at("images").is_array() {
            jsval::JsMut::del(m, "images");
        }
        for k in ["experimental_attachments", "attachments"] {
            if let Some(list) = m.get_mut(k).and_then(Value::as_array_mut) {
                list.retain(|a| {
                    !a.at("contentType").text().starts_with("image/")
                        && !a.at("url").text().starts_with("data:image/")
                });
            }
        }
    }
}

/// `stripUnsupportedModalities(body, sourceFormat, caps)`: true when the model
/// lacks one of the modalities, whether or not the body had any.
pub fn strip_unsupported_modalities(body: &mut Value, format: &str, caps: &Value) -> bool {
    if !body.truthy() || !["vision", "audioInput", "pdf"].iter().any(|c| lacks(caps, c)) {
        return false;
    }
    let text: fn(&str) -> Value = |t| json!({"type": "text", "text": t});
    match format {
        formats::CLAUDE => strip_blocks(body.get_mut("messages"), "content", claude_needs, caps, text),
        formats::OPENAI_RESPONSES | formats::OPENAI_RESPONSE | formats::CODEX => {
            strip_blocks(body.get_mut("input"), "content", responses_needs, caps, |t| {
                json!({"type": "input_text", "text": t})
            });
        }
        formats::GEMINI | formats::GEMINI_CLI | formats::VERTEX | formats::ANTIGRAVITY => {
            let contents = if format == formats::ANTIGRAVITY {
                body.get_mut("request").and_then(|r| r.get_mut("contents"))
            } else {
                body.get_mut("contents")
            };
            strip_blocks(contents, "parts", gemini_needs, caps, |t| json!({"text": t}));
        }
        _ => {
            if lacks(caps, "vision") {
                strip_attachments(body.get_mut("messages"));
            }
            strip_blocks(body.get_mut("messages"), "content", openai_needs, caps, text);
        }
    }
    true
}
