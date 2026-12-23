//! The strict conversation Kiro takes: turns that alternate, a user turn at
//! the end, and every tool call answered in the turn right after it. Whatever
//! does not fit is kept as text (`translator/concerns/kiroConversation.js`).

use jsval::{Js, JsMut, Value, json, len16, re, slice16, stringify, trim};
use std::collections::{HashMap, HashSet};

const TOOL_NAME_MAX: usize = 64;
const TOOL_ID_MAX: usize = 64;
const TOOL_DESCRIPTION_MAX: usize = 10_237;

const USER: &str = "userInputMessage";
const ASSISTANT: &str = "assistantResponseMessage";
const CONTEXT: &str = "userInputMessageContext";

/// `kiroEmptyUserContent(hasToolResults)`. Kiro refuses an empty turn. After
/// tool results "continue" would be read as a request of the user.
pub fn empty_user_content(has_results: bool) -> &'static str {
    if has_results { "Tool results provided." } else { "continue" }
}

fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        v => stringify(v),
    }
}

fn append_text(message: &mut Value, extra: &str) {
    if extra.is_empty() {
        return;
    }
    let content = message.at("content");
    let joined = if content.truthy() { format!("{}\n\n{extra}", jsval::js_string(content)) } else { extra.into() };
    message.set("content", joined);
}

fn first_chars(s: &str, limit: usize) -> String {
    s.chars().take(limit).collect()
}

/// `base`, or `base_2`, `base_3` … when it is taken.
fn unused(base: String, limit: usize, used: &mut HashSet<String>) -> String {
    let mut name = base.clone();
    let mut n = 2;
    while used.contains(&name) {
        let tail = format!("_{n}");
        n += 1;
        name = slice16(&base, 0, Some((limit - tail.len()) as i64)) + &tail;
    }
    used.insert(name.clone());
    name
}

fn clean_schema(v: &Value) -> Value {
    match v {
        Value::Array(items) => items.iter().map(clean_schema).collect(),
        Value::Object(fields) => {
            let empty_required = |k: &str, v: &Value| k == "required" && v.as_array().is_some_and(Vec::is_empty);
            let kept = fields.iter().filter(|(k, v)| *k != "additionalProperties" && !empty_required(k, v));
            Value::Object(kept.map(|(k, v)| (k.clone(), clean_schema(v))).collect())
        }
        v => v.clone(),
    }
}

fn root_schema(schema: &Value) -> Value {
    let mut out = match schema {
        Value::Object(_) => clean_schema(schema),
        _ => json!({}),
    };
    out.set("type", "object");
    if !out.at("properties").is_object() {
        out.set("properties", json!({}));
    }
    if let Value::Array(required) = out.at("required") {
        let mut known: Vec<Value> = Vec::new();
        for name in required {
            if name.as_str().is_some_and(|n| out.at("properties").has(n)) && !known.contains(name) {
                known.push(name.clone());
            }
        }
        if known.is_empty() {
            out.del("required");
        } else {
            out.set("required", known);
        }
    }
    out
}

pub struct ToolSpecs {
    pub specs: Vec<Value>,
    /// The client's name and the one Kiro gets, in order.
    pub names: Vec<(String, String)>,
}

impl ToolSpecs {
    pub fn name_map(&self) -> HashMap<String, String> {
        self.names.iter().cloned().collect()
    }
}

/// `normalizeKiroToolSpecs(tools)`: tools in the shape of OpenAI or Claude.
pub fn tool_specs(tools: &Value) -> ToolSpecs {
    let mut out = ToolSpecs { specs: Vec::new(), names: Vec::new() };
    let mut used = HashSet::new();
    for (index, tool) in tools.items().iter().enumerate() {
        let function = tool.at("function");
        let either = |key: &str| match function.at(key) {
            Value::Null => tool.at(key),
            v => v,
        };
        let Some(raw) = either("name").as_str().filter(|n| !trim(n).is_empty()) else { continue };
        // The same name again describes the same tool.
        if out.names.iter().any(|(own, _)| own == raw) {
            continue;
        }
        let clean = re!("[^a-zA-Z0-9_-]", "g").replace(trim(raw), |c| "_".repeat(len16(c.s(0))));
        let clean = clean.trim_matches('_');
        let base = if clean.is_empty() { format!("tool_{}", index + 1) } else { clean.into() };
        let name = unused(first_chars(&base, TOOL_NAME_MAX), TOOL_NAME_MAX, &mut used);
        out.names.push((raw.into(), name.clone()));

        let described = either("description");
        let description = if described.truthy() { jsval::js_string(described) } else { format!("Tool: {raw}") };
        let schema = [function.at("parameters"), tool.at("parameters"), tool.at("input_schema")];
        let schema = schema.into_iter().find(|s| !s.is_null()).unwrap_or(&Value::Null);
        out.specs.push(json!({"toolSpecification": {
            "name": name,
            "description": first_chars(&description, TOOL_DESCRIPTION_MAX),
            "inputSchema": {"json": root_schema(schema)},
        }}));
    }
    out
}

fn call_text(name: &Value, input: &Value) -> String {
    let name = if name.truthy() { text(name) } else { "unknown".into() };
    let input = if input.truthy() { text(input) } else { "{}".into() };
    format!("[Tool call: {name}({input})]")
}

fn part_text(part: &Value) -> String {
    match part.at("text") {
        Value::Null => text(part),
        t => text(t),
    }
}

fn result_text(result: &Value) -> String {
    let content = match result.at("content") {
        Value::Array(parts) => {
            let parts: Vec<String> = parts.iter().map(part_text).filter(|t| !t.is_empty()).collect();
            parts.join("\n")
        }
        v => text(v),
    };
    let failed = if result.at("status").eq_str("error") { " (error)" } else { "" };
    format!("[Tool result{failed}: {content}]")
}

fn append_items(target: &mut Value, key: &str, more: &Value) {
    if more.items().is_empty() {
        return;
    }
    let mut all = target.at(key).items().to_vec();
    all.extend(more.items().iter().cloned());
    target.set(key, all);
}

fn results(user: &Value) -> &[Value] {
    user.at(CONTEXT).at("toolResults").items()
}

/// `content` can be anything until [`turns_of`] makes it a text.
fn merge_content(target: &mut Value, source: &Value) {
    let more = source.at("content");
    if !target.at("content").truthy() && more.truthy() {
        target.set("content", more.clone());
    } else if more.truthy() {
        append_text(target, &jsval::js_string(more));
    }
}

fn merge_user(target: &mut Value, source: &Value) {
    merge_content(target, source);
    append_items(target, "images", source.at("images"));
    if !results(source).is_empty() {
        append_items(context(target), "toolResults", source.at(CONTEXT).at("toolResults"));
    }
}

fn merge_assistant(target: &mut Value, source: &Value) {
    merge_content(target, source);
    append_items(target, "toolUses", source.at("toolUses"));
}

fn context(user: &mut Value) -> &mut Value {
    if !user.at(CONTEXT).truthy() {
        user.set(CONTEXT, json!({}));
    }
    user.slot(CONTEXT)
}

fn drop_context(user: &mut Value, key: &str) {
    if user.at(CONTEXT).truthy() {
        user.slot(CONTEXT).del(key);
    }
}

fn clean_context(user: &mut Value) {
    if !user.at(CONTEXT).truthy() {
        return;
    }
    let context = user.slot(CONTEXT);
    for key in ["toolResults", "tools"] {
        if context.at(key).items().is_empty() {
            context.del(key);
        }
    }
    if context.as_object().is_some_and(|c| c.is_empty()) {
        user.del(CONTEXT);
    }
}

fn is_user(turn: &Value) -> bool {
    turn.at(USER).truthy()
}

fn turns_of(history: &[Value], current: &Value, model: &str) -> Vec<Value> {
    let mut turns: Vec<Value> = Vec::new();
    for raw in history.iter().chain([current]) {
        if is_user(raw) == raw.at(ASSISTANT).truthy() {
            continue;
        }
        let key = if is_user(raw) { USER } else { ASSISTANT };
        match turns.last_mut().filter(|t| t.at(key).truthy()) {
            Some(last) if key == USER => merge_user(last.slot(key), raw.at(key)),
            Some(last) => merge_assistant(last.slot(key), raw.at(key)),
            None => {
                let mut turn = json!({});
                turn.set(key, raw.at(key).clone());
                turns.push(turn);
            }
        }
    }
    let filler = || json!({USER: {"content": "continue", "modelId": model}});
    if turns.first().is_some_and(|t| !is_user(t)) {
        turns.insert(0, filler());
    }
    if turns.last().is_none_or(|t| !is_user(t)) {
        turns.push(filler());
    }
    for turn in &mut turns {
        let key = if is_user(turn) { USER } else { ASSISTANT };
        let message = turn.slot(key);
        let content = text(message.at("content"));
        let content = trim(&content);
        if key == ASSISTANT {
            message.set("content", if content.is_empty() { "..." } else { content });
            continue;
        }
        let content = if content.is_empty() { empty_user_content(!results(message).is_empty()) } else { content };
        message.set("content", content);
        if !message.at("modelId").truthy() {
            message.set("modelId", model);
        }
        if message.at(CONTEXT).at("tools").truthy() {
            drop_context(message, "tools");
        }
    }
    turns
}

fn tool_id(raw: &str, turn: usize, call: usize, name: &str, used: &mut HashSet<String>) -> String {
    let clean = re!("[^a-zA-Z0-9_-]", "g").replace(raw, |_| String::new());
    let id = if clean.is_empty() { format!("call_msg{turn}_tc{call}_{name}") } else { clean };
    unused(first_chars(&id, TOOL_ID_MAX), TOOL_ID_MAX, used)
}

/// The arguments as an object; `None` when they are something else.
fn tool_input(input: &Value) -> Option<Value> {
    match input {
        Value::Null => Some(json!({})),
        Value::Object(_) => Some(input.clone()),
        Value::String(s) => jsval::parse(s).filter(Value::is_object),
        _ => None,
    }
}

fn tool_result(result: &Value) -> Value {
    let mut content: Vec<Value> = match result.at("content") {
        Value::Array(parts) => parts.iter().map(|p| json!({"text": part_text(p)})).collect(),
        v => vec![json!({"text": text(v)})],
    };
    if content.is_empty() {
        content.push(json!({"text": ""}));
    }
    let status = if result.at("status").eq_str("error") { "error" } else { "success" };
    json!({"toolUseId": result.at("toolUseId").text(), "status": status, "content": content})
}

/// A valid conversation, with what had to be turned into text.
#[derive(Default)]
pub struct Canonical {
    pub history: Vec<Value>,
    pub current: Value,
    pub missing_results: usize,
    pub orphan_results: usize,
    pub invalid_tool_uses: usize,
    /// Empty when Kiro will take it.
    pub errors: Vec<String>,
}

struct Pairing<'a> {
    names: &'a HashMap<String, String>,
    specs: HashSet<&'a str>,
    used: HashSet<String>,
}

impl Canonical {
    fn flatten_results(&mut self, user: &mut Value, results: &[Value]) {
        for result in results {
            append_text(user, &result_text(result));
        }
        self.orphan_results += results.len();
    }

    /// `reconcileToolPair`: calls and the results in the turn after them.
    fn pair(&mut self, assistant: &mut Value, user: &mut Value, turn: usize, with: &mut Pairing) {
        let calls = assistant.at("toolUses").items().to_vec();
        let mut answers: Vec<Option<Value>> = results(user).iter().map(|r| Some(tool_result(r))).collect();
        if calls.is_empty() {
            let orphans: Vec<Value> = answers.into_iter().flatten().collect();
            self.flatten_results(user, &orphans);
            drop_context(user, "toolResults");
            clean_context(user);
            return;
        }
        // The first call with the id gets the first result, and so on.
        let mut matched: Vec<Option<Value>> = vec![None; calls.len()];
        for answer in &mut answers {
            let id = answer.as_ref().map_or("", |a| a.at("toolUseId").text());
            let open = (0..calls.len()).find(|&i| matched[i].is_none() && calls[i].at("toolUseId").text() == id);
            if let Some(i) = open {
                matched[i] = answer.take();
            }
        }
        let (mut kept_calls, mut kept_results) = (Vec::new(), Vec::new());
        for (index, (call, result)) in calls.iter().zip(matched).enumerate() {
            let own = call.at("name");
            let name = with.names.get(own.text()).map_or_else(|| own.clone(), |n| n.as_str().into());
            let known = with.specs.contains(name.text());
            let input = tool_input(call.at("input")).filter(|_| known);
            let (Some(input), Some(result)) = (&input, &result) else {
                append_text(assistant, &call_text(&name, call.at("input")));
                self.missing_results += usize::from(result.is_none());
                self.invalid_tool_uses += usize::from(input.is_none());
                self.flatten_results(user, result.as_slice());
                continue;
            };
            let id = tool_id(call.at("toolUseId").text(), turn, index, name.text(), &mut with.used);
            kept_calls.push(json!({"toolUseId": id, "name": name, "input": input}));
            let mut result = result.clone();
            result.set("toolUseId", id);
            kept_results.push(result);
        }
        let orphans: Vec<Value> = answers.into_iter().flatten().collect();
        self.flatten_results(user, &orphans);

        if kept_calls.is_empty() {
            assistant.del("toolUses");
            drop_context(user, "toolResults");
        } else {
            assistant.set("toolUses", kept_calls);
            context(user).set("toolResults", kept_results);
        }
        clean_context(user);
    }

    /// The last resort: no structured tools at all.
    fn flatten_all(&mut self, turns: &mut [Value]) {
        for turn in turns {
            if is_user(turn) {
                let user = turn.slot(USER);
                let all = results(user).to_vec();
                if !all.is_empty() {
                    self.flatten_results(user, &all);
                    drop_context(user, "toolResults");
                    clean_context(user);
                }
                continue;
            }
            let assistant = turn.slot(ASSISTANT);
            let calls = assistant.at("toolUses").items().to_vec();
            for call in &calls {
                append_text(assistant, &call_text(call.at("name"), call.at("input")));
            }
            if !calls.is_empty() {
                self.invalid_tool_uses += calls.len();
                assistant.del("toolUses");
            }
        }
    }
}

fn spec_names(specs: &[Value]) -> HashSet<&str> {
    specs.iter().filter_map(|s| s.at("toolSpecification").at("name").non_empty()).collect()
}

/// `validateKiroConversation(history, currentMessage, toolSpecs)`: what Kiro
/// would refuse, as `kind:turn`.
pub fn validate(history: &[Value], current: &Value, specs: &[Value]) -> Vec<String> {
    let mut errors = Vec::new();
    let names = spec_names(specs);
    let mut used: Vec<&Value> = Vec::new();
    let turns: Vec<&Value> = history.iter().chain([current]).filter(|t| t.truthy()).collect();
    for (index, turn) in turns.iter().enumerate() {
        if is_user(turn) != (index % 2 == 0) {
            errors.push(format!("role:{index}"));
        }
        if is_user(turn) {
            if index == 0 && !results(turn.at(USER)).is_empty() {
                errors.push("orphan:0".into());
            }
            continue;
        }
        let calls = turn.at(ASSISTANT).at("toolUses").items();
        let answers = turns.get(index + 1).map_or(&[][..], |t| results(t.at(USER)));
        let answered = |call: &Value| answers.iter().any(|a| a.at("toolUseId") == call.at("toolUseId"));
        if calls.len() != answers.len() || !calls.iter().all(answered) {
            errors.push(format!("pair:{index}"));
        }
        for call in calls {
            let id = call.at("toolUseId");
            if !id.truthy() || used.contains(&id) {
                errors.push(format!("id:{index}"));
            }
            used.push(id);
            if !names.contains(call.at("name").text()) {
                errors.push(format!("spec:{index}"));
            }
        }
    }
    if !current.at(USER).at("content").truthy() {
        errors.push("current".into());
    }
    errors
}

/// `canonicalizeKiroConversation({...})`. `names` are the client's tool names
/// and those of `specs`.
pub fn canonicalize(history: &[Value], current: &Value, model: &str, specs: &[Value], names: &HashMap<String, String>) -> Canonical {
    let mut out = Canonical::default();
    let mut turns = turns_of(history, current, model);
    let mut with = Pairing { names, specs: spec_names(specs), used: HashSet::new() };

    let first = turns[0].slot(USER);
    let leading = results(first).to_vec();
    if !leading.is_empty() {
        out.flatten_results(first, &leading);
        drop_context(first, "toolResults");
        clean_context(first);
    }
    for index in (1..turns.len()).step_by(2) {
        let (before, after) = turns.split_at_mut(index + 1);
        out.pair(before[index].slot(ASSISTANT), after[0].slot(USER), index, &mut with);
    }

    let last = turns.len() - 1;
    let user = turns[last].slot(USER);
    if !specs.is_empty() {
        context(user).set("tools", specs.to_vec());
    }
    clean_context(user);

    out.errors = validate(&turns[..last], &turns[last], specs);
    if !out.errors.is_empty() {
        out.flatten_all(&mut turns);
        out.errors = validate(&turns[..last], &turns[last], specs);
    }
    out.current = turns.pop().unwrap_or_default();
    out.history = turns;
    out
}
