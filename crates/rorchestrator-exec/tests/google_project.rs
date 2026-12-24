//! The project of a Google account: named by Google, or made for the account.

mod common;

use common::{Call, relay};
use jsval::{Js, Value, json, stringify};
use rorchestrator_exec::google_project::find;

fn answers(replies: &[(u16, Value)]) -> Vec<(u16, Vec<u8>)> {
    replies.iter().map(|(status, body)| (*status, stringify(body).into_bytes())).collect()
}

fn method(call: &Call) -> &str {
    assert_eq!(call.target, "https://cloudcode-pa.googleapis.com");
    call.path.strip_prefix("/v1internal:").unwrap()
}

#[tokio::test]
async fn the_project_google_names_is_taken() {
    for (project, provider) in [(json!("my-project"), "gemini-cli"), (json!({"id": " projects/my-project "}), "antigravity")] {
        let (proxy, calls) = relay(answers(&[(200, json!({"cloudaicompanionProject": project}))])).await;
        assert_eq!(find(provider, "named", &proxy).await.as_deref(), Some("my-project"));
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(method(&calls[0]), "loadcodeassist");
        // It asks under its own name and does not pass for an editor.
        assert!(calls[0].head.contains("authorization: bearer named") && calls[0].head.contains("user-agent: rorchestrator"));
        assert_eq!(calls[0].body.at("metadata").at("ideType"), "IDE_UNSPECIFIED");
    }
    let (proxy, calls) = relay(answers(&[(200, json!({}))])).await;
    assert_eq!(find("codex", "named", &proxy).await, None);
    assert_eq!(find("gemini-cli", "", &proxy).await, None);
    assert!(calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_account_without_a_project_is_set_up() {
    let tiers = json!([{"id": "paid"}, {"id": "free-tier", "isDefault": true}]);
    let (proxy, calls) = relay(answers(&[
        (200, json!({"cloudaicompanionProject": "default-cli-project", "allowedTiers": tiers})),
        (200, json!({"name": "operations/1", "done": false})),
        (200, json!({"done": true, "response": {"cloudaicompanionProject": {"id": "made-for-me"}}})),
    ])).await;
    // Several requests at once set it up only once.
    let (a, b) = tokio::join!(find("antigravity", "fresh", &proxy), find("antigravity", "fresh", &proxy));
    assert_eq!((a.as_deref(), b.as_deref()), (Some("made-for-me"), Some("made-for-me")));
    let calls = calls.lock().unwrap();
    assert_eq!(calls.iter().map(method).collect::<Vec<_>>(), ["loadcodeassist", "onboarduser", "onboarduser"]);
    assert_eq!(calls[1].body.at("tierId"), "free-tier");
}

#[tokio::test]
async fn an_account_with_nothing_is_left_alone_for_a_while() {
    // Refused, set up without a project, and set up with a name that means none.
    let none = json!({"done": true, "response": {"cloudaicompanionProject": "agy-sobi-project"}});
    for (token, replies, asked) in [
        ("ended", vec![(401, json!({}))], 1),
        ("refused", vec![(403, json!({"error": {"message": "no"}}))], 2),
        ("unnamed", vec![(200, json!({})), (200, json!({"done": true}))], 2),
        ("placeholder", vec![(200, json!({})), (200, none)], 2),
    ] {
        let (proxy, calls) = relay(answers(&replies)).await;
        for _ in 0..2 {
            assert_eq!(find("gemini-cli", token, &proxy).await, None, "{token}");
        }
        assert_eq!(calls.lock().unwrap().len(), asked, "{token}");
        assert!(calls.lock().unwrap().get(1).is_none_or(|c| c.body.at("tierId").eq_str("legacy-tier")), "{token}");
    }
}
