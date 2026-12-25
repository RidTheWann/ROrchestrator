//! Replays decisions of the real JS guard.

use http::{HeaderMap, HeaderName, HeaderValue};
use jsval::{Js, Value};
use rorchestrator_server::client_ip::{self, Client};
use rorchestrator_server::guard::{self, Decision};
use rorchestrator_server::path::{Resolved, resolve};
use std::collections::BTreeMap;
use std::io::Read;

struct Table {
    settings: Vec<Value>,
    cli: String,
    cases: Vec<Value>,
}

fn table() -> Table {
    let gz = std::fs::File::open(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/oracle/guard.jsonl.gz")).unwrap();
    let mut text = String::new();
    flate2::read::GzDecoder::new(gz).read_to_string(&mut text).unwrap();
    let mut lines = text.lines().map(|l| jsval::parse(l).unwrap());
    let head = lines.next().unwrap();
    Table { settings: head.at("settings").items().to_vec(), cli: head.at("cli").text().into(), cases: lines.collect() }
}

fn headers(h: &Value) -> HeaderMap {
    h.as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.parse::<HeaderName>().unwrap(), HeaderValue::from_str(v.text()).unwrap()))
        .collect()
}

/// The same steps as `entry`, with the outcome in the notation of the fixture.
fn rust_decision(t: &Table, path: &str, client: &Client, mut h: HeaderMap, settings: &Value) -> Value {
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    let route = match resolve(path) {
        Resolved::Path { route, .. } => route,
        Resolved::Redirect(to) => return Value::from(format!("308 {to}")),
        Resolved::Bad => return Value::from("400"),
    };
    let cli_token = client_ip::first(&h, "x-9r-cli-token").is_some_and(|x| x == t.cli);
    client_ip::sanitize(&mut h, cli_token);
    let session = cookie(&h).and_then(|token| rorchestrator_server::auth::verify_token(b"oracle-secret", &token)).is_some();
    let request = guard::Request { route: &route, query, headers: &h, client, session, cli_token, device: false };
    match guard::decide(&request, || Some(settings.clone()).filter(|s| !s.is_null()), |k| k == "sk-valid") {
        Decision::Allow => "next".into(),
        Decision::Redirect(to) => to.into(),
        Decision::Deny(status, message) => jsval::json!([status, message]),
    }
}

fn cookie(h: &HeaderMap) -> Option<String> {
    rorchestrator_server::auth::session_token(h)
}

#[test]
fn decides_like_the_js_guard() {
    let t = table();
    assert!(t.cases.len() > 20_000, "only {} cases", t.cases.len());
    let (mut wrong, mut stricter, mut closed) = (Vec::new(), BTreeMap::<String, usize>::new(), 0);
    for c in &t.cases {
        let [path, peer, h, si, ip, proxied, js, strict] = c.items() else { panic!("bad case") };
        let settings = &t.settings[si.as_u64().unwrap() as usize];
        let h = headers(h);
        let client = Client::new(peer.text().parse().unwrap(), &h);
        let local = client.is_local(&h) && client_ip::first(&h, "host").is_some_and(|host| client_ip::is_loopback_name(&host));
        let rust = rust_decision(&t, path.text(), &client, h, settings);
        if client.ip != ip.text() || Value::Bool(client.via_proxy) != *proxied {
            wrong.push(format!("client {client:?}: {c}"));
        }
        if rust == *js {
            continue;
        }
        // OAuth is never anonymous off-host, even with login disabled.
        // Configuration and host keys are also denied to remote sessions.
        if ((path.text() == "/api/oauth" || path.text().starts_with("/api/oauth/")) && rust == jsval::json!([401, "Unauthorized"])
            && (guard::HOST_KEY_PATHS.contains(&path.text()) || (!local && settings.at("requireLogin") == &Value::Bool(false))))
            || ((path.text() == "/api/cli-tools" || path.text().starts_with("/api/cli-tools/")) && rust == jsval::json!([403, "Local only: CLI token required"]))
        {
            closed += usize::from(guard::HOST_KEY_PATHS.contains(&path.text()));
            continue;
        }
        // Unusual spellings may be refused where the JS lets them through, never the reverse.
        if *strict == Value::Bool(false) && rust != "next" {
            *stricter.entry(format!("{} {}", path.text(), rust)).or_default() += 1;
            continue;
        }
        if *strict == Value::Bool(false) && resolves_to_public(path.text()) {
            continue;
        }
        wrong.push(format!("rust {rust}: {c}"));
    }
    println!("closed: {closed}");
    assert!(closed > 0, "no case for HOST_KEY_PATHS");
    for (what, n) in &stricter {
        println!("stricter: {what} ({n})");
    }
    assert!(wrong.is_empty(), "{} of {} differ, first:\n{}", wrong.len(), t.cases.len(), wrong[..wrong.len().min(20)].join("\n"));
}

/// `/api/auth/%6Cogin` is the public login route; the JS guard refuses the spelling.
fn resolves_to_public(path: &str) -> bool {
    matches!(resolve(path), Resolved::Path { route, .. } if route == "/api/auth/login")
}
