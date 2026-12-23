use jsval::{Js, Value, json};
use rorchestrator_rtk::filters::{self, Filter};
use rorchestrator_rtk::*;
use parity::{Case, Outcome};

/// JS function name of every filter.
const FILTERS: [(&str, Filter); 14] = [
    ("gitDiff", Filter::GitDiff),
    ("gitStatus", Filter::GitStatus),
    ("gitLog", Filter::GitLog),
    ("grep", Filter::Grep),
    ("find", Filter::Find),
    ("ls", Filter::Ls),
    ("tree", Filter::Tree),
    ("dedupLog", Filter::DedupLog),
    ("smartTruncate", Filter::SmartTruncate),
    ("readNumbered", Filter::ReadNumbered),
    ("searchList", Filter::SearchList),
    ("buildOutput", Filter::BuildOutput),
    ("pytest", Filter::Pytest),
    ("goTest", Filter::GoTest),
];

fn filter_fn(f: Option<Filter>) -> Value {
    FILTERS.iter().find(|(_, x)| Some(*x) == f).map_or(Value::Null, |(name, _)| json!({ "$fn": name }))
}

fn stats_json(s: Option<Stats>) -> Value {
    s.map_or(Value::Null, |s| {
        let hits: Vec<Value> =
            s.hits.iter().map(|h| json!({"shape": h.shape, "filter": h.filter, "saved": h.saved})).collect();
        json!({"bytesBefore": s.bytes_before, "bytesAfter": s.bytes_after, "hits": hits})
    })
}

/// A filter call; the JS also takes `null`, which the Rust type rules out.
fn text(c: &Case, f: impl Fn(&str) -> String) -> Outcome {
    match c.opt_str(0) {
        Some(s) => c.ret(f(s)),
        None => c.skip("null or undefined text, which the Rust type rules out"),
    }
}

fn in_place(c: &Case, f: impl Fn(&mut Value) -> Value) -> Outcome {
    let mut body = c.arg(0).clone();
    let out = f(&mut body);
    c.ret(out).after(0, body)
}

#[test]
fn parity() {
    let suite = parity::Suite::new()
        .module("open-sse/rtk/index.js", |c| match c.f.as_str() {
            "compressMessages" => in_place(c, |b| stats_json(compress_messages(b, c.bool(1)))),
            "normalizeToolResult" => text(c, |s| normalize_tool_result(s).into_owned()),
            _ => {
                let a = c.arg(0);
                let n = |k: &str| a.at(k).as_u64().unwrap_or(0) as usize;
                let hits = a.at("hits").items().iter().map(|h| Hit {
                    shape: "",
                    filter: Box::leak(h.at("filter").text().to_string().into_boxed_str()),
                    saved: 0,
                });
                c.ret_opt(format_rtk_log(&Stats {
                    bytes_before: n("bytesBefore"),
                    bytes_after: n("bytesAfter"),
                    hits: hits.collect(),
                }))
            }
        })
        .module("open-sse/rtk/autodetect.js", |c| match c.f.as_str() {
            "autoDetectFilter" => c.ret(filter_fn(auto_detect_filter(c.str(0)))),
            _ => c.ret(filter_fn(detect_filter(c.str(0)))),
        })
        .module("open-sse/rtk/applyFilter.js", |c| {
            let name = c.arg(0).at("$fn");
            match FILTERS.iter().find(|(n, _)| name.eq_str(n)) {
                Some(_) if !c.arg(1).is_string() => c.skip("null text, which the Rust type rules out"),
                Some((_, f)) => c.ret(f.apply(c.str(1))),
                None => c.skip("not a filter: a stub from the JS test"),
            }
        })
        .module("open-sse/rtk/headroom.js", |c| {
            let sizes = |v: &Value| {
                let n = |k: &str| v.at(k).as_u64().unwrap_or(0) as usize;
                v.truthy().then(|| Sizes {
                    body: n("bodyBytes"),
                    messages: n("messageBytes"),
                    tool_schema: n("toolSchemaBytes"),
                    tool_history: n("toolHistoryBytes"),
                })
            };
            let diag = |v: &Value| Diagnostics {
                before: sizes(v.at("before")),
                after: sizes(v.at("after")),
                ..Default::default()
            };
            match c.f.as_str() {
                "formatHeadroomLog" => c.ret_opt(c.bool(0).then(|| format_headroom_log(c.arg(0)))),
                "formatHeadroomSizeLog" => c.ret(format_headroom_size_log(&diag(c.arg(0)))),
                _ => {
                    let ratio = if c.has_arg(2) { c.f64(2) } else { 0.05 };
                    c.ret(is_headroom_phantom_savings(c.arg(0), &diag(c.arg(1)), ratio))
                }
            }
        })
        .module("open-sse/rtk/systemInject.js", |c| {
            // The JS tests froze these two bodies to see that nothing throws.
            let frozen = [
                json!({"conversationState": {"history": [{"userInputMessage": {"content": "tail", "modelId": "m"}}]}}),
                json!({"systemInstruction": {"parts": [{"text": "a"}]}}),
            ];
            if c.mutated.is_empty() && frozen.contains(c.arg(0)) {
                return c.skip("frozen object in the JS test");
            }
            in_place(c, |b| {
                inject_system_prompt(b, c.str(1), c.str(2));
                Value::Null
            })
        })
        .module("open-sse/rtk/caveman.js", |c| {
            in_place(c, |b| {
                inject_caveman(b, c.str(1), c.str(2));
                Value::Null
            })
        })
        .module("open-sse/rtk/ponytail.js", |c| {
            in_place(c, |b| {
                inject_ponytail(b, c.str(1), c.str(2));
                Value::Null
            })
        })
        .module("open-sse/rtk/customPrompt.js", |c| {
            in_place(c, |b| inject_custom_prompt(b, c.str(1), c.str(2), c.arg(3)).into())
        })
        .module("open-sse/rtk/filters/goTest.js", |c| match c.f.as_str() {
            "isGoTestJson" => c.ret(filters::is_go_test_json(c.str(0))),
            _ => text(c, filters::go_test),
        });
    let max = |c: &Case, default: usize| if c.has_arg(1) { c.f64(1) as usize } else { default };
    suite
        .module("open-sse/rtk/filters/gitDiff.js", |c| text(c, |s| filters::git_diff(s, max(c, 500))))
        .module("open-sse/rtk/filters/gitLog.js", |c| text(c, |s| filters::git_log(s, max(c, 200))))
        .module("open-sse/rtk/filters/gitStatus.js", |c| text(c, filters::git_status))
        .module("open-sse/rtk/filters/grep.js", |c| text(c, filters::grep))
        .module("open-sse/rtk/filters/find.js", |c| text(c, filters::find))
        .module("open-sse/rtk/filters/ls.js", |c| text(c, filters::ls))
        .module("open-sse/rtk/filters/tree.js", |c| text(c, filters::tree))
        .module("open-sse/rtk/filters/searchList.js", |c| text(c, filters::search_list))
        .module("open-sse/rtk/filters/buildOutput.js", |c| text(c, filters::build_output))
        .module("open-sse/rtk/filters/dedupLog.js", |c| text(c, filters::dedup_log))
        .module("open-sse/rtk/filters/pytest.js", |c| text(c, filters::pytest))
        .module("open-sse/rtk/filters/smartTruncate.js", |c| text(c, filters::smart_truncate))
        .module("open-sse/rtk/filters/readNumbered.js", |c| text(c, filters::read_numbered))
        .run();
}

/// The JS stops half way through the body here; ours must not touch it.
#[test]
fn kiro_error_leaves_body_untouched() {
    let long = "same line\n".repeat(100);
    let result = json!({ "toolUseId": "t", "content": [{ "text": long }] });
    let body = |results: Value| {
        json!({ "conversationState": { "currentMessage": { "userInputMessage": {
            "content": "x", "userInputMessageContext": { "toolResults": results } } } } })
    };
    let mut broken = body(json!([result, null]));
    let before = broken.clone();
    assert!(compress_messages(&mut broken, true).is_none());
    assert_eq!(broken, before);
    assert_eq!(compress_messages(&mut body(json!([result])), true).map(|s| s.hits.len()), Some(1));
}
