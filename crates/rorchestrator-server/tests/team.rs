//! The team of an orchestrator combo in Agent Chat, with a provider that plays the lead and the
//! members.

mod common;

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::post};
use common::Chat;
use http::StatusCode;
use jsval::{Js, Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;

type Seen = Arc<Mutex<Vec<Value>>>;

fn call(name: &str, args: Value) -> Value {
    json!({"type": "function", "function": {"name": name, "arguments": args.to_string()}})
}

fn text(message: &Value) -> &str {
    message.at("content").text()
}

/// The lead does what the request says. Members are named after what they do.
async fn model(State(seen): State<Seen>, Json(body): Json<Value>) -> Response {
    seen.lock().unwrap().push(body.clone());
    let (name, messages) = (body.at("model").text(), body.at("messages").items());
    let results: Vec<&str> = messages.iter().filter(|m| m.at("role").eq_str("tool")).map(text).collect();
    let asked = messages.iter().find(|m| m.at("role").eq_str("user")).map(text).unwrap_or_default();
    let task = |worker: usize, title: &str, after: &[usize]| json!({"worker": worker, "title": title, "task": format!("{title} thoroughly"), "after": after});
    let give = |tasks: Vec<Value>| Err(vec![call("delegate", json!({"tasks": tasks}))]);
    let answer: Result<String, Vec<Value>> = match (name, asked, results.len()) {
        ("lead", "big", 0) => give(vec![task(1, "Look", &[]), task(3, "Weigh", &[1]), task(2, "Fail", &[])]),
        // Not good enough yet.
        ("lead", "big", 1) => give(vec![task(3, "Look again", &[])]),
        ("lead", "endless", _) if !results.iter().any(|r| r.contains("at most 24")) => give((0..8).map(|n| task(3, &format!("Part {n}"), &[])).collect()),
        ("lead", "slow", 0) => give(vec![task(4, "Wait", &[]), task(4, "Wait more", &[1])]),
        ("lead", _, _) => Ok("the answer".into()),
        ("reader", _, 0) => Err(vec![call("read_file", json!({"path": "a.txt"})), call("read_file", json!({"path": ".env"})), call("write_file", json!({"path": "b.txt", "content": "x"}))]),
        ("reader", ..) => Ok(format!("The reader has seen: {}", results.join(" | "))),
        ("bad", ..) => return (StatusCode::BAD_REQUEST, Json(json!({"error": {"message": "no"}}))).into_response(),
        ("slow", ..) => {
            tokio::time::sleep(Duration::from_secs(20)).await;
            Ok("late".into())
        }
        _ => Ok(format!("{name} is done")),
    };
    let (delta, finish) = match answer {
        Ok(text) => (json!({"role": "assistant", "content": text}), "stop"),
        Err(mut calls) => {
            for (n, c) in calls.iter_mut().enumerate() {
                c["index"] = n.into();
                c["id"] = format!("{name}-{}-{n}", results.len()).into();
            }
            (json!({"role": "assistant", "tool_calls": calls}), "tool_calls")
        }
    };
    let chunk = |delta: Value, finish: Value| format!("data: {}\n\n", json!({"id": "x", "object": "chat.completion.chunk", "model": name, "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]}));
    ([("content-type", "text/event-stream")], chunk(delta, Value::Null) + &chunk(json!({}), finish.into()) + "data: [DONE]\n\n").into_response()
}

async fn start(name: &str) -> (Chat, Seen) {
    let seen = Seen::default();
    let team: &[&str] = &["test/lead", "test/reader", "test/bad", "test/helper", "test/slow"];
    let chat = Chat::start(name, Router::new().route("/v1/chat/completions", post(model)).with_state(seen.clone()), &[("team", team, "orchestrator"), ("row", team, "")]).await;
    std::fs::write(chat.folder.join("a.txt"), "the cause is in line 7").unwrap();
    std::fs::write(chat.folder.join(".env"), "KEY=hunter2").unwrap();
    std::fs::write(chat.folder.join("AGENTS.md"), "Use tabs.").unwrap();
    (chat, seen)
}

fn tools(body: &Value) -> Vec<&str> {
    body.at("tools").items().iter().map(|t| t.at("function").at("name").text()).collect()
}

fn by<'a>(seen: &'a [Value], model: &str) -> Vec<&'a Value> {
    seen.iter().filter(|b| b.at("model").eq_str(model)).collect()
}

fn teams(chat: &Value) -> Vec<&Value> {
    chat.at("items").items().iter().filter(|i| i.at("name").eq_str("delegate")).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_lead_hands_out_parts_and_the_members_only_read() {
    let (p, seen) = start("team-parts").await;
    // Also in the mode that asks for nothing.
    let chat = p.say("00000000-0000-4000-8000-000000000001", "team", "ultra", "big").await;
    assert_eq!(chat.at("items").last().at("text").text(), "the answer", "{chat}");
    let seen = std::mem::take(&mut *seen.lock().unwrap());

    let lead = by(&seen, "lead");
    assert_eq!(lead.len(), 3, "nobody else plans");
    let tool = lead[0].at("tools").items().iter().find(|t| t.at("function").at("name").eq_str("delegate")).unwrap();
    assert!(tool.at("function").at("description").text().contains("1. test/reader: holds 200k tokens"), "{tool}");

    for member in seen.iter().filter(|b| !b.at("model").eq_str("lead")) {
        let mut can = tools(member);
        can.sort();
        assert_eq!(can, ["find_files", "read_file", "search"]);
        let intro = text(member.at("messages").nth(0));
        assert!(intro.contains("You are a member of a team") && intro.contains("Use tabs."), "{intro}");
        assert!(text(member.at("messages").nth(1)).contains("big"));
    }
    // The file with the key went to nobody, and nothing was written.
    assert!(!seen.iter().any(|b| b.to_string().contains("hunter2")));
    assert!(!p.folder.join("b.txt").exists());

    // The second part has waited for the first.
    let helper = by(&seen, "helper");
    let weigh = helper.iter().find(|b| text(b.at("messages").nth(1)).contains("Your part: Weigh")).unwrap();
    assert!(text(weigh.at("messages").nth(1)).contains("the cause is in line 7"), "{weigh}");
    let report = text(lead[1].at("messages").last());
    assert!(report.contains("# 1. Look (test/reader)") && report.contains("line 7") && report.contains("cannot read it"), "{report}");

    let items = teams(&chat);
    let rows: Vec<(&str, &str)> = items.iter().flat_map(|i| i.at("team").items()).map(|r| (r.at("title").text(), r.at("state").text())).collect();
    assert_eq!(rows, [("Look", "done"), ("Weigh", "done"), ("Fail", "done"), ("Look again", "done")]);
    let first = items[0].at("team");
    assert_eq!((first.nth(0).at("steps").as_i64(), first.nth(0).at("by").text()), (Some(3), "test/reader"));
    // Another member has taken the part of the one that failed, and the user can see who.
    assert_eq!(first.nth(2).at("by").text(), "test/helper");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_team_has_limits_and_can_be_stopped() {
    let (p, seen) = start("team-limits").await;
    // A simple question is one request, and other combos have no team.
    for combo in ["team", "row"] {
        seen.lock().unwrap().clear();
        p.say(if combo == "team" { "00000000-0000-4000-8000-000000000002" } else { "00000000-0000-4000-8000-000000000003" }, combo, "ask", "simple").await;
        let seen = seen.lock().unwrap();
        assert_eq!((seen.len(), tools(&seen[0]).contains(&"delegate")), (1, combo == "team"), "{combo}");
    }

    seen.lock().unwrap().clear();
    let chat = p.say("00000000-0000-4000-8000-000000000004", "team", "ask", "endless").await;
    assert_eq!(chat.at("items").last().at("text").text(), "the answer");
    assert_eq!(by(&seen.lock().unwrap(), "helper").len(), 24);

    let id = "00000000-0000-4000-8000-000000000005";
    seen.lock().unwrap().clear();
    p.send(id, "team", "ask", "slow").await;
    p.until(id, |all| !by(&seen.lock().unwrap(), "slow").is_empty() && all.at("chat").at("items").last().at("team").nth(0).at("state").eq_str("running")).await;
    p.post(&format!("/api/agent/threads/{id}/stop"), json!({})).await;
    let chat = p.rest(id).await;
    assert_eq!(teams(&chat)[0].at("state").text(), "stopped", "{chat}");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(seen.lock().unwrap().len(), 2, "nobody works on");
}
