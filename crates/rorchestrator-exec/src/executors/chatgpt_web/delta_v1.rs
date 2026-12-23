//! Stateful decoder for ChatGPT's compact `delta_encoding: v1` document stream.

use super::web::Failed;
use jsval::Value;

const UNSAFE_SEGMENTS: &[&str] = &["__proto__", "constructor", "prototype"];

#[derive(Debug, Clone)]
pub struct ParsedSseEvent {
    pub event: String,
    pub data: String,
    pub json: Option<Value>,
    pub done: bool,
}

fn assert_safe_value(value: &Value) -> Result<(), Failed> {
    match value {
        Value::Array(arr) => {
            for item in arr {
                assert_safe_value(item)?;
            }
        }
        Value::Object(map) => {
            for (k, v) in map {
                if UNSAFE_SEGMENTS.contains(&k.as_str()) {
                    return Err(Failed(400, format!("Unsafe object key in ChatGPT Web delta: {k}")));
                }
                assert_safe_value(v)?;
            }
        }
        _ => {}
    }
    Ok(())
}

pub fn parse_chatgpt_web_encoded_item(encoded_item: &str) -> Vec<ParsedSseEvent> {
    let mut events = Vec::new();
    let normalized = encoded_item.replace("\r\n", "\n").replace('\r', "\n");
    let mut event_name = "message".to_string();
    let mut data_lines: Vec<String> = Vec::new();
    let mut has_data = false;

    let dispatch = |events: &mut Vec<ParsedSseEvent>,
                    event_name: &mut String,
                    data_lines: &mut Vec<String>,
                    has_data: &mut bool| {
        if !*has_data {
            *event_name = "message".to_string();
            data_lines.clear();
            return;
        }
        let data = data_lines.join("\n");
        let done = data == "[DONE]";
        let json = if done { None } else { jsval::parse(&data) };
        events.push(ParsedSseEvent {
            event: event_name.clone(),
            data,
            json,
            done,
        });
        *event_name = "message".to_string();
        data_lines.clear();
        *has_data = false;
    };

    for line in normalized.split('\n') {
        if line.is_empty() {
            dispatch(&mut events, &mut event_name, &mut data_lines, &mut has_data);
            continue;
        }
        if line.starts_with(':') {
            continue;
        }
        let (field, raw_val) = match line.split_once(':') {
            Some((f, v)) => (f, v),
            None => (line, ""),
        };
        let val = raw_val.strip_prefix(' ').unwrap_or(raw_val);
        if field == "event" {
            event_name = if val.is_empty() { "message".to_string() } else { val.to_string() };
        } else if field == "data" {
            data_lines.push(val.to_string());
            has_data = true;
        }
    }
    dispatch(&mut events, &mut event_name, &mut data_lines, &mut has_data);
    events
}

fn pointer_segments(pointer: &str) -> Result<Vec<String>, Failed> {
    if pointer.is_empty() {
        return Ok(Vec::new());
    }
    if !pointer.starts_with('/') {
        return Err(Failed(400, format!("Invalid ChatGPT Web JSON Pointer: {pointer}")));
    }
    let mut out = Vec::new();
    for seg in pointer[1..].split('/') {
        let decoded = seg.replace("~1", "/").replace("~0", "~");
        if UNSAFE_SEGMENTS.contains(&decoded.as_str()) {
            return Err(Failed(400, format!("Unsafe JSON Pointer segment: {decoded}")));
        }
        out.push(decoded);
    }
    Ok(out)
}

fn parse_array_index(seg: &str, len: usize, allow_end: bool) -> Result<usize, Failed> {
    if allow_end && seg == "-" {
        return Ok(len);
    }
    if seg.is_empty() || !seg.bytes().all(|b| b.is_ascii_digit()) || (seg.len() > 1 && seg.starts_with('0')) {
        return Err(Failed(400, format!("Invalid ChatGPT Web array index: {seg}")));
    }
    let idx: usize = seg
        .parse()
        .map_err(|_| Failed(400, format!("Invalid ChatGPT Web array index: {seg}")))?;
    let max = if allow_end { len } else { len.saturating_sub(1) };
    if (!allow_end && len == 0) || idx > max {
        return Err(Failed(400, format!("ChatGPT Web array index is out of bounds: {seg}")));
    }
    Ok(idx)
}

fn append_value(current: Option<&Value>, incoming: &Value) -> Result<Value, Failed> {
    assert_safe_value(incoming)?;
    match (current, incoming) {
        (None | Some(Value::Null), inc) => Ok(inc.clone()),
        (Some(Value::String(cur)), Value::String(inc)) => Ok(Value::String(format!("{cur}{inc}"))),
        (Some(Value::Array(cur)), Value::Array(inc)) => {
            let mut next = cur.clone();
            next.extend(inc.iter().cloned());
            Ok(Value::Array(next))
        }
        (Some(Value::Array(cur)), inc) => {
            let mut next = cur.clone();
            next.push(inc.clone());
            Ok(Value::Array(next))
        }
        (Some(Value::Object(cur)), Value::Object(inc)) => {
            let mut next = cur.clone();
            for (k, v) in inc {
                next.insert(k.clone(), v.clone());
            }
            Ok(Value::Object(next))
        }
        _ => Err(Failed(400, "Cannot append incompatible ChatGPT Web delta values".into())),
    }
}

fn require_op(val: &str) -> Result<&str, Failed> {
    match val {
        "add" | "append" | "patch" | "replace" => Ok(val),
        _ => Err(Failed(400, format!("Unsupported delta operation: {val}"))),
    }
}

#[derive(Debug, Default)]
pub struct ChatGptWebDeltaV1Decoder {
    document: Value,
    last_path: Option<String>,
    last_op: Option<String>,
    stream_done: bool,
}

impl ChatGptWebDeltaV1Decoder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn snapshot(&self) -> Value {
        self.document.clone()
    }

    pub fn ingest(&mut self, encoded_item: &str) -> Result<(Vec<ParsedSseEvent>, bool, bool), Failed> {
        let events = parse_chatgpt_web_encoded_item(encoded_item);
        let mut changed = false;
        for ev in &events {
            if ev.event == "delta_encoding" {
                if ev.json.as_ref().and_then(|v| v.as_str()) != Some("v1") {
                    return Err(Failed(400, format!("Unsupported ChatGPT Web delta encoding: {}", ev.data)));
                }
                self.document = Value::Null;
                self.last_path = None;
                self.last_op = None;
                self.stream_done = false;
                continue;
            }
            if ev.event == "delta"
                && let Some(ref payload) = ev.json
            {
                self.apply_delta(payload)?;
                changed = true;
            }
            if ev.done {
                self.stream_done = true;
            }
        }
        Ok((events, changed, self.stream_done))
    }

    pub fn apply_delta(&mut self, value: &Value) -> Result<(), Failed> {
        let obj = value
            .as_object()
            .ok_or_else(|| Failed(400, "ChatGPT Web delta payload must be an object".into()))?;
        let path = match obj.get("p").and_then(|v| v.as_str()) {
            Some(p) => p.to_string(),
            None => self
                .last_path
                .clone()
                .ok_or_else(|| Failed(400, "ChatGPT Web delta requires a current or inherited path".into()))?,
        };
        let op = match obj.get("o").and_then(|v| v.as_str()) {
            Some(o) => require_op(o)?.to_string(),
            None => self
                .last_op
                .clone()
                .ok_or_else(|| Failed(400, "ChatGPT Web delta requires a current or inherited operation".into()))?,
        };
        self.last_path = Some(path.clone());
        self.last_op = Some(op.clone());
        let val = obj.get("v").unwrap_or(&Value::Null);
        self.apply_at(&path, &op, val)
    }

    pub fn apply_at(&mut self, path: &str, op: &str, value: &Value) -> Result<(), Failed> {
        assert_safe_value(value)?;
        let segments = pointer_segments(path)?;
        if segments.is_empty() {
            return self.apply_at_root(op, value);
        }
        let mut cursor = &mut self.document;
        for seg in &segments[..segments.len() - 1] {
            match cursor {
                Value::Array(arr) => {
                    let idx = parse_array_index(seg, arr.len(), false)?;
                    cursor = &mut arr[idx];
                }
                Value::Object(map) => {
                    cursor = map
                        .get_mut(seg)
                        .ok_or_else(|| Failed(400, format!("ChatGPT Web delta path does not exist: {path}")))?;
                }
                _ => return Err(Failed(400, format!("ChatGPT Web delta path does not exist: {path}"))),
            }
        }
        let key = &segments[segments.len() - 1];
        if op == "patch" {
            return Err(Failed(400, "Nested ChatGPT Web patch is unsupported".into()));
        }
        match cursor {
            Value::Array(arr) => {
                if op == "add" {
                    let idx = parse_array_index(key, arr.len(), true)?;
                    arr.insert(idx, value.clone());
                } else {
                    let idx = parse_array_index(key, arr.len(), false)?;
                    arr[idx] = if op == "append" {
                        append_value(Some(&arr[idx]), value)?
                    } else {
                        value.clone()
                    };
                }
                Ok(())
            }
            Value::Object(map) => {
                if op != "add" && !map.contains_key(key) {
                    return Err(Failed(400, format!("ChatGPT Web delta target does not exist: {key}")));
                }
                let next = if op == "append" {
                    append_value(map.get(key), value)?
                } else {
                    value.clone()
                };
                map.insert(key.clone(), next);
                Ok(())
            }
            _ => Err(Failed(400, format!("ChatGPT Web delta path is not mutable: {path}"))),
        }
    }

    fn apply_at_root(&mut self, op: &str, value: &Value) -> Result<(), Failed> {
        match op {
            "add" | "replace" => {
                self.document = value.clone();
                Ok(())
            }
            "append" => {
                self.document = append_value(Some(&self.document), value)?;
                Ok(())
            }
            "patch" => {
                let arr = value
                    .as_array()
                    .ok_or_else(|| Failed(400, "ChatGPT Web patch value must be an array".into()))?;
                for entry in arr {
                    let obj = entry.as_object().ok_or_else(|| {
                        Failed(400, "ChatGPT Web patch entry requires an explicit path and operation".into())
                    })?;
                    let p = obj.get("p").and_then(|v| v.as_str()).ok_or_else(|| {
                        Failed(400, "ChatGPT Web patch entry requires an explicit path and operation".into())
                    })?;
                    let o = obj.get("o").and_then(|v| v.as_str()).ok_or_else(|| {
                        Failed(400, "ChatGPT Web patch entry requires an explicit path and operation".into())
                    })?;
                    let v = obj.get("v").unwrap_or(&Value::Null);
                    self.apply_at(p, require_op(o)?, v)?;
                }
                Ok(())
            }
            _ => Err(Failed(400, format!("Unsupported delta operation: {op}"))),
        }
    }
}
