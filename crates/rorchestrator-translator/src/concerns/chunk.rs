//! OpenAI stream chunks (`concerns/chunk.js`).

use jsval::{Value, json};

/// `buildChunk({ id, created, model }, delta, finishReason)`
pub fn build_chunk(id: &Value, created: &Value, model: &Value, delta: Value, finish: Option<&str>) -> Value {
    json!({
        "id": id,
        "object": "chat.completion.chunk",
        "created": created,
        "model": model,
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
    })
}
