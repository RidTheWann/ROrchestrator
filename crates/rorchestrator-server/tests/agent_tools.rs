//! The coding agent over HTTP: tools that wait for a yes, undo, stop, MCP servers, skills
//! and prompt enhancement, with a scripted model and a server of our own.

mod common;

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::post};
use common::{Gateway, database, serve};
use http::Method;
use jsval::{Js, Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Requests that the model got.
type Seen = Arc<Mutex<Vec<Value>>>;

fn call(id: &str, name: &str, args: Value) -> Value {
    json!({"id": id, "type": "function", "function": {"name": name, "arguments": args.to_string()}})
}

/// The model: what it does next depends on the request and the results so far.
async fn model(State(seen): State<Seen>, Json(body): Json<Value>) -> Response {
    seen.lock().unwrap().push(body.clone());
    let messages = body.at("messages").items();
    let start = messages.iter().rposition(|m| m.at("role").eq_str("user") && m.at("content").is_string()).unwrap();
    let request = messages[start].at("content").text();
    let results: Vec<&str> = messages[start..].iter().filter(|m| m.at("role").eq_str("tool")).map(|m| m.at("content").text()).collect();
    let (text, calls) = if messages[0].at("content").text().starts_with("You turn a user's draft") {
        let better = "<kind>fix</kind><prompt>Fix `a.txt` so that it says \"bye\".</prompt><assumptions>\n- One line\n</assumptions><questions>\n- Where? | In a.txt\n</questions>";
        // The first try loses a word and makes up a file.
        let first = "<kind>fix</kind><prompt>Fix `src/none.ts`.</prompt>";
        (if request.contains("<answers>") { "<prompt>With \"bye\" in the answer</prompt>" } else if request.starts_with("Your version") { better } else { first }.to_string(), vec![])
    } else if request.starts_with("change") {
        match results.len() {
            0 => ("Looking.".into(), vec![call("1", "read_file", json!({"path": "a.txt"})), call("2", "update_plan", json!({"steps": [{"text": "Edit", "status": "active"}]}))]),
            2 => (String::new(), vec![call("3", "edit_file", json!({"path": "a.txt", "old_text": "hello", "new_text": "bye"}))]),
            3 => (String::new(), vec![call("4", "run_command", json!({"command": "echo ran-it", "why": "Check"}))]),
            4 => (String::new(), vec![call("5", "mcp__sums__add", json!({"a": 1, "b": 2}))]),
            _ => (format!("Done: {}", results.join(" | ")), vec![]),
        }
    } else if request.contains("Use this skill now") {
        ("skill was here".into(), vec![])
    } else if request == "shell" {
        // One command that cannot work in the shell of this computer, and one that fails there.
        let wrong = if cfg!(windows) { "ls -la; echo x" } else { "Get-ChildItem; echo x" };
        match results.len() {
            0 => (String::new(), vec![call("s1", "run_command", json!({"command": wrong, "why": "List"}))]),
            1 => (String::new(), vec![call("s0", "shell_guide", json!({"topic": "error-fixes"}))]),
            2 => (String::new(), vec![call("s2", "run_command", json!({"command": "echo externally-managed-environment; exit 1", "why": "Install"}))]),
            _ => (results.join(" | "), vec![]),
        }
    } else if request == "danger" {
        match results.len() {
            0 => (String::new(), vec![call("d1", "run_command", json!({"command": "rm -rf ./gone", "why": "Clean"}))]),
            1 => (String::new(), vec![call("d2", "read_file", json!({"path": ".env"}))]),
            _ => (results.join(" | "), vec![]),
        }
    } else if request == "wait" {
        match results.len() {
            0 => (String::new(), vec![call("9", "run_command", json!({"command": "echo never", "why": "Wait"}))]),
            _ => ("went on".into(), vec![]),
        }
    } else {
        (format!("plain, tools: {}", body.has("tools")), vec![])
    };
    let delta = |d: Value| format!("data: {}\n\n", json!({"choices": [{"index": 0, "delta": d}]}));
    let mut out = String::new();
    for piece in text.as_bytes().chunks(7) {
        out += &delta(json!({"content": String::from_utf8_lossy(piece)}));
    }
    for (i, c) in calls.iter().enumerate() {
        let mut c = c.clone();
        c["index"] = i.into();
        out += &delta(json!({"tool_calls": [c]}));
    }
    out += "data: [DONE]\n\n";
    ([("content-type", "text/event-stream")], out).into_response()
}

/// An MCP server with a session, that answers once with JSON and once with events.
async fn sums(headers: http::HeaderMap, Json(body): Json<Value>) -> Response {
    assert_eq!(headers["x-key"], "from-the-config");
    let answer = |result: Value| json!({"jsonrpc": "2.0", "id": body.at("id"), "result": result});
    match body.at("method").text() {
        "initialize" => ([("mcp-session-id", "s1")], Json(answer(json!({"protocolVersion": "2025-06-18", "capabilities": {}})))).into_response(),
        _ if headers.get("mcp-session-id").is_none_or(|s| s != "s1") => http::StatusCode::BAD_REQUEST.into_response(),
        "tools/list" => Json(answer(json!({"tools": [{"name": "add", "description": "Adds", "inputSchema": {"type": "object", "properties": {"a": {"type": "number"}}}}]}))).into_response(),
        "tools/call" => {
            let sum = body.at("params").at("arguments").at("a").as_i64().unwrap() + body.at("params").at("arguments").at("b").as_i64().unwrap();
            let event = answer(json!({"content": [{"type": "text", "text": format!("sum {sum}")}]}));
            ([("content-type", "text/event-stream")], format!("event: message\ndata: {{\"method\":\"notifications/x\"}}\n\nevent: message\ndata: {event}\n\n")).into_response()
        }
        _ => http::StatusCode::ACCEPTED.into_response(),
    }
}

struct Page {
    http: reqwest::Client,
    gateway: Gateway,
    thread: String,
    folder: PathBuf,
}

impl Page {
    async fn ask(&self, method: Method, path: &str, body: Value) -> (u16, Value) {
        let origin = self.gateway.url("");
        let req = self.http.request(method, self.gateway.url(path)).header("origin", origin).header("content-type", "application/json").body(body.to_string());
        let res = req.send().await.unwrap();
        (res.status().as_u16(), jsval::parse(&res.text().await.unwrap()).unwrap_or_default())
    }

    async fn send(&self, text: &str, mode: &str) -> (u16, Value) {
        let body = json!({"text": text, "model": "test/tiny", "mode": mode, "folder": self.folder});
        self.ask(Method::POST, &format!("/api/agent/threads/{}/send", self.thread), body).await
    }

    async fn answer(&self, call: &str, decision: &str) -> u16 {
        self.ask(Method::POST, &format!("/api/agent/threads/{}/answer", self.thread), json!({"call": call, "decision": decision})).await.0
    }

    /// The first event has the whole chat.
    async fn state(&self) -> Value {
        let mut res = self.http.get(self.gateway.url(&format!("/api/agent/threads/{}/events", self.thread))).send().await.unwrap();
        let mut text = String::new();
        while !text.contains("\n\n") {
            text += &String::from_utf8_lossy(&res.chunk().await.unwrap().unwrap());
        }
        jsval::parse(text.split("\n\n").next().unwrap().strip_prefix("data: ").unwrap()).unwrap()
    }

    /// Until `done` holds for the last item.
    async fn until(&self, done: impl Fn(&Value, &Value) -> bool) -> Vec<Value> {
        for _ in 0..200 {
            let all = self.state().await;
            let items = all.at("chat").at("items").items();
            if done(&all, items.last().unwrap_or(&Value::Null)) {
                return items.to_vec();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("{}", self.state().await);
    }

    async fn waiting(&self, id: &str) -> Value {
        self.until(|_, i| i.at("id").eq_str(id) && i.at("state").eq_str("waiting")).await.last().unwrap().clone()
    }

    async fn idle(&self) -> Vec<Value> {
        self.until(|all, _| !all.at("busy").truthy()).await
    }
}

async fn page(name: &str, local: [u8; 4]) -> (Page, Seen) {
    let dir = database(name);
    let seen = Seen::default();
    let base = format!("{}/v1", serve(Router::new().route("/v1/chat/completions", post(model)).with_state(seen.clone())).await);
    let node = "openai-compatible-chat-test";
    rorchestrator_db::nodes::create_provider_node(&json!({"id": node, "type": "openai-compatible", "name": "Test", "prefix": "test", "apiType": "chat", "baseUrl": base})).unwrap();
    common::account(json!({"provider": node, "authType": "apikey", "name": "t", "apiKey": "k", "isActive": true, "providerSpecificData": {"prefix": "test", "apiType": "chat", "baseUrl": base}}));
    let remote = serve(Router::new().route("/mcp", post(sums))).await;
    let folder = dir.join("work");
    let write = |path: &Path, text: &str| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write(&folder.join("a.txt"), "hello\n");
    write(&folder.join("AGENTS.md"), "Always be kind to a.txt.");
    write(&dir.join(".claude.json"), &json!({"mcpServers": {"sums": {"type": "http", "url": format!("{remote}/mcp"), "headers": {"X-Key": "from-the-config"}}}}).to_string());
    write(&dir.join(".agents/skills/tidy/SKILL.md"), "---\nname: tidy\ndescription: Tidies up\n---\nTidy like this.");
    let http = reqwest::Client::builder().no_proxy().local_address(std::net::IpAddr::from(local)).build().unwrap();
    (Page { http, gateway: Gateway::start(dir).await, thread: jsval::env::uuid(), folder }, seen)
}

#[tokio::test]
#[ignore = "started by the_agent_asks_before_it_changes_something: the database belongs to the process"]
async fn agent_child() {
    let (p, seen) = page("agent", [127, 0, 0, 1]).await;
    let file = p.folder.join("a.txt");
    let text = || std::fs::read_to_string(&file).unwrap();

    // What is installed, without values from the configuration. A server is off until it is switched on.
    let (_, all) = p.ask(Method::GET, "/api/agent/extensions", Value::Null).await;
    let named = |kind: &str, name: &str| all.at(kind).items().iter().find(|e| e.at("name").eq_str(name)).unwrap_or_else(|| panic!("{all}")).clone();
    assert!(named("skills", "tidy").at("on").truthy());
    // The help with the shell is a part of the agent, not something that is installed.
    assert!(!all.to_string().to_lowercase().contains("rgecosystem"), "{all}");
    let server = all.at("servers").nth(0);
    assert_eq!((server.at("name"), server.at("on"), server.at("status").at("state")), (&json!("sums"), &json!(false), &json!("off")));
    assert!(!all.to_string().contains("from-the-config"));
    let on = json!({"kind": "servers", "id": server.at("id"), "on": true});
    assert_eq!(p.ask(Method::POST, "/api/agent/extensions", on).await.0, 200);

    // Each step that changes something waits, and shows what it would do.
    assert_eq!(p.send("change a", "ask").await.0, 200);
    let edit = p.waiting("3").await;
    assert_eq!(edit.at("diff").at("hunks").nth(0).at("lines"), &json!(["-hello", "+bye"]));
    assert_eq!(text(), "hello\n");
    assert_eq!(p.answer("3", "once").await, 200);
    let run = p.waiting("4").await;
    assert_eq!((text().as_str(), run.at("args").at("command").text()), ("bye\n", "echo ran-it"));
    assert_eq!(p.answer("3", "once").await, 400);
    assert_eq!(p.answer("4", "once").await, 200);
    assert!(p.waiting("5").await.at("tool").eq_str("add"));
    p.answer("5", "always").await;
    let items = p.idle().await;
    let last = items.last().unwrap().at("text").text();
    assert!(last.contains("1\thello") && last.contains("Changed (+1 −1)") && last.contains("ran-it") && last.contains("sum 3"), "{last}");
    assert!(items.iter().any(|i| i.at("type").eq_str("plan")));
    {
        let seen = seen.lock().unwrap();
        let first = &seen[0];
        let system = first.at("messages").nth(0).at("content").text();
        assert!(system.contains("Always be kind to a.txt.") && system.contains("- tidy: Tidies up"), "{system}");
        assert!(system.contains("Facts about this machine") && system.contains("\nrun_command: runs "), "{system}");
        let names: Vec<&str> = first.at("tools").items().iter().map(|t| t.at("function").at("name").text()).collect();
        assert!(names.contains(&"run_command") && names.contains(&"shell_guide") && names.contains(&"mcp__sums__add"), "{names:?}");
    }

    // A later change by the user is not overwritten by undo.
    let turn = items.iter().position(|i| i.at("type").eq_str("user")).unwrap();
    let undo = format!("/api/agent/threads/{}/undo", p.thread);
    std::fs::write(&file, "mine").unwrap();
    let (status, problem) = p.ask(Method::POST, &undo, json!({"turn": turn})).await;
    assert!(status == 400 && problem.at("error").text().contains("a.txt has changed since"), "{problem}");
    std::fs::write(&file, "bye\n").unwrap();
    assert_eq!(p.ask(Method::POST, &undo, json!({"turn": turn})).await.0, 200);
    assert_eq!(text(), "hello\n");

    // "Always" was for that tool in this chat. Plan mode has no tools that change anything.
    seen.lock().unwrap().clear();
    p.send("anything", "plan").await;
    p.idle().await;
    let tools = seen.lock().unwrap()[0].at("tools").clone();
    assert!(!tools.to_string().contains("edit_file") && tools.to_string().contains("read_file"));

    // A command that does not fit the shell is turned back before the user is asked, and an
    // error that comes from the computer is explained. Both end when the setting is off.
    p.send("shell", "ask").await;
    p.waiting("s2").await;
    p.answer("s2", "once").await;
    let items = p.idle().await;
    let first = items.iter().find(|i| i.at("id").eq_str("s1")).unwrap();
    assert!(first.at("state").eq_str("denied") && first.at("unfit").truthy() && first.at("output").text().starts_with("Not run: "), "{first}");
    let said = items.last().unwrap().at("text").text();
    assert!(said.contains("Send the corrected command") && said.contains("# From error message to fix") && said.contains("(Exit code 1)\n\nAbout that error: "), "{said}");
    rorchestrator_db::settings::update_settings(&json!({"rgecosystemEnabled": false})).unwrap();
    seen.lock().unwrap().clear();
    p.send("shell", "ask").await;
    p.waiting("s1").await;
    p.answer("s1", "deny").await;
    p.waiting("s2").await;
    p.answer("s2", "once").await;
    assert!(!p.idle().await.last().unwrap().at("text").text().contains("About that error"));
    let first = seen.lock().unwrap()[0].clone();
    assert!(!first.at("messages").nth(0).to_string().contains("Facts about this machine") && !first.at("tools").to_string().contains("shell_guide"));

    // Stop while it waits; the next message still gets a valid conversation.
    p.send("wait", "ask").await;
    p.waiting("9").await;
    assert_eq!(p.ask(Method::POST, &format!("/api/agent/threads/{}/stop", p.thread), json!({})).await.0, 200);
    let items = p.idle().await;
    assert!(items.iter().any(|i| i.at("id").eq_str("9") && i.at("state").eq_str("stopped")));
    p.send("wait", "ask").await;
    p.waiting("9").await;
    p.answer("9", "deny").await;
    assert_eq!(p.idle().await.last().unwrap().at("text"), "went on");
    let sent = seen.lock().unwrap().last().unwrap().at("messages").items().to_vec();
    let calls = sent.iter().map(|m| m.at("tool_calls").items().len()).sum::<usize>();
    assert_eq!(calls, sent.iter().filter(|m| m.at("role").eq_str("tool")).count());
    assert!(sent.last().unwrap().at("content").text().contains("said no"));

    // A skill by name, and the files next to it from then on.
    p.send("/tidy the shelf", "ask").await;
    assert_eq!(p.idle().await.last().unwrap().at("text"), "skill was here");
    let sent = seen.lock().unwrap().last().unwrap().at("messages").last().at("content").text().to_string();
    assert!(sent.contains("Tidy like this.") && sent.contains("From the user: the shelf"), "{sent}");

    // The rewritten prompt is checked against the draft and the folder.
    let draft = json!({"text": "fix a.txt to say \"bye\"", "model": "test/tiny", "folder": p.folder, "thread": p.thread});
    let (status, better) = p.ask(Method::POST, "/api/agent/enhance", draft).await;
    assert_eq!(status, 200, "{better}");
    assert_eq!(better.at("prompt"), "Fix `a.txt` so that it says \"bye\".");
    assert_eq!((better.at("lost"), better.at("unknown"), better.at("questions").nth(0).at("answer")), (&json!([]), &json!([]), &json!("In a.txt")));
    let again = json!({"text": better.at("prompt"), "original": "say \"bye\"", "model": "test/tiny", "answers": [{"question": "Where?", "answer": "There"}]});
    assert_eq!(p.ask(Method::POST, "/api/agent/enhance", again).await.1.at("prompt"), "With \"bye\" in the answer");

    // Full access asks before what is hard to undo. Ultra access asks for nothing, and lets go what
    // waits already. An answer to a step that is not there any more counts for no other step.
    let gone = p.folder.join("gone");
    std::fs::create_dir_all(&gone).unwrap();
    std::fs::write(p.folder.join(".env"), "KEY=1").unwrap();
    p.send("danger", "auto").await;
    p.waiting("d1").await;
    let answer = format!("/api/agent/threads/{}/answer", p.thread);
    assert_eq!(p.ask(Method::POST, &answer, json!({"call": "d1", "item": 0, "decision": "once"})).await.0, 400);
    assert!(gone.is_dir());
    let chat = format!("/api/agent/threads/{}", p.thread);
    assert_eq!(p.ask(Method::POST, &chat, json!({"mode": "edits"})).await.0, 200);
    p.waiting("d1").await;
    assert_eq!(p.ask(Method::POST, &chat, json!({"mode": "ultra"})).await.0, 200);
    let items = p.idle().await;
    assert!(!gone.exists() && items.last().unwrap().at("text").text().contains("KEY=1"), "{:?}", items.last());

    // A message is changed: the answers after it are gone for the model too, and the files are back.
    let before = p.idle().await.len();
    p.send("change it", "ultra").await;
    let items = p.idle().await;
    assert_eq!((text().as_str(), items[before].at("text").text()), ("bye\n", "change it"));
    let send = format!("/api/agent/threads/{}/send", p.thread);
    let body = |put_back: bool| json!({"text": "say more", "model": "test/tiny", "mode": "ask", "folder": p.folder, "instead": before, "putBack": put_back});
    std::fs::write(&file, "mine").unwrap();
    let (status, problem) = p.ask(Method::POST, &send, body(true)).await;
    assert!(status == 400 && problem.at("error").text().contains("a.txt has changed since"), "{problem}");
    assert_eq!((p.idle().await.len(), text().as_str()), (items.len(), "mine"));
    std::fs::write(&file, "bye\n").unwrap();
    assert_eq!(p.ask(Method::POST, &send, body(true)).await.0, 200);
    let items = p.idle().await;
    assert_eq!((items.len(), items[before].at("text").text(), text().as_str()), (before + 2, "say more", "hello\n"));
    let sent = seen.lock().unwrap().last().unwrap().at("messages").to_string();
    assert!(sent.contains("say more") && sent.contains("KEY=1") && !sent.contains("change it"), "{sent}");

    // Back to before a message, which the page gets to change it. Files stay unless they are asked for.
    p.send("change once more", "ultra").await;
    let turn = p.idle().await.iter().rposition(|i| i.at("type").eq_str("user")).unwrap();
    let rewind = format!("/api/agent/threads/{}/rewind", p.thread);
    assert_eq!(p.ask(Method::POST, &rewind, json!({"turn": turn + 1})).await.0, 400);
    let (status, old) = p.ask(Method::POST, &rewind, json!({"turn": turn, "files": false})).await;
    assert_eq!((status, old.at("text").text(), old.at("restored")), (200, "change once more", &json!(0)));
    assert_eq!((p.idle().await.len(), text().as_str()), (turn, "bye\n"));
    std::fs::write(&file, "hello\n").unwrap();

    // Other pages, also those of other programs on this computer.
    for origin in ["https://evil.example", "http://127.0.0.1:1"] {
        for path in ["send", "rewind"] {
            let res = p.http.post(p.gateway.url(&format!("/api/agent/threads/{}/{path}", p.thread))).header("origin", origin).body("{}").send().await.unwrap();
            assert_eq!(res.status(), 403, "{origin} {path}");
        }
    }
    let rebound = p.http.get(p.gateway.url("/api/agent/folders")).header("host", "evil.example").send().await.unwrap();
    assert_eq!(rebound.status(), 403);

    // The chat is on disk, and gone after it is deleted.
    let (_, list) = p.ask(Method::GET, "/api/agent/threads", Value::Null).await;
    assert_eq!(list.at("threads").nth(0).at("title"), "change a");
    p.ask(Method::DELETE, &format!("/api/agent/threads/{}", p.thread), Value::Null).await;
    assert_eq!(p.ask(Method::GET, "/api/agent/threads", Value::Null).await.1, json!({"threads": []}));
}

#[tokio::test]
#[ignore = "started by another_computer_gets_a_plain_chat: the database belongs to the process"]
async fn remote_child() {
    let (mut p, seen) = page("agent-remote", [127, 0, 0, 2]).await;
    let cookie = format!("ror_agent_session={}", jsval::env::uuid());
    let headers = [(http::header::COOKIE, cookie.parse().unwrap())].into_iter().collect();
    p.http = reqwest::Client::builder().no_proxy().local_address(std::net::IpAddr::from([127, 0, 0, 2])).default_headers(headers).build().unwrap();
    assert_eq!(p.send("hello", "auto").await.0, 200);
    assert_eq!(p.idle().await.last().unwrap().at("text"), "plain, tools: false");
    assert!(!seen.lock().unwrap()[0].to_string().contains("be kind"));
    // Going back works there as well, but never touches a file.
    let rewind = format!("/api/agent/threads/{}/rewind", p.thread);
    let (status, old) = p.ask(Method::POST, &rewind, json!({"turn": 0, "files": true})).await;
    assert_eq!((status, old.at("text").text(), old.at("restored")), (200, "hello", &json!(0)));
    assert!(p.idle().await.is_empty());
    for path in ["/api/agent/folders", "/api/agent/extensions", "/api/agent/files?folder=x"] {
        assert_eq!(p.ask(Method::GET, path, Value::Null).await.0, 403, "{path}");
    }
}

/// Runs an ignored test of this file in a process of its own.
fn child(name: &str) {
    let out = std::process::Command::new(std::env::current_exe().unwrap()).args([name, "--exact", "--ignored", "--nocapture"]).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success() && text.contains("1 passed"), "{text}");
}

#[test]
fn the_agent_asks_before_it_changes_something() {
    child("agent_child");
}

#[test]
fn another_computer_gets_a_plain_chat() {
    child("remote_child");
}
