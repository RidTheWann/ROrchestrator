//! `open-sse/utils/cursorProtobuf.js`: the protobuf messages of Cursor's two
//! services, ChatService (one framed request, all frames back) and
//! AgentService (frames both ways while the turn runs).

use jsval::{Js, JsMut, js_string, num, or, stringify};
use serde_json::{Value, json};

const USER: u64 = 1;
const ASSISTANT: u64 = 2;
const MODE_CHAT: u64 = 1;
const MODE_AGENT: u64 = 2;
/// `ClientSideToolV2.MCP`
const TOOL_MCP: u64 = 19;

// ---- Writing ----

fn varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

/// `encodeField(field, VARINT, value)`
pub fn int(field: u32, value: u64) -> Vec<u8> {
    let mut out = Vec::new();
    varint(&mut out, u64::from(field) << 3);
    varint(&mut out, value);
    out
}

/// `encodeField(field, LEN, value)`: a string or a nested message.
pub fn bytes(field: u32, value: impl AsRef<[u8]>) -> Vec<u8> {
    let value = value.as_ref();
    let mut out = Vec::with_capacity(value.len() + 6);
    varint(&mut out, u64::from(field) << 3 | 2);
    varint(&mut out, value.len() as u64);
    out.extend_from_slice(value);
    out
}

fn double(field: u32, value: f64) -> Vec<u8> {
    let mut out = Vec::new();
    varint(&mut out, u64::from(field) << 3 | 1);
    out.extend_from_slice(&value.to_le_bytes());
    out
}

/// `wrapConnectRPCFrame(payload)`; Cursor takes no compressed requests.
pub fn frame(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 5);
    out.push(0);
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    out
}

// ---- Reading ----

fn read_varint(data: &[u8], pos: &mut usize) -> u64 {
    let (mut value, mut shift) = (0, 0);
    while let Some(&b) = data.get(*pos) {
        *pos += 1;
        if shift < 64 {
            value |= u64::from(b & 0x7f) << shift;
        }
        shift += 7;
        if b & 0x80 == 0 {
            break;
        }
    }
    value
}

fn take<'a>(data: &'a [u8], pos: &mut usize, len: u64) -> &'a [u8] {
    let rest = &data[*pos..];
    let taken = &rest[..rest.len().min(usize::try_from(len).unwrap_or(usize::MAX))];
    *pos += taken.len();
    taken
}

enum Field<'a> {
    Int(u64),
    Bytes(&'a [u8]),
}

/// `decodeMessage(data)`: the fields in wire order. What is cut off or of an
/// unknown type is read as far as it goes.
pub struct Message<'a>(Vec<(u32, Field<'a>)>);

impl<'a> Message<'a> {
    pub fn read(data: &'a [u8]) -> Self {
        let mut fields = Vec::new();
        let mut pos = 0;
        while pos < data.len() {
            let tag = read_varint(data, &mut pos);
            let field = match tag & 7 {
                0 => Field::Int(read_varint(data, &mut pos)),
                1 => Field::Bytes(take(data, &mut pos, 8)),
                2 => {
                    let len = read_varint(data, &mut pos);
                    Field::Bytes(take(data, &mut pos, len))
                }
                5 => Field::Bytes(take(data, &mut pos, 4)),
                _ => Field::Bytes(&[]),
            };
            fields.push(((tag as u32) >> 3, field));
        }
        Message(fields)
    }

    fn first(&self, field: u32) -> Option<&Field<'a>> {
        self.0.iter().find(|(f, _)| *f == field).map(|(_, v)| v)
    }

    pub fn has(&self, field: u32) -> bool {
        self.first(field).is_some()
    }

    pub fn int(&self, field: u32) -> u64 {
        match self.first(field) {
            Some(Field::Int(n)) => *n,
            _ => 0,
        }
    }

    pub fn bytes(&self, field: u32) -> &'a [u8] {
        match self.first(field) {
            Some(Field::Bytes(b)) => b,
            _ => &[],
        }
    }

    pub fn text(&self, field: u32) -> String {
        String::from_utf8_lossy(self.bytes(field)).into_owned()
    }

    pub fn message(&self, field: u32) -> Message<'a> {
        Message::read(self.bytes(field))
    }

    /// Every nested message of a repeated field.
    pub fn all(&self, field: u32) -> impl Iterator<Item = Message<'a>> {
        self.0.iter().filter_map(move |(f, v)| match v {
            Field::Bytes(b) if *f == field => Some(Message::read(b)),
            _ => None,
        })
    }

    pub fn fields(&self) -> impl Iterator<Item = u32> {
        self.0.iter().map(|(f, _)| *f)
    }
}

/// `new TextDecoder().decode(value)`
fn decoded(message: &Message, field: u32) -> String {
    let text = message.text(field);
    text.strip_prefix('\u{FEFF}').map_or(text.clone(), str::to_string)
}

// ---- ChatService ----

/// What the client says about its machine.
pub struct Host {
    pub platform: String,
    pub arch: String,
    pub version: String,
    pub cwd: String,
}

impl Host {
    pub fn here() -> Self {
        Host {
            platform: rorchestrator_providers::shared::platform().into(),
            arch: rorchestrator_providers::shared::arch().into(),
            // The runtime the client is built on.
            version: "v22.22.0".into(),
            cwd: rorchestrator_translator::request::openai_to_commandcode::working_dir(),
        }
    }
}

/// `formatToolName(name)`: "x" is "mcp_custom_x", "mcp__server__x" is "mcp_server_x".
fn format_tool_name(name: &str) -> String {
    let base = if name.is_empty() { "tool" } else { name };
    let either = |s: &str, other: &str| if s.is_empty() { other.to_string() } else { s.to_string() };
    if let Some(rest) = base.strip_prefix("mcp__") {
        return match rest.split_once("__") {
            Some((server, tool)) => format!("mcp_{}_{}", either(server, "custom"), either(tool, "tool")),
            None => format!("mcp_custom_{}", either(rest, "tool")),
        };
    }
    if base.starts_with("mcp_") { base.into() } else { format!("mcp_custom_{base}") }
}

/// `parseToolName(formattedName)`: server and tool.
fn parse_tool_name(formatted: &str) -> (&str, &str) {
    let tail = formatted.strip_prefix("mcp_").unwrap_or(formatted);
    let (server, tool) = tail.split_once('_').unwrap_or(("custom", tail));
    (if server.is_empty() { "custom" } else { server }, if tool.is_empty() { "tool" } else { tool })
}

/// `encodeToolResult(toolResult)`
fn tool_result(result: &Value) -> Vec<u8> {
    let name = format_tool_name(or(result.at("tool_name"), result.at("name")).text());
    let (server, tool) = parse_tool_name(&name);
    let raw_args = match result.at("raw_args") {
        args if args.truthy() => args.text(),
        _ => "{}",
    };
    let content = or(result.at("result_content"), result.at("result")).text();
    let id = result.at("tool_call_id").text();
    let (id, model_call) = id.split_once("\nmc_").unwrap_or((id, ""));
    let index = or(result.at("tool_index"), result.at("index")).as_f64().unwrap_or(1.0);
    let index = if index >= 1.0 { index as u64 } else { 1 };
    let model_call = |field| if model_call.is_empty() { Vec::new() } else { bytes(field, model_call) };

    let answer = [
        int(1, TOOL_MCP),
        bytes(28, [bytes(1, tool), bytes(2, content)].concat()),
        bytes(35, id),
        model_call(48),
        int(49, index),
    ]
    .concat();
    let params = bytes(1, [bytes(1, tool), bytes(3, raw_args), bytes(4, server)].concat());
    let call = [
        int(1, TOOL_MCP),
        bytes(27, params),
        bytes(3, id),
        bytes(9, &name),
        bytes(10, raw_args),
        int(48, index),
        model_call(49),
    ]
    .concat();
    [
        bytes(1, id),
        bytes(2, &name),
        int(3, index),
        model_call(12),
        bytes(5, raw_args),
        bytes(8, answer),
        bytes(11, call),
    ]
    .concat()
}

/// `encodeMcpTool(tool)`
fn chat_tool(tool: &Value) -> Vec<u8> {
    let f = tool.at("function");
    let name = or(f.at("name"), tool.at("name")).text();
    let description = or(f.at("description"), tool.at("description")).text();
    let schema = or(f.at("parameters"), tool.at("input_schema"));
    let given = |field, text: &str| if text.is_empty() { Vec::new() } else { bytes(field, text) };
    let empty = schema.as_object().is_none_or(|s| s.is_empty());
    let schema = if empty { Vec::new() } else { bytes(3, stringify(schema)) };
    [given(1, name), given(2, description), schema, bytes(4, "custom")].concat()
}

/// An assistant message with both calls and results is split in two: Cursor
/// cannot read both in one.
fn split_mixed(messages: &[Value]) -> Vec<Value> {
    let results = |m: &Value| -> Vec<Value> { m.at("tool_results").items().to_vec() };
    let ids = |m: &Value| -> std::collections::BTreeSet<String> {
        results(m).iter().filter_map(|r| r.at("tool_call_id").as_str().map(str::to_string)).collect()
    };
    let mut out = Vec::new();
    for (i, message) in messages.iter().enumerate() {
        let assistant = message.at("role").eq_str("assistant");
        let calls = !message.at("tool_calls").items().is_empty();
        if !assistant || !calls || results(message).is_empty() {
            out.push(message.clone());
            continue;
        }
        let mut call = message.clone();
        call.set("tool_results", json!([]));
        out.push(call);
        let next = messages.get(i + 1).unwrap_or(&Value::Null);
        let repeated = next.at("role").eq_str("assistant") && !ids(message).is_empty() && ids(message) == ids(next);
        if !repeated {
            out.push(json!({"role": "assistant", "content": "", "tool_results": results(message)}));
        }
    }
    out
}

/// `generateCursorBody(messages, model, tools, reasoningEffort, forceAgentMode)`
pub fn chat_body(messages: &[Value], model: &str, tools: &[Value], effort: &Value, force_agent: bool, host: &Host) -> Vec<u8> {
    let has_tools = !tools.is_empty();
    let agentic = has_tools || force_agent;
    let mode = |agent| if agent { MODE_AGENT } else { MODE_CHAT };
    let supported = |field, yes| if yes { bytes(field, [1]) } else { Vec::new() };
    let messages = split_mixed(messages);
    let mut out = Vec::new();
    let mut ids = Vec::new();
    for (i, message) in messages.iter().enumerate() {
        let role = if message.at("role").eq_str("user") { USER } else { ASSISTANT };
        let id = jsval::env::uuid();
        ids.extend(bytes(30, [bytes(1, &id), int(3, role)].concat()));
        let results = message.at("tool_results").items().iter();
        let encoded = [
            bytes(1, message.at("content").text()),
            int(2, role),
            bytes(13, &id),
            results.flat_map(|r| bytes(18, tool_result(r))).collect(),
            int(29, has_tools.into()),
            int(47, mode(has_tools)),
            supported(51, i + 1 == messages.len() && has_tools),
        ]
        .concat();
        out.extend(bytes(1, encoded));
    }
    let setting = [
        bytes(1, "cursor\\aisettings"),
        bytes(3, []),
        bytes(6, [bytes(1, []), bytes(2, [])].concat()),
        int(8, 1),
        int(9, 1),
    ]
    .concat();
    let conversation = jsval::env::uuid();
    let metadata = [
        bytes(1, &host.platform),
        bytes(2, &host.arch),
        bytes(3, &host.version),
        bytes(4, &host.cwd),
        bytes(5, jsval::date::now_iso()),
    ]
    .concat();
    let thinking = match effort.text() {
        "medium" => 1,
        "high" => 2,
        _ => 0,
    };
    for part in [
        int(2, 1),
        bytes(3, []),
        int(4, 1),
        bytes(5, [bytes(1, model), bytes(4, [])].concat()),
        bytes(8, []),
        int(13, 1),
        bytes(15, setting),
        int(19, 1),
        bytes(23, conversation),
        bytes(26, metadata),
        int(27, agentic.into()),
        supported(29, agentic),
        ids,
        tools.iter().flat_map(|t| bytes(34, chat_tool(t))).collect(),
        int(35, 0),
        int(38, 0),
        int(46, mode(agentic)),
        bytes(47, []),
        int(48, (!agentic).into()),
        int(49, thinking),
        int(51, 0),
        int(53, 1),
        bytes(54, if agentic { "Agent" } else { "Ask" }),
    ] {
        out.extend(part);
    }
    frame(&bytes(1, out))
}

/// One piece of a ChatService answer.
#[derive(Debug, Default, PartialEq)]
pub struct Piece {
    pub text: String,
    pub thinking: String,
    pub call: Option<Call>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    pub id: String,
    pub name: String,
    pub arguments: String,
    pub is_last: bool,
}

/// `extractTextFromResponse(payload)`
pub fn read_piece(payload: &[u8]) -> Piece {
    let fields = Message::read(payload);
    if fields.has(1)
        && let Some(call) = read_call(&fields.message(1))
    {
        return Piece { call: Some(call), ..Piece::default() };
    }
    let answer = fields.message(2);
    Piece { text: decoded(&answer, 1), thinking: decoded(&answer.message(25), 1), call: None }
}

/// `extractToolCall(toolCallData)`
fn read_call(call: &Message) -> Option<Call> {
    // The id is followed by a second line about the model call.
    let id = decoded(call, 3).split('\n').next().unwrap_or("").to_string();
    let mut name = decoded(call, 9);
    let is_last = match call.first(11) {
        Some(Field::Int(n)) => *n != 0,
        other => other.is_some(),
    };
    let tool = call.message(27).message(1);
    if tool.has(1) {
        name = decoded(&tool, 1);
    }
    let own = decoded(&tool, 3);
    let args = if own.is_empty() { decoded(call, 10) } else { own };
    let arguments = if args.is_empty() { "{}".into() } else { args };
    (!id.is_empty() && !name.is_empty()).then_some(Call { id, name, arguments, is_last })
}

// ---- AgentService ----

/// `encodeAgentValue(value)`: a `google.protobuf.Value`.
pub fn agent_value(value: &Value) -> Vec<u8> {
    match value {
        Value::Null => int(1, 0),
        Value::Bool(b) => int(4, (*b).into()),
        Value::Number(n) => double(2, n.as_f64().unwrap_or(f64::NAN)),
        Value::String(s) => bytes(3, s),
        Value::Array(items) => bytes(6, items.iter().flat_map(|v| bytes(1, agent_value(v))).collect::<Vec<_>>()),
        Value::Object(fields) => {
            let entry = |(k, v): (&String, &Value)| bytes(1, [bytes(1, k), bytes(2, agent_value(v))].concat());
            bytes(5, fields.iter().flat_map(entry).collect::<Vec<_>>())
        }
    }
}

/// `decodeAgentValue(bytes)`
pub fn read_agent_value(data: &[u8]) -> Value {
    let fields = Message::read(data);
    if fields.has(1) {
        Value::Null
    } else if fields.has(4) {
        (fields.int(4) != 0).into()
    } else if fields.has(2) {
        fields.bytes(2).try_into().map_or(Value::Null, |b| num(f64::from_le_bytes(b)))
    } else if fields.has(3) {
        fields.text(3).into()
    } else if fields.has(5) {
        read_entries(&fields.message(5), 1)
    } else if fields.has(6) {
        let list = fields.message(6);
        list.0.iter().filter(|(f, _)| *f == 1).map(|(_, v)| match v {
            Field::Bytes(b) => read_agent_value(b),
            Field::Int(_) => Value::Null,
        }).collect()
    } else {
        Value::Null
    }
}

/// The entries of a `map<string, Value>`.
fn read_entries(message: &Message, field: u32) -> Value {
    let mut out = json!({});
    for entry in message.all(field) {
        let key = entry.text(1);
        if !key.is_empty() {
            out.set(&key, read_agent_value(entry.bytes(2)));
        }
    }
    out
}

/// `encodeMcpTools(tools)`
pub fn agent_tools(tools: &[Value]) -> Vec<u8> {
    let encode = |tool: &Value| {
        let f = or(tool.at("function"), tool);
        let name = or(f.at("name"), tool.at("name")).text();
        let description = or(f.at("description"), tool.at("description")).text();
        let empty = json!({});
        let schemas = [f.at("parameters"), tool.at("parameters"), tool.at("inputSchema"), tool.at("input_schema")];
        let schema = schemas.into_iter().find(|s| s.truthy()).unwrap_or(&empty);
        bytes(1, [
            bytes(1, name),
            bytes(2, description),
            bytes(3, agent_value(schema)),
            bytes(4, "rorchestrator"),
            bytes(5, name),
        ].concat())
    };
    tools.iter().flat_map(encode).collect()
}

/// `decodeMcpArgs(bytes)`
#[derive(Debug, PartialEq)]
pub struct McpCall {
    pub name: String,
    pub tool_call_id: String,
    pub tool_name: String,
    pub args: Value,
}

pub fn read_mcp_call(data: &[u8]) -> McpCall {
    let message = Message::read(data);
    McpCall {
        name: message.text(1),
        tool_call_id: message.text(3),
        tool_name: message.text(5),
        args: read_entries(&message, 2),
    }
}

/// `textFromContent(content)`
fn text_of(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => {
            let texts = parts.iter().filter(|p| p.at("type").eq_str("text")).filter_map(|p| p.at("text").as_str());
            texts.collect::<Vec<_>>().join("\n")
        }
        _ => String::new(),
    }
}

/// `encodeHistoryMessage(message)`; tool calls and results go along as text.
fn history_message(message: &Value) -> Option<Vec<u8>> {
    let mut lines = vec![text_of(message.at("content"))];
    let assistant = message.at("role").eq_str("assistant");
    let said = |v: &Value, other: &str| if v.truthy() { js_string(v) } else { other.to_string() };
    if assistant {
        for call in message.at("tool_calls").items() {
            let f = call.at("function");
            lines.push(format!(
                "[tool_call id={} name={} args={}]",
                said(call.at("id"), ""),
                said(f.at("name"), "tool"),
                said(f.at("arguments"), "{}")
            ));
        }
    }
    if message.at("role").eq_str("tool") {
        lines.push(format!("[tool_result id={}]", said(message.at("tool_call_id"), "")));
    }
    lines.retain(|l| !l.is_empty());
    let text = lines.join("\n");
    (!text.is_empty()).then(|| bytes(if assistant { 2 } else { 1 }, bytes(1, bytes(1, bytes(1, text)))))
}

/// `buildAgentRunFrame(messages, model, tools, reasoningEffort)`
pub fn run_frame(messages: &[Value], model: &str, tools: &[Value], effort: &Value) -> Vec<u8> {
    let is = |m: &Value, role: &str| m.at("role").eq_str(role);
    // A system prompt field of its own makes the service answer with nothing.
    let system = messages.iter().filter(|m| is(m, "system")).map(|m| text_of(m.at("content")));
    let system = system.filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\n\n");
    let chat: Vec<&Value> = messages.iter().filter(|m| !is(m, "system")).collect();
    let current = chat.iter().rposition(|m| is(m, "user")).unwrap_or(chat.len().saturating_sub(1));
    let history: Vec<u8> =
        chat[..current].iter().filter_map(|m| history_message(m)).flat_map(|m| bytes(1, m)).collect();
    let mut text = chat.get(current).map(|m| text_of(m.at("content"))).unwrap_or_default();
    if text.is_empty() {
        text = "Continue.".into();
    }
    if !system.is_empty() {
        text = format!("{system}\n\n{text}");
    }

    // Without the last two the service may answer with nothing.
    let user = [bytes(1, text), bytes(2, jsval::env::uuid()), bytes(3, []), int(4, 1)].concat();
    let history = if history.is_empty() { history } else { bytes(7, history) };
    let action = bytes(1, [bytes(1, user), history].concat());

    let effort = if effort.truthy() { js_string(effort).to_lowercase() } else { String::new() };
    let effort = match effort.as_str() {
        "ultra" => "max",
        "minimal" => "low",
        other => other,
    };
    let parameter = if matches!(effort, "" | "none") {
        Vec::new()
    } else {
        let name = if model.to_lowercase().contains("gpt-") { "reasoning" } else { "effort" };
        bytes(3, [bytes(1, name), bytes(2, effort)].concat())
    };
    let tools = agent_tools(tools);
    let run = [
        bytes(1, []),
        bytes(2, action),
        // Thinking variants need the details besides the requested model.
        bytes(3, [bytes(1, model), bytes(3, model), bytes(4, model)].concat()),
        if tools.is_empty() { tools } else { bytes(4, tools) },
        bytes(9, [bytes(1, model), int(7, 1), parameter].concat()),
    ]
    .concat();
    frame(&bytes(1, run))
}

/// `encodeKvClientMessage(kvId, resultField, resultPayload, metadata)`
pub fn kv_answer(id: u64, field: u32, payload: &[u8], metadata: &[u8]) -> Vec<u8> {
    let id = if id == 0 { Vec::new() } else { int(1, id) };
    let metadata = if metadata.is_empty() { Vec::new() } else { bytes(4, metadata) };
    frame(&bytes(3, [id, bytes(field, payload), metadata].concat()))
}

/// `wrapExecClientMessage`: the answer to an `ExecServerMessage`.
fn exec_answer(request: &Message, field: u32, payload: &[u8]) -> Vec<u8> {
    let id = if request.int(1) == 0 { Vec::new() } else { int(1, request.int(1)) };
    frame(&bytes(2, [id, bytes(15, request.bytes(15)), bytes(field, payload)].concat()))
}

/// `createRequestContextResponse(execRequest)`. The tools went out with the
/// first frame; repeating them here makes the service fall silent.
pub fn context_answer(request: &Message) -> Vec<u8> {
    exec_answer(request, 10, &bytes(1, bytes(1, [])))
}

/// `rejectExecRequest(execRequest)`: the editor's own tools are not here, and
/// the model goes on without them. `None` for a request of an unknown kind.
pub fn exec_rejection(request: &Message) -> Option<Vec<u8>> {
    let kind = request.fields().find(|f| !matches!(f, 1 | 15))?;
    match kind {
        // Diagnostics cannot be refused; there are none.
        9 => Some(exec_answer(request, 9, &[])),
        2..=5 | 7 | 8 | 16 | 20 | 23 => {
            let why = "Tool not available in this environment. Use the MCP tools provided instead.";
            Some(exec_answer(request, kind, &bytes(2, bytes(2, why))))
        }
        _ => None,
    }
}
