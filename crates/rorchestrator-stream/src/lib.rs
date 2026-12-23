//! Everything between the upstream response bytes and the client response
//! bytes: SSE transform, response translators, usage, SSE-to-JSON.

pub mod detail;
pub mod error;
pub mod failover;
pub mod json;
pub mod ollama;
pub mod sse;
pub mod transform;
pub mod translate;
pub mod usage;

pub use error::error_body;
pub use failover::{Peek, is_no_retry_finish};
pub use json::{JsonReply, chat_sse_to_json, forced_sse_to_json, non_streaming};
pub use sse::{abort_bytes, format_sse};
pub use transform::{SseTransform, StreamOptions, Summary};
pub use translate::{State, init_state, translate_response};
