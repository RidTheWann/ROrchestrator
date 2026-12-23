//! Request translation between wire formats (`open-sse/translator`).

pub mod claude_signature;
pub mod codex_schema;
pub mod concerns;
pub mod default_signatures;
pub mod kiro;
pub mod reasoning_inject;
pub mod session;
pub mod thinking_store;
pub mod tool_dedupe;
pub mod tool_names;
pub mod formats;
pub mod request;
pub mod throw;
pub mod translate;
