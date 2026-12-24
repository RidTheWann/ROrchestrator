//! Compatibility wrapper delegating to `crate::claude_cloaking`.

pub use crate::claude_cloaking::is_official_anthropic_base;
use crate::claude_cloaking::ClaudeBetaOptions;
use serde_json::{Value, json};

/// `selectClaudeBeta` for API-key requests to Claude-format nodes.
pub fn select_claude_beta(model: &str, body: &Value, client_beta: &str) -> String {
    let empty = json!({});
    crate::claude_cloaking::select_claude_beta(
        model,
        body,
        ClaudeBetaOptions {
            oauth: false,
            client_beta,
            raw_headers: &empty,
            first_party: false,
        },
    )
}
