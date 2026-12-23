//! Hostile upstream bytes must not panic, and the output must not depend on
//! where the network cuts the stream.

use jsval::{Value, json, parse, stringify};
use rorchestrator_stream::ollama::OllamaTransform;
use rorchestrator_stream::*;
use rorchestrator_translator::tool_names::{Namespaced, ToolNames};
use std::sync::Arc;

const FORMATS: [&str; 6] = ["openai", "claude", "gemini", "ollama", "openai-responses", "vertex"];

/// Well-formed events, one list per upstream format.
const EVENTS: [&[&str]; 5] = [
    &[
        r#"{"id":"chatcmpl-abc12345","object":"chat.completion.chunk","created":1,"model":"m","choices":[{"index":0,"delta":{"role":"assistant","content":"Hé😀"},"finish_reason":null}]}"#,
        r#"{"id":"c","choices":[{"index":0,"delta":{"reasoning_content":"r","content":"<think>a</think>b"}}]}"#,
        r#"{"id":"c","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"Read","arguments":"{\"limit\":\"5000\",\"offset\":-1,\"pages\":\"1\"}"}}]}}]}"#,
        r#"{"id":"c","choices":[{"index":0,"delta":{"tool_calls":[{"index":1,"id":"call_2","function":{"name":"ns__exec","arguments":"{\"input\":\"ls\"}"}}]}}]}"#,
        r#"{"id":"c","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":9,"completion_tokens":3,"total_tokens":12,"prompt_tokens_details":{"cached_tokens":4}}}"#,
    ],
    &[
        r#"{"type":"message_start","message":{"id":"msg_1","model":"c","usage":{"input_tokens":5,"output_tokens":1,"cache_read_input_tokens":3}}}"#,
        r#"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_1","name":"shell","input":{}}}"#,
        r#"{"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"a\":1}"}}"#,
        r#"{"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Hé"}}"#,
        r#"{"type":"content_block_stop","index":0}"#,
        r#"{"type":"message_delta","delta":{"stop_reason":"tool_use","stop_details":{"explanation":"x"}},"usage":{"output_tokens":7}}"#,
        r#"{"type":"message_stop"}"#,
    ],
    &[
        r#"{"candidates":[{"content":{"parts":[{"text":"Hé"},{"text":"t","thought":true},{"functionCall":{"name":"up","args":{"a":1}}},{"inlineData":{"mimeType":"image/png","data":"QQ=="}}]}}],"modelVersion":"g","responseId":"r"}"#,
        r#"{"response":{"candidates":[{"content":{"parts":[]},"finishReason":"STOP"}],"createTime":"2026-01-02T03:04:05Z","usageMetadata":{"promptTokenCount":3,"candidatesTokenCount":2,"thoughtsTokenCount":1,"totalTokenCount":6}}}"#,
    ],
    &[
        r#"{"model":"l","message":{"role":"assistant","content":"Hé","thinking":"t","tool_calls":[{"id":"x","function":{"index":0,"name":"up","arguments":{"a":1}}}]},"done":false}"#,
        r#"{"model":"l","message":{"content":""},"done":true,"done_reason":"stop","prompt_eval_count":4,"eval_count":2}"#,
    ],
    &[
        r#"{"type":"response.created","response":{"id":"resp_1","created_at":1}}"#,
        r#"{"type":"response.output_item.added","output_index":0,"item":{"type":"function_call","id":"fc_1","call_id":"call_1","name":"shell"}}"#,
        r#"{"type":"response.function_call_arguments.delta","item_id":"fc_1","delta":"{}"}"#,
        r#"{"type":"response.output_item.done","output_index":0,"item":{"type":"function_call","id":"fc_1","call_id":"call_1","name":"shell","arguments":"{}"}}"#,
        r#"{"type":"response.output_text.delta","delta":"Hé"}"#,
        r#"{"type":"response.completed","response":{"usage":{"input_tokens":4,"output_tokens":2,"total_tokens":6}}}"#,
        r#"{"type":"response.failed","response":{"error":{"message":"no"}}}"#,
    ],
];

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as usize % n.max(1)
    }
}

/// Replaces random nodes with values of another type or an extreme size.
fn distort(v: &mut Value, r: &mut Rng) {
    if r.below(12) == 0 {
        *v = match r.below(13) {
            0 => Value::Null,
            1 => json!([]),
            2 => json!({}),
            3 => json!([null]),
            4 => json!(-1),
            5 => json!(u64::MAX),
            6 => json!(i64::MIN),
            7 => json!(1e300),
            8 => json!("é"),
            9 => json!("99999999999999999999"),
            10 => json!(true),
            11 => json!(["x", {"text": 5}]),
            _ => json!(0.5),
        };
        return;
    }
    match v {
        Value::Array(a) => a.iter_mut().for_each(|x| distort(x, r)),
        Value::Object(o) => o.values_mut().for_each(|x| distort(x, r)),
        _ => {}
    }
}

fn upstream(format: usize, r: &mut Rng) -> Vec<u8> {
    let events = EVENTS[if format == 5 { 2 } else { format }];
    let mut out = Vec::new();
    for _ in 0..1 + r.below(10) {
        let mut v = parse(events[r.below(events.len())]).unwrap();
        distort(&mut v, r);
        if format == 4 && r.below(3) > 0 {
            out.extend(format!("event: {}\n", jsval::js_string(&v["type"])).bytes());
        }
        out.extend((if format == 3 { "" } else { "data: " }).bytes());
        out.extend(stringify(&v).bytes());
        out.extend(b"\n\n");
    }
    if r.below(2) == 0 {
        out.extend(b"data: [DONE]\n\n");
    }
    // Raw damage: overwrite, cut and insert bytes.
    for _ in 0..r.below(4) {
        let at = r.below(out.len());
        match r.below(3) {
            0 => out[at] = r.below(256) as u8,
            1 => out.truncate(at + 1),
            _ => out.insert(at, b"\n\r\xff\xe2:"[r.below(5)]),
        }
    }
    out
}

fn names() -> ToolNames {
    let ns = Namespaced { namespace: "ns".into(), name: "exec".into(), kind: "custom".into() };
    ToolNames {
        names: [("up".to_string(), "Up".to_string())].into(),
        namespaces: [("ns__exec".to_string(), ns)].into(),
        custom: ["shell".to_string()].into(),
    }
}

/// All output of a stream whose upstream arrives in `size`-byte pieces.
fn run(bytes: &[u8], size: usize, target: &str, source: &str, with_names: bool) -> Vec<u8> {
    let mut t = SseTransform::new(StreamOptions {
        passthrough: target == source && target != "openai-responses",
        target_format: target.into(),
        source_format: source.into(),
        provider: "sensenova".into(),
        model: "m".into(),
        names: if with_names { names() } else { ToolNames::default() },
        body: Arc::new(json!({"messages": []})),
    });
    let mut out = Vec::new();
    for piece in bytes.chunks(size) {
        out.extend(t.push(piece));
    }
    out.extend(t.flush());
    assert!(t.take_summary().is_some() && t.is_terminal());
    out
}

#[test]
fn hostile_upstreams() {
    let _clock = jsval::env::freeze(7);
    let mut r = Rng(0x9E37_79B9_7F4A_7C15);
    for i in 0..4_000 {
        let format = r.below(6);
        let bytes = upstream(format, &mut r);
        let target = FORMATS[format];
        let source = ["openai", "claude", "openai-responses", target][r.below(4)];
        let with_names = i % 2 == 0;

        let whole = run(&bytes, bytes.len(), target, source, with_names);
        let split = run(&bytes, 1 + r.below(9), target, source, with_names);
        assert_eq!(String::from_utf8_lossy(&whole), String::from_utf8_lossy(&split), "{target} to {source}");

        // The client side of a stream: combo peek and /api/chat.
        let (mut a, mut b) = (Peek::default(), Peek::default());
        a.push(&whole);
        for piece in whole.chunks(5) {
            b.push(piece);
        }
        assert_eq!((a.end(), &a.finish_reason), (b.end(), &b.finish_reason));
        let mut o = OllamaTransform::new("m".into());
        o.push(&whole);
        o.flush();

        let _ = forced_sse_to_json(&bytes, "openai", "m", target, source, &names());
        let mut body = parse(EVENTS[r.below(5)][0]).unwrap();
        distort(&mut body, &mut r);
        let _ = non_streaming(body, "cline", target, source, &names());
    }
}
