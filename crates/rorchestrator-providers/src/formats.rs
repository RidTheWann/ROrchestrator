//! Wire format identifiers (`translator/formats.js`).

pub const OPENAI: &str = "openai";
pub const OPENAI_RESPONSES: &str = "openai-responses";
pub const OPENAI_RESPONSE: &str = "openai-response";
pub const CLAUDE: &str = "claude";
pub const GEMINI: &str = "gemini";
pub const GEMINI_CLI: &str = "gemini-cli";
pub const VERTEX: &str = "vertex";
pub const CODEX: &str = "codex";
pub const ANTIGRAVITY: &str = "antigravity";
pub const KIRO: &str = "kiro";
pub const CURSOR: &str = "cursor";
pub const OLLAMA: &str = "ollama";
pub const COMMANDCODE: &str = "commandcode";

/// Source format from the request path; `None` falls back to the body shape.
pub fn detect_by_endpoint(pathname: &str, body: &serde_json::Value) -> Option<&'static str> {
    if pathname.contains("/v1/responses") {
        return Some(OPENAI_RESPONSES);
    }
    if pathname.contains("/v1/messages") {
        return Some(CLAUDE);
    }
    // Cursor CLI sends a Responses body through the chat endpoint.
    if pathname.contains("/v1/chat/completions") && body["input"].is_array() {
        return Some(OPENAI);
    }
    None
}
