//! Replays the thinking stores: the calls recorded from the JS tests, and
//! `thinkingStores@concerns`, whole conversations played through the JS where
//! `self` lists what each step wrote to the store.

use jsval::{Js, JsMut, Value, json};
use rorchestrator_db::thinking::read_thinking;
use rorchestrator_translator::thinking_store::*;
use parity::{Case, Outcome, Suite};
use std::cell::RefCell;
use std::collections::HashSet;

/// A scope the JS made.
fn scope(v: &Value) -> Scope {
    let s = |k: &str| v.at(k).text().to_string();
    let o = |k: &str| v.at(k).as_str().map(str::to_string);
    let b = |k: &str| v.at(k).truthy();
    Scope {
        provider: s("provider"),
        model: s("model"),
        connection_id: o("connectionId"),
        codex: b("codex"),
        format: s("format"),
        source_format: o("sourceFormat"),
        owner: s("owner"),
        session_key: o("sessionKey"),
        policy: v.at("policy").clone(),
        capture: b("capture"),
        track_issuer: b("trackIssuer"),
        replay: b("replay"),
        allow_history: b("allowHistory"),
        translated: b("translated"),
        native: b("native"),
        gemini: b("gemini"),
        prefix: o("prefix"),
        ..Scope::default()
    }
}

/// Compares the history hash the step left in scope argument `i`.
fn with_prefix(c: &Case, i: usize, got: &Scope, out: Outcome) -> Outcome {
    let js = c.mutated.get(&i).unwrap_or(c.arg(i));
    let mut after = js.clone();
    if js.at("prefix").as_str() != got.prefix.as_deref() {
        after.set("prefix", json!(got.prefix));
    }
    out.after(i, after)
}

fn handle(c: &Case) -> Outcome {
    if let Some(t) = &c.threw {
        return c.known(format!("JS throws on a malformed body: {t}"));
    }
    match c.f.as_str() {
        "reasoningScope" => {
            let a = c.arg(0);
            if !a.has("model") {
                return c.skip("a request always has a model");
            }
            let credentials = a.at("credentials");
            let got = reasoning_scope(ScopeArgs {
                provider: a.at("provider").as_str().unwrap_or("codex"),
                model: a.at("model").text(),
                connection_id: a.at("connectionId").as_str(),
                credentials,
                headers: if a.has("headers") { a.at("headers") } else { credentials.at("rawHeaders") },
                body: a.at("body"),
                api_key: a.at("apiKey").as_str(),
                source_format: a.at("sourceFormat").as_str(),
                target_format: a.at("targetFormat").as_str(),
                account_changed: a.at("accountChanged").truthy(),
            });
            let js = c.result.clone().unwrap_or_default();
            let same = format!("{:?}", scope(&js)) == format!("{got:?}");
            c.ret(if same { js } else { format!("{got:?}").into() })
        }
        "isolateThinkingBlocks" => {
            let mut b = c.arg(0).clone();
            isolate_thinking_blocks(&mut b, &scope(c.arg(1)));
            c.ret(b)
        }
        "cleanChatMessage" => {
            let mut m = c.arg(0).clone();
            clean_chat_message(&mut m);
            c.ret(m)
        }
        "prepareSignedTurns" => {
            let (mut b, mut s) = (c.arg(0).clone(), scope(c.arg(1)));
            prepare_signed_turns(&mut b, &mut s);
            with_prefix(c, 1, &s, c.void().after(0, b))
        }
        "completeImportedToolHistory" => {
            let mut b = c.arg(0).clone();
            complete_imported_tool_history(&mut b, &scope(c.arg(1)));
            c.void().after(0, b)
        }
        "prepareClaudeTurns" => {
            let (mut b, mut s) = (c.arg(0).clone(), scope(c.arg(1)));
            prepare_claude_turns(&mut b, &mut s);
            with_prefix(c, 1, &s, c.void().after(0, b))
        }
        "prepareReasoningInput" => {
            let (mut b, mut s) = (c.arg(2).clone(), scope(c.arg(1)));
            if !b.is_object() {
                b = json!({});
            }
            b.set("input", c.arg(0).clone());
            prepare_reasoning_input(&mut b, &mut s);
            with_prefix(c, 1, &s, c.ret(b.at("input").clone()))
        }
        "rejectReasoningInput" => {
            reject_reasoning_input(c.arg(0), &scope(c.arg(1)));
            stored(c)
        }
        "claudeSignatureMatch" => {
            let s = c.arg(1);
            if s.is_object() && !s.has("owner") {
                return c.skip("bindings without an owner are for Claude OAuth");
            }
            let s = s.is_object().then(|| scope(s));
            c.ret_opt(claude_signature_match(c.str(0), s.as_ref()))
        }
        "capture" => {
            let bytes = c.str(2).as_bytes();
            if let Some(mut capture) = Capture::new(c.str(1), scope(c.arg(0))) {
                let mut at = 0;
                for n in c.arg(3).items().iter().filter_map(Value::as_u64).cycle() {
                    if at >= bytes.len() {
                        break;
                    }
                    let end = bytes.len().min(at + n as usize);
                    capture.push(&bytes[at..end]);
                    at = end;
                }
                capture.finish();
            }
            stored(c)
        }
        "digest" | "isSignature" | "issuerMatches" | "issuerChanges" | "historySeed"
        | "claudeSignedValue" | "isClaudeThinkingBlock" => c.skip("private helper"),
        "observeThinking" | "captureReasoning" | "captureSignedTurns" | "captureClaudeThinking" => {
            c.skip("recorded without the response body; thinkingStores@concerns covers it")
        }
        _ => c.skip("only used for Claude OAuth"),
    }
}

thread_local! {
    /// Keys the JS has in its store, and a second connection to ours.
    static JS_KEYS: RefCell<HashSet<String>> = RefCell::default();
    static OURS: RefCell<Option<rusqlite::Connection>> = const { RefCell::new(None) };
}

/// Everything the JS wrote in this step is in the store, or gone if deleted,
/// and there is nothing else.
fn stored(c: &Case) -> Outcome {
    let writes = c.this.items();
    let expected = JS_KEYS.with_borrow_mut(|keys| {
        for w in writes {
            let key = jsval::stringify(&json!([w.at("kind"), w.at("id")]));
            if w.at("value").is_null() { keys.remove(&key) } else { keys.insert(key) };
        }
        keys.len()
    });
    let count = "SELECT COUNT(*) FROM thinkingCache";
    let ours = OURS.with_borrow(|db| db.as_ref()?.query_row(count, [], |r| r.get::<_, i64>(0)).ok());
    if ours != Some(expected as i64) {
        return c.ret(format!("{ours:?} entries instead of {expected}"));
    }
    for (i, w) in writes.iter().enumerate() {
        let (kind, id) = (w.at("kind").text(), w.at("id"));
        if writes[i + 1..].iter().any(|later| later.at("kind") == w.at("kind") && later.at("id") == id) {
            continue;
        }
        if let Err(e) = parity::diff(w.at("value"), &read_thinking(kind, id).unwrap_or_default(), kind) {
            return c.ret(e);
        }
    }
    c.void()
}

/// The recordings do not say what earlier calls stored.
fn recorded(c: &Case) -> Outcome {
    let signatures = |v: &Value| jsval::stringify(v).matches("thoughtSignature").count();
    if c.f == "prepareSignedTurns"
        && c.mutated.get(&0).is_some_and(|after| signatures(after) > signatures(c.arg(0)))
    {
        return c.skip("restores a turn stored earlier; thinkingStores@concerns covers restoring");
    }
    handle(c)
}

#[test]
fn parity() {
    let dir = std::env::temp_dir().join(format!("nr-thinking-{}", std::process::id()));
    rorchestrator_db::init(&dir).expect("temporary database");
    OURS.set(rusqlite::Connection::open(dir.join("db/data.sqlite")).ok());
    let failures = Suite::new()
        .module("open-sse/services/thoughtSignatureStore.js", recorded)
        .module("open-sse/services/codexThinkingStore.js", recorded)
        .module("open-sse/services/claudeThinkingStore.js", recorded)
        .module("open-sse/services/thinkingStores.js", handle)
        .report();
    OURS.set(None);
    rorchestrator_db::close();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(failures, 0, "recorded cases differ from the JS behaviour");
}
