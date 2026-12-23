//! Gemini content and tool schemas (`formats/gemini.js`).

use crate::throw::{Res, read, string_or_throw};
use jsval::{Js, JsMut, Value, js_string, json, obj};
use rorchestrator_providers::capabilities::is_gemini4_model;

pub fn default_safety_settings() -> Value {
    let off = |c: &str| json!({"category": format!("HARM_CATEGORY_{c}"), "threshold": "OFF"});
    ["HATE_SPEECH", "DANGEROUS_CONTENT", "SEXUALLY_EXPLICIT", "HARASSMENT", "CIVIC_INTEGRITY"]
        .map(off)
        .to_vec()
        .into()
}

fn remote_image_mime(url: &str) -> &'static str {
    let path = reqwest::Url::parse(url).map(|u| u.path().to_lowercase()).unwrap_or_default();
    match path.rsplit_once('.').map(|(_, ext)| ext) {
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        Some("bmp") => "image/bmp",
        _ => "image/png",
    }
}

/// `data:<mime>[;...],<data>` as an inlineData part.
fn inline_data(url: &str) -> Option<Value> {
    let (head, data) = url.strip_prefix("data:")?.split_once(',')?;
    let mime = head.split(';').next().unwrap_or("");
    Some(json!({"inlineData": {"mime_type": mime, "data": data}}))
}

/// `convertOpenAIContentToParts(content)`
pub fn content_to_parts(content: &Value) -> Res<Vec<Value>> {
    let items = match content {
        Value::String(s) => return Ok(vec![json!({"text": s})]),
        _ => content.items(),
    };
    let mut parts = Vec::new();
    for item in items {
        match read(item, "type")?.text() {
            "text" => parts.push(obj([("text", item.get("text").cloned())])),
            "image_url" => {
                let url = string_or_throw(item.at("image_url").at("url"))?.unwrap_or("");
                if url.starts_with("data:") {
                    parts.extend(inline_data(url));
                } else if url.starts_with("http://") || url.starts_with("https://") {
                    parts.push(json!({"fileData": {"fileUri": url, "mimeType": remote_image_mime(url)}}));
                }
            }
            "input_audio" if item.at("input_audio").at("data").truthy() => {
                let audio = item.at("input_audio");
                let mime = match audio.at("format") {
                    f if !f.truthy() => "audio/wav".to_string(),
                    f if f.eq_str("mp3") => "audio/mpeg".to_string(),
                    f => format!("audio/{}", js_string(f)),
                };
                parts.push(json!({"inlineData": {"mime_type": mime, "data": audio.at("data")}}));
            }
            "audio_url" => {
                parts.extend(string_or_throw(item.at("audio_url").at("url"))?.and_then(inline_data));
            }
            "file" => {
                parts.extend(string_or_throw(item.at("file").at("file_data"))?.and_then(inline_data));
            }
            _ => {}
        }
    }
    Ok(parts)
}

/// `generateRequestId()`
pub fn request_id() -> String {
    format!("agent-{}", jsval::env::uuid())
}

/// `generateSessionId()`
pub fn session_id() -> String {
    format!("{}{}", jsval::env::uuid(), jsval::env::now_ms())
}

/// `generateProjectId()`
pub fn project_id() -> String {
    let pick = |words: [&'static str; 5]| words[((jsval::env::random() * 5.0) as usize).min(4)];
    let adjective = pick(["useful", "bright", "swift", "calm", "bold"]);
    let noun = pick(["fuze", "wave", "spark", "flow", "core"]);
    format!("{adjective}-{noun}-{}", &jsval::env::uuid()[..5])
}

const SCHEMA_FIELDS: [&str; 11] = [
    "type",
    "description",
    "enum",
    "items",
    "properties",
    "required",
    "nullable",
    "minimum",
    "maximum",
    "pattern",
    "propertyOrdering",
];

/// Child schemas; a properties map is not a schema itself.
fn for_each_subschema(schema: &mut Value, visit: fn(&mut Value)) {
    if let Some(properties) = schema.get_mut("properties").and_then(Value::as_object_mut) {
        properties.values_mut().for_each(visit);
    }
    if let Some(items) = schema.get_mut("items") {
        visit(items);
    }
    for key in ["allOf", "anyOf", "oneOf", "prefixItems"] {
        schema.get_mut(key).and_then(Value::as_array_mut).into_iter().flatten().for_each(visit);
    }
}

fn merge_all_of(schema: &mut Value) {
    if !schema.is_object() {
        return;
    }
    if schema.at("allOf").is_array() {
        let all = schema.del("allOf").unwrap_or_default();
        let mut properties: Option<Value> = None;
        let mut required: Option<Vec<Value>> = None;
        for item in all.items() {
            if let Value::Object(p) = item.at("properties") {
                let merged = properties.get_or_insert_with(|| json!({}));
                p.iter().for_each(|(k, v)| merged.set(k, v.clone()));
            }
            if let Value::Array(names) = item.at("required") {
                let merged = required.get_or_insert_default();
                for name in names {
                    if !merged.contains(name) {
                        merged.push(name.clone());
                    }
                }
            }
        }
        if let Some(Value::Object(p)) = properties {
            if !schema.at("properties").is_object() {
                schema.set("properties", json!({}));
            }
            p.into_iter().for_each(|(k, v)| schema.slot("properties").set(&k, v));
        }
        if let Some(names) = required {
            let mut own = schema.at("required").items().to_vec();
            own.extend(names);
            schema.set("required", own);
        }
    }
    for_each_subschema(schema, merge_all_of);
}

fn is_usable(schema: &Value) -> bool {
    schema.is_object() && !schema.at("type").eq_str("null")
}

/// Gemini has no tuples: `prefixItems` becomes `items`.
fn convert_prefix_items(schema: &mut Value) {
    if !schema.is_object() {
        return;
    }
    if !schema.at("prefixItems").items().is_empty() {
        let mut variants: Vec<Value> =
            schema.at("prefixItems").items().iter().filter(|s| is_usable(s)).cloned().collect();
        if !schema.at("items").truthy() {
            if variants.len() > 1 {
                schema.set("items", json!({"anyOf": variants}));
            } else if let Some(only) = variants.pop() {
                schema.set("items", only);
            }
        }
        schema.del("prefixItems");
    }
    for_each_subschema(schema, convert_prefix_items);
}

fn flatten_any_of(schema: &mut Value) {
    if !schema.is_object() {
        return;
    }
    for keyword in ["anyOf", "oneOf"] {
        let mut best: Option<(u8, &Value)> = None;
        for s in schema.at(keyword).items().iter().filter(|s| is_usable(s)) {
            let kind = s.at("type");
            let score = if kind.eq_str("object") || s.at("properties").truthy() {
                3
            } else if kind.eq_str("array") || s.at("items").truthy() {
                2
            } else {
                u8::from(kind.truthy())
            };
            if best.is_none_or(|(b, _)| score > b) {
                best = Some((score, s));
            }
        }
        if let Some(Value::Object(selected)) = best.map(|(_, s)| s.clone()) {
            schema.del(keyword);
            for (k, v) in selected.into_iter().filter(|(k, _)| k != "__proto__") {
                schema.set(&k, v);
            }
        }
    }
    for_each_subschema(schema, flatten_any_of);
}

fn flatten_type_arrays(schema: &mut Value) {
    if !schema.is_object() {
        return;
    }
    if let Value::Array(types) = schema.at("type") {
        let types: Vec<&Value> = types.iter().filter(|t| !t.eq_str("null")).collect();
        let has = |t: &str| types.iter().any(|x| x.eq_str(t));
        let kind: Value = match types.as_slice() {
            [] => "string".into(),
            [only] => (*only).clone(),
            _ if schema.at("properties").truthy() && has("object") => "object".into(),
            _ if schema.at("items").at("type").truthy() && has("array") => "array".into(),
            [first, ..] => ["string", "number", "integer", "boolean"]
                .into_iter()
                .find(|t| has(t))
                .map_or_else(|| (*first).clone(), Value::from),
        };
        schema.set("type", kind);
    }
    for_each_subschema(schema, flatten_type_arrays);
}

fn finalize_schema(schema: &mut Value) {
    let values = match schema.at("enum") {
        Value::Array(a) => Some(a.clone()),
        _ => schema.get("const").map(|c| vec![c.clone()]),
    };
    let kind = schema.at("type").text().to_lowercase();
    let empty =
        schema.as_object().is_none_or(|m| m.keys().all(|k| !SCHEMA_FIELDS.contains(&k.as_str())));
    let kind = match kind.as_str() {
        "string" | "number" | "integer" | "boolean" | "object" | "array" => kind.as_str(),
        _ if schema.at("properties").is_object() => "object",
        _ if schema.at("items").is_object() => "array",
        _ if values.is_none() && empty => "object",
        _ => "string",
    };
    schema.set("type", kind);
    if let Some(m) = schema.as_object_mut() {
        m.retain(|k, _| SCHEMA_FIELDS.contains(&k.as_str()));
    }
    let numeric = matches!(kind, "number" | "integer");
    for (key, keep) in [
        ("description", schema.at("description").is_string()),
        ("nullable", schema.at("nullable").is_boolean()),
        ("pattern", kind == "string" && schema.at("pattern").is_string()),
        ("minimum", numeric && schema.at("minimum").is_number()),
        ("maximum", numeric && schema.at("maximum").is_number()),
    ] {
        if !keep {
            schema.del(key);
        }
    }
    match values.filter(|v| kind == "string" && !v.is_empty()) {
        Some(v) => schema.set("enum", v.iter().map(js_string).collect::<Vec<_>>()),
        None => {
            schema.del("enum");
        }
    }

    if kind == "array" {
        if schema.at("items").as_object().is_none_or(|m| m.is_empty()) {
            schema.set("items", json!({"type": "string"}));
        }
        finalize_schema(schema.slot("items"));
    } else {
        schema.del("items");
    }
    if kind != "object" {
        for key in ["properties", "required", "propertyOrdering"] {
            schema.del(key);
        }
        return;
    }

    for child in schema.get_mut("properties").and_then(Value::as_object_mut).into_iter().flat_map(|p| p.values_mut()) {
        if child.is_object() {
            finalize_schema(child);
        } else {
            *child = json!({"type": "string"});
        }
    }
    if schema.at("properties").as_object().is_none_or(|p| p.is_empty()) {
        schema.set(
            "properties",
            json!({"reason": {"type": "string", "description": "Brief explanation of why you are calling this tool"}}),
        );
        schema.set("required", json!(["reason"]));
        schema.del("propertyOrdering");
        return;
    }
    for field in ["required", "propertyOrdering"] {
        let mut valid: Vec<Value> = Vec::new();
        for name in schema.at(field).items() {
            if name.as_str().is_some_and(|n| schema.at("properties").has(n)) && !valid.contains(name) {
                valid.push(name.clone());
            }
        }
        if valid.is_empty() {
            schema.del(field);
        } else {
            schema.set(field, valid);
        }
    }
}

/// `cleanJSONSchemaForAntigravity(schema)`: only what Gemini's schema proto
/// has a field for; one unknown keyword rejects the whole request.
pub fn clean_schema(schema: &mut Value) {
    if !schema.is_object() {
        return;
    }
    merge_all_of(schema);
    convert_prefix_items(schema);
    flatten_any_of(schema);
    flatten_type_arrays(schema);
    finalize_schema(schema);
}

/// `sanitizeFunctionResponsePayload(value)`: Gemini reads a `$ref` key in a
/// tool result as a pointer into the request and rejects it.
pub fn sanitize_response(v: &Value) -> Value {
    match v {
        Value::Array(a) => a.iter().map(sanitize_response).collect(),
        Value::Object(m) => {
            let mut out = json!({});
            for (k, x) in m {
                out.set(if k == "$ref" { "_ref" } else { k }, sanitize_response(x));
            }
            out
        }
        _ => v.clone(),
    }
}

fn sanitize_part(mut part: Value) -> Value {
    if let Some(r) = part.get_mut("functionResponse").and_then(|f| f.get_mut("response")) {
        *r = sanitize_response(r);
    }
    part
}

/// `normalizeGeminiContents(contents, model)`: one turn per role change,
/// starting and ending with the user. Unlike the original it keeps parts
/// without keys: the caller only makes those from a text part without text,
/// which the original keeps too.
pub fn normalize_contents(contents: Vec<Value>, model: &str) -> Vec<Value> {
    // Gemini 4 rejects a merged user turn that does not end in the responses.
    let responses_last = is_gemini4_model(model);
    let mut out: Vec<Value> = Vec::with_capacity(contents.len());
    for mut turn in contents {
        let Some(Value::Array(parts)) = turn.get_mut("parts").map(Value::take) else { continue };
        if !turn.at("role").truthy() || parts.is_empty() {
            continue;
        }
        let parts = parts.into_iter().map(sanitize_part);
        let role = turn.at("role").clone();
        if let Some(last) = out.last_mut().filter(|l| l.at("role") == &role)
            && let Some(all) = last.get_mut("parts").and_then(Value::as_array_mut)
        {
            all.extend(parts);
            if responses_last {
                // A stable sort: other parts first, responses after them.
                all.sort_by_key(|p| p.at("functionResponse").truthy());
            }
        } else {
            turn.set("parts", parts.collect::<Vec<_>>());
            out.push(turn);
        }
    }
    if out.first().is_some_and(|t| !t.at("role").eq_str("user")) {
        out.insert(0, json!({"role": "user", "parts": [{"text": "..."}]}));
    }
    if let Some(last) = out.last().filter(|t| t.at("role").eq_str("model")) {
        let mut parts: Vec<Value> = last
            .at("parts")
            .items()
            .iter()
            .map(|p| p.at("functionCall"))
            .filter(|call| call.truthy())
            .map(|call| {
                let name = jsval::or_else(call.at("name").clone(), || "tool".into());
                let mut response = json!({"name": name, "response": {"result": "Continue."}});
                if call.at("id").truthy() {
                    response.set("id", call.at("id").clone());
                }
                json!({"functionResponse": response})
            })
            .collect();
        if parts.is_empty() {
            parts.push(json!({"text": "Continue."}));
        }
        out.push(json!({"role": "user", "parts": parts}));
    }
    out
}
