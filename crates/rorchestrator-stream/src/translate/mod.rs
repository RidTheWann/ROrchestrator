//! Response translation: upstream chunk -> OpenAI chunk -> client chunk
//! (`translateResponse`, `initState` in `translator/index.js`).

mod claude_to_openai;
mod commandcode_to_openai;
mod gemini_to_openai;
mod ollama_to_openai;
mod openai_to_antigravity;
mod openai_to_claude;
mod openai_to_responses;
mod responses_to_openai;
mod restore;

pub use claude_to_openai::{Call as ClaudeCall, claude_to_openai};
pub use commandcode_to_openai::{Meta as CommandCodeMeta, commandcode_to_openai};
pub use gemini_to_openai::gemini_to_openai;
pub use ollama_to_openai::{Meta as OllamaMeta, ollama_body_to_openai, ollama_to_openai};
pub use openai_to_antigravity::openai_to_antigravity;
pub use openai_to_claude::{Tool as ClaudeTool, openai_to_claude};
pub use openai_to_responses::{openai_to_responses, responses_tool_calls};
pub use responses_to_openai::responses_to_openai;
pub use restore::restore_tool_names;

use crate::sse::{SeenIds, ensure_stream_tool_call_ids};
use jsval::{Js, JsMut, Obj, Value};
use rorchestrator_providers::formats::*;
use rorchestrator_translator::concerns::chunk::build_chunk;
use rorchestrator_translator::tool_names::ToolNames;
use std::collections::{BTreeMap, HashMap, HashSet};

/// Per-stream state, shared by the two hops of a pivot.
#[derive(Default)]
pub struct State {
    pub names: ToolNames,
    /// Upstream format; decides whether `response.completed` may wait for usage.
    pub target_format: String,
    /// `None` is JS `undefined`: the chunk then has no `model` key.
    pub model: Option<Value>,
    pub message_id: Value,
    /// Usage in the shape of whichever translator wrote it last.
    pub usage: Value,
    pub finish_reason: Value,
    pub finish_reason_sent: bool,
    pub stream_tool_call_ids: SeenIds,

    /// Next OpenAI tool index (Claude, Gemini and Responses upstreams).
    pub tool_call_index: u64,
    pub claude_calls: HashMap<String, claude_to_openai::Call>,
    pub server_tool_block: Option<Value>,
    pub gemini_tool_calls: u64,
    pub ollama: Option<ollama_to_openai::Meta>,
    pub had_tool_calls: bool,
    pub commandcode: Option<CommandCodeMeta>,

    // Responses upstream.
    pub started: bool,
    pub chat_id: Value,
    pub created: Value,
    pub current_tool_call_id: Value,
    pub resp_tool_index: HashMap<String, u64>,
    pub resp_args_emitted: HashSet<u64>,

    pub claude: openai_to_claude::Blocks,
    pub antigravity: openai_to_antigravity::Answer,

    // Responses client. Objects are keyed by output index, as in JS.
    pub seq: u64,
    pub response_id: Value,
    pub msg_text: Obj,
    pub msg_added: Obj,
    pub msg_done: Obj,
    pub reasoning_id: String,
    pub reasoning_index: Value,
    pub reasoning_buf: String,
    pub reasoning_done: bool,
    pub in_thinking: bool,
    pub func_args: Obj,
    pub func_names: Obj,
    pub func_call_ids: Obj,
    pub func_added: Obj,
    pub func_done: Obj,
    pub output_items: BTreeMap<i64, Value>,
    pub responses_usage: Value,
    pub completion_pending: bool,
    pub completed_sent: bool,
}

/// `initState(sourceFormat)`; `source` is the client's format.
pub fn init_state(source: &str) -> State {
    let mut st = State { model: Some(Value::Null), ..State::default() };
    if source == OPENAI_RESPONSES {
        st.response_id = format!("resp_{}", jsval::env::now_ms()).into();
        st.created = jsval::env::now_secs().into();
        st.reasoning_index = (-1).into();
    }
    st
}

/// `translateResponse(targetFormat, sourceFormat, chunk, state)`; `target` is
/// the upstream's format. `chunk` is `null` at the end of the stream.
pub fn translate_response(target: &str, source: &str, mut chunk: Value, st: &mut State) -> Vec<Value> {
    if source == target {
        if chunk.truthy() {
            ensure_stream_tool_call_ids(&mut chunk, &mut st.stream_tool_call_ids);
        }
        restore_tool_names(&mut chunk, &st.names.names);
        return vec![chunk];
    }
    let mut results = match target {
        CLAUDE => claude_to_openai(&chunk, st),
        GEMINI | GEMINI_CLI | ANTIGRAVITY | VERTEX => gemini_to_openai(&chunk, st),
        OLLAMA => ollama_to_openai(&chunk, st).into_iter().collect(),
        OPENAI_RESPONSES => responses_to_openai(&chunk, st).into_iter().collect(),
        // The executor already made OpenAI chunks of the events.
        COMMANDCODE => commandcode_to_openai(&chunk, st).ok().flatten().into_iter().collect(),
        _ => vec![chunk],
    };
    results = match source {
        CLAUDE => results.iter().flat_map(|c| openai_to_claude(c, st)).collect(),
        OPENAI_RESPONSES => results.iter().flat_map(|c| openai_to_responses(c, st)).collect(),
        ANTIGRAVITY => results.iter().filter_map(|c| openai_to_antigravity(c, st)).collect(),
        _ => results,
    };
    for r in &mut results {
        restore_tool_names(r, &st.names.names);
    }
    results
}

/// `buildChunk`, without the `model` key when JS has `undefined` there.
fn chunk(id: &Value, created: &Value, model: Option<&Value>, delta: Value, finish: Option<&str>) -> Value {
    let mut c = build_chunk(id, created, model.unwrap_or(&Value::Null), delta, finish);
    if model.is_none() {
        c.del("model");
    }
    c
}

/// Property name of `obj[index]`, for a missing index `obj[0]`.
fn key(index: &Value) -> String {
    if index.is_null() { "0".into() } else { jsval::js_string(index) }
}

/// Keys in `for...in` order: array indices ascending, then the rest as inserted.
pub(crate) fn js_keys(m: &Obj) -> Vec<String> {
    let index = |k: &str| k.parse::<u32>().ok().filter(|n| n.to_string() == k && *n != u32::MAX);
    let mut keys: Vec<String> = m.keys().cloned().collect();
    keys.sort_by_key(|k| index(k).map_or((1, 0), |n| (0, n)));
    keys
}
