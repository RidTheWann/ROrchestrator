//! Google AI plan. Use the per-user quota endpoint and OAuth exclusively.
use super::{ExecRequest, lines};
use crate::http::{ExecError, Response};
use futures_util::StreamExt;
use jsval::{Js, Value, json};
use std::collections::{BTreeMap, HashMap, VecDeque};

fn steps(contents: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    let mut pending = HashMap::<String, VecDeque<String>>::new();
    let mut count = 0;
    for turn in contents.items() {
        let model = turn.at("role").eq_str("model");
        let mut parts = vec![];
        let flush = |parts: &mut Vec<Value>, out: &mut Vec<Value>| {
            if !parts.is_empty() {
                let kind = if model { "model_output" } else { "user_input" };
                out.push(json!({"type":kind,"content":std::mem::take(parts)}));
            }
        };
        for p in turn.at("parts").items() {
            let call = p.at("functionCall");
            let result = p.at("functionResponse");
            if call.is_object() || result.is_object() {
                flush(&mut parts, &mut out);
                let f = if call.is_object() { call } else { result };
                let name = f.at("name").text();
                let queue = pending.entry(name.into()).or_default();
                let id = f
                    .at("id")
                    .non_empty()
                    .map(String::from)
                    .or_else(|| {
                        if result.is_object() {
                            queue.pop_front()
                        } else {
                            None
                        }
                    })
                    .unwrap_or_else(|| {
                        count += 1;
                        format!("call_{count}")
                    });
                if call.is_object() {
                    if !f.at("id").truthy() {
                        queue.push_back(id.clone());
                    }
                    let mut item = json!({"type":"function_call","id":id,"name":name,"arguments":call.get("args").cloned().unwrap_or(json!({}))});
                    if let Some(sig) = p.at("thoughtSignature").non_empty() {
                        item["signature"] = sig.into();
                    }
                    out.push(item);
                } else {
                    let mut value = result.at("response");
                    while value
                        .as_object()
                        .is_some_and(|o| o.len() == 1 && o.contains_key("result"))
                    {
                        value = value.at("result");
                    }
                    let text = value
                        .as_str()
                        .map(String::from)
                        .unwrap_or_else(|| value.to_string());
                    out.push(json!({"type":"function_result","call_id":id,"name":name,"result":text,"is_error":false}));
                }
            } else if p.at("thought").truthy()
                || (p.at("thoughtSignature").truthy() && !p.at("text").truthy())
            {
                if let Some(sig) = p.at("thoughtSignature").non_empty() {
                    flush(&mut parts, &mut out);
                    out.push(json!({"type":"thought","signature":sig}));
                }
            } else if let Some(text) = p.at("text").non_empty() {
                parts.push(json!({"type":"text","text":text}));
            } else if let Some(file) = ["inlineData", "inline_data", "fileData", "file_data"]
                .iter()
                .find_map(|k| p.get(k))
            {
                let mime = file
                    .at("mimeType")
                    .non_empty()
                    .unwrap_or(file.at("mime_type").text());
                let kind = match mime.split('/').next() {
                    Some(m @ ("image" | "video" | "audio")) => m,
                    _ => "document",
                };
                let mut part = json!({"type":kind,"mime_type":mime});
                if let Some(data) = file.get("data") {
                    part["data"] = data.clone();
                } else {
                    part["uri"] = file
                        .at("fileUri")
                        .non_empty()
                        .unwrap_or(file.at("file_uri").text())
                        .into();
                }
                parts.push(part);
            }
        }
        flush(&mut parts, &mut out);
    }
    out
}

pub fn request(r: &ExecRequest) -> Value {
    let b = r
        .body
        .get("request")
        .filter(|v| v.is_object())
        .unwrap_or(&r.body);
    let mut config = json!({});
    let gc = b.at("generationConfig");
    for (from, to) in [
        ("temperature", "temperature"),
        ("topP", "top_p"),
        ("maxOutputTokens", "max_output_tokens"),
        ("stopSequences", "stop_sequences"),
    ] {
        if let Some(v) = gc.get(from) {
            config[to] = v.clone();
        }
    }
    let think = gc.at("thinkingConfig");
    if let Some(level) = think.at("thinkingLevel").non_empty() {
        config["thinking_level"] = level.to_lowercase().into();
        if think.at("includeThoughts") != &Value::Bool(false) {
            config["thinking_summaries"] = "auto".into();
        }
    }
    let mut out = json!({"model":r.model.trim_start_matches("models/"),"stream":true,"store":false,"input":steps(b.at("contents"))});
    let system = b
        .at("systemInstruction")
        .at("parts")
        .items()
        .iter()
        .filter_map(|p| p.at("text").non_empty())
        .collect::<Vec<_>>()
        .join("\n");
    if !system.is_empty() {
        out["system_instruction"] = system.into();
    }
    let tools=b.at("tools").items().iter().flat_map(|t|t.at("functionDeclarations").items()).map(|f|{
        let params=f.get("parameters").or(f.get("parametersJsonSchema")).cloned().unwrap_or(json!({"type":"object","properties":{}}));
        json!({"type":"function","name":f.at("name"),"description":f.at("description").text(),"parameters":params})
    }).collect::<Vec<_>>();
    if !tools.is_empty() {
        out["tools"] = tools.into();
        let c = b.at("toolConfig").at("functionCallingConfig");
        let names = c.at("allowedFunctionNames");
        match c.at("mode").text().to_ascii_lowercase().as_str() {
            "any" if !names.items().is_empty() => {
                config["tool_choice"] = json!({"allowed_tools":{"mode":"any","tools":names}})
            }
            mode @ ("any" | "none") => config["tool_choice"] = mode.into(),
            _ => {}
        }
    }
    out["generation_config"] = config;
    out
}

#[derive(Default)]
struct Folder {
    calls: BTreeMap<u64, (Value, String)>,
    done: bool,
    response_id: String,
}
impl Folder {
    fn close(&mut self, index: u64, parts: &mut Vec<Value>) -> Result<(), String> {
        if let Some((call, args)) = self.calls.remove(&index) {
            let args = if args.is_empty() {
                call.get("arguments").cloned().unwrap_or(json!({}))
            } else {
                serde_json::from_str(&args).map_err(|_| "Invalid Google tool arguments")?
            };
            let mut part = json!({"functionCall":{"name":call.at("name"),"args":args}});
            if let Some(id) = call.get("id") {
                part["functionCall"]["id"] = id.clone();
            }
            if let Some(sig) = call.get("signature") {
                part["thoughtSignature"] = sig.clone();
            }
            parts.push(part);
        }
        Ok(())
    }
    fn event(&mut self, e: Value, model: &str) -> Result<Option<Value>, String> {
        let index = e.at("index").as_u64().unwrap_or(0);
        let mut parts = vec![];
        let mut usage = None;
        let mut finish = None;
        let interaction = e.at("interaction");
        if let Some(id) = interaction.at("id").non_empty() {
            self.response_id = id.into();
        }
        match e.at("event_type").text() {
            "step.start" => {
                let s = e.at("step");
                if s.at("type").eq_str("function_call") {
                    self.calls.insert(index, (s.clone(), String::new()));
                }
                for t in s
                    .at("content")
                    .items()
                    .iter()
                    .chain(s.at("summary").items())
                {
                    if let Some(text) = t.at("text").non_empty() {
                        let mut p = json!({"text":text});
                        if s.at("type").eq_str("thought") {
                            p["thought"] = true.into();
                        }
                        parts.push(p);
                    }
                }
            }
            "step.delta" => {
                let d = e.at("delta");
                match d.at("type").text() {
                    "text" => parts.push(json!({"text":d.at("text")})),
                    "thought_summary" => {
                        parts.push(json!({"thought":true,"text":d.at("content").at("text")}))
                    }
                    "arguments_delta" => self
                        .calls
                        .get_mut(&index)
                        .ok_or("Missing Google tool call")?
                        .1
                        .push_str(d.at("arguments").text()),
                    "thought_signature" => {
                        if let Some((call, _)) = self.calls.get_mut(&index) {
                            call["signature"] = d.at("signature").clone();
                        } else {
                            parts.push(json!({"thoughtSignature":d.at("signature")}));
                        }
                    }
                    _ => {}
                }
            }
            "step.stop" => self.close(index, &mut parts)?,
            "interaction.completed" => {
                while let Some(&i) = self.calls.keys().next() {
                    self.close(i, &mut parts)?;
                }
                finish = Some(match interaction.at("status").text() {
                    "completed" | "requires_action" => "STOP",
                    "incomplete" => "MAX_TOKENS",
                    _ => return Err("Google interaction failed".into()),
                });
                self.done = true;
                let count = |key| interaction.at("usage").at(key).as_u64().unwrap_or(0);
                usage = Some(
                    json!({"promptTokenCount":count("total_input_tokens"),"cachedContentTokenCount":count("total_cached_tokens"),"candidatesTokenCount":count("total_output_tokens"),"thoughtsTokenCount":count("total_thought_tokens"),"totalTokenCount":count("total_tokens")}),
                );
            }
            "error" => return Err("Google interaction failed".into()),
            _ => {}
        }
        if parts.is_empty() && !self.done {
            return Ok(None);
        }
        let mut chunk = json!({"candidates":[{"index":0,"content":{"role":"model","parts":parts}}],"modelVersion":model,"responseId":self.response_id});
        if let Some(reason) = finish {
            chunk["candidates"][0]["finishReason"] = reason.into();
        }
        if let Some(meta) = usage {
            chunk["usageMetadata"] = meta;
        }
        Ok(Some(chunk))
    }
}
pub async fn convert(
    mut response: Response,
    model: String,
    stream: bool,
) -> Result<Response, ExecError> {
    let mut folder = Folder::default();
    let mut parts = vec![];
    response.body = lines::rewrite(response.body, move |line, out| {
        if folder.done {
            return Ok(());
        }
        let line = line.ok_or("Incomplete Google interaction")?;
        let Some(data) = line.strip_prefix("data:").map(str::trim) else {
            return Ok(());
        };
        if data.is_empty() || data == "[DONE]" {
            return Ok(());
        }
        let event = serde_json::from_str(data).map_err(|_| "Invalid Google interaction event")?;
        if let Some(mut chunk) = folder.event(event, &model)? {
            if stream {
                out.extend_from_slice(format!("data: {chunk}\n\n").as_bytes());
            } else {
                let content = &mut chunk["candidates"][0]["content"]["parts"];
                if let Some(items) = content.as_array_mut() {
                    parts.append(items);
                }
                if folder.done {
                    *content = std::mem::take(&mut parts).into();
                    out.extend_from_slice(chunk.to_string().as_bytes());
                }
            }
        }
        Ok(())
    });
    response.headers.remove("content-length");
    if stream {
        response
            .headers
            .insert("content-type", "text/event-stream".parse().unwrap());
        Ok(response)
    } else {
        let first = response
            .body
            .next()
            .await
            .ok_or_else(|| ExecError::new("Empty Google interaction"))?
            .map_err(ExecError::new)?;
        Ok(Response::local(
            200,
            "application/json",
            String::from_utf8_lossy(&first).into_owned(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn fold_response_and_report_truncation() {
        let events = [
            json!({"event_type":"step.delta","index":0,"delta":{"type":"text","text":"hello"}}),
            json!({"event_type":"step.start","index":1,"step":{"type":"function_call","name":"lookup","id":"a"}}),
            json!({"event_type":"step.delta","index":1,"delta":{"type":"arguments_delta","arguments":"{\"id\":5}"}}),
            json!({"event_type":"step.stop","index":1}),
            json!({"event_type":"interaction.completed","interaction":{"status":"requires_action","usage":{"total_tokens":18}}}),
        ];
        let resp = |n| {
            Response::local(
                200,
                "text/event-stream",
                events
                    .iter()
                    .take(n)
                    .map(|e| format!("data: {e}\r\n\r\n"))
                    .collect(),
            )
        };
        let json = convert(resp(5), "demo".into(), false)
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(json["usageMetadata"]["totalTokenCount"], 18);
        let parts = &json["candidates"][0]["content"]["parts"];
        assert_eq!(parts[1]["functionCall"]["args"]["id"], 5);
        assert_eq!(parts[0]["text"], "hello");
        let sse = convert(resp(5), "demo".into(), true)
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_eq!(sse.matches("data: ").count(), 3);
        assert!(convert(resp(4), "demo".into(), false).await.is_err());
        assert!(
            convert(resp(4), "demo".into(), true)
                .await
                .unwrap()
                .text()
                .await
                .is_err()
        );
    }
}
