//! How the limits of a Kiro or CodeBuddy account are asked for.

mod common;

use common::relay;
use jsval::{Js, Value, json, stringify};
use rorchestrator_exec::usage::get_usage;

const NO: (u16, &str) = (403, r#"{"message":"private detail"}"#);

fn answers(replies: &[(u16, &str)]) -> Vec<(u16, Vec<u8>)> {
    replies.iter().map(|(status, body)| (*status, body.as_bytes().to_vec())).collect()
}

fn kiro(data: Value) -> Value {
    json!({"provider": "kiro", "authType": "oauth", "accessToken": "token", "providerSpecificData": data})
}

#[tokio::test]
async fn kiro_is_asked_in_three_ways() {
    let limits = json!({"usageBreakdownList": [{"resourceType": "CREDIT", "currentUsageWithPrecision": 4, "usageLimitWithPrecision": 10}]});
    let (proxy, calls) = relay(answers(&[NO, (500, ""), (200, &stringify(&limits))])).await;
    let own = "arn:aws:codewhisperer:eu-central-1:1:profile/A";
    let found = get_usage(&kiro(json!({"authMethod": "idc", "profileArn": own})), &proxy, false).await.unwrap();
    assert_eq!(found.at("quotas").at("credit").at("remaining"), 6, "{found}");

    let calls = calls.lock().unwrap();
    let ways: Vec<(&str, &str)> = calls.iter().map(|c| (c.target.as_str(), c.path.as_str())).collect();
    let arn = "arn%3aaws%3acodewhisperer%3aeu-central-1%3a1%3aprofile%2fa";
    assert_eq!(ways, [
        ("https://codewhisperer.us-east-1.amazonaws.com", "/getusagelimits?origin=ai_editor&resourcetype=agentic_request"),
        ("https://codewhisperer.us-east-1.amazonaws.com", "/"),
        ("https://q.eu-central-1.amazonaws.com", &format!("/getusagelimits?origin=ai_editor&resourcetype=agentic_request&profilearn={arn}")),
    ]);
    assert!(calls[1].head.starts_with("post ") && calls[1].head.contains("x-amz-target: amazoncodewhispererservice.getusagelimits"));
    assert!(calls[1].head.contains("content-type: application/x-amz-json-1.0"));
    assert_eq!(calls[1].body, json!({"origin": "AI_EDITOR", "resourceType": "AGENTIC_REQUEST", "profileArn": own}));
    assert!(calls.iter().all(|c| c.head.contains("authorization: bearer token") && c.head.contains("user-agent: aws-sdk-js/1.0.0") && c.head.contains("api/codewhispererruntime#1.0.0") && c.head.contains("x-amz-user-agent: aws-sdk-js/1.0.0 kiroide-1.4.154-")));
}

#[tokio::test]
async fn a_refusal_of_kiro_is_told_without_its_words() {
    // Only a 401 leads to a new token.
    for (replies, told) in [([NO, (401, ""), NO], "Unauthorized (401)"), ([NO, NO, NO], "Quota request failed (HTTP 403)")] {
        let (proxy, calls) = relay(answers(&replies)).await;
        let found = get_usage(&kiro(json!({"authMethod": "idc"})), &proxy, false).await.unwrap();
        assert_eq!(found, json!({"message": told}));
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 3);
        // The shared profile belongs to other accounts.
        assert!(!calls[1].body.has("profileArn") && !calls[2].path.contains("profilearn"));
    }
}

#[tokio::test]
async fn codebuddy_keys_have_limits_too() {
    let pack = json!({"CycleStartTime": 1_797_000_000_000_i64, "CycleEndTime": 1_800_000_000_000_i64, "DeductionEndTime": 1_810_000_000_000_i64,
        "CycleCapacityUsed": 2, "CycleCapacitySize": 20});
    let answer = stringify(&json!({"code": 0, "data": {"Response": {"Data": {"Accounts": [pack]}}}}));
    for (provider, host) in [("codebuddy-cn", "https://copilot.tencent.com"), ("codebuddy-intl", "https://www.codebuddy.ai")] {
        let (proxy, calls) = relay(answers(&[(200, &answer)])).await;
        let account = json!({"provider": provider, "authType": "apikey", "apiKey": "key"});
        let found = get_usage(&account, &proxy, false).await.unwrap();
        assert_eq!(found.at("quotas").at("Monthly").at("remaining"), 18, "{found}");
        let calls = calls.lock().unwrap();
        assert_eq!(calls[0].target, host);
        assert!(calls[0].head.contains("authorization: bearer key"));
    }
}
