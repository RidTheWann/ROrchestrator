//! Replays signed SAML responses and what the JS says about them.

use base64::{Engine, prelude::BASE64_STANDARD};
use jsval::Js;
use rorchestrator_server::api::saml::check_response;
use std::io::Read;

#[test]
fn takes_what_the_js_takes_and_no_attack() {
    let path = std::env::var("SAML_VECTORS")
        .unwrap_or_else(|_| concat!(env!("CARGO_MANIFEST_DIR"), "/tests/oracle/saml.jsonl.gz").into());
    let mut text = String::new();
    flate2::read::GzDecoder::new(std::fs::File::open(path).unwrap()).read_to_string(&mut text).unwrap();
    let mut lines = text.lines().map(|l| jsval::parse(l).unwrap());
    let head = lines.next().unwrap();
    let now = head.at("now").as_i64().unwrap();
    let (mut logins, mut refused, mut wrong) = (0, 0, Vec::new());
    for case in lines {
        let encoded = match case.at("xml").as_str() {
            Some(xml) => BASE64_STANDARD.encode(xml),
            None => case.at("response").text().to_string(),
        };
        let got = check_response(
            &encoded,
            case.at("request").text(),
            case.at("settings"),
            head.at("acs").text(),
            now,
        );
        let (js, like_js) = (case.at("js"), case.at("want").eq_str("js"));
        let fine = match &got {
            Ok(user) => like_js && js.at("email") == &user.email && js.at("name") == &user.name,
            Err(e) => !like_js && (!case.at("sameText").truthy() || js.at("error").text() == e),
        };
        if got.is_ok() { logins += 1 } else { refused += 1 }
        if !fine {
            wrong.push(format!("{}\n    JS   {js}\n    Rust {got:?}", case.at("name").text()));
        }
    }
    println!("{logins} logins, {refused} refused");
    assert!(wrong.is_empty(), "{} differ:\n{}", wrong.len(), wrong.join("\n"));
    assert!(logins > 100 && refused > 100, "only {logins} logins and {refused} refusals");
}
