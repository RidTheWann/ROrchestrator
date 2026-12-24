//! The page of a service: adding accounts, changing them, and signing in. As a browser without
//! scripts sends the forms.

mod common;

use common::{Gateway, account, database};
use jsval::{Js, Value, json};

const PROVIDERS: &str = "/dashboard/providers";

async fn accounts(gateway: &Gateway, provider: &str) -> Vec<Value> {
    let (_, all) = gateway.json("/api/providers", None).await;
    all.at("connections").items().iter().filter(|a| a.at("provider").eq_str(provider)).cloned().collect()
}

/// One after the other: the database belongs to the process.
#[tokio::test]
async fn account_pages() {
    accounts_are_added_changed_and_told_apart().await;
    a_custom_provider_can_be_changed().await;
    a_sign_in_can_be_finished_by_hand().await;
}

async fn accounts_are_added_changed_and_told_apart() {
    let dir = database("account-pages");
    let far = jsval::env::now_ms() + 3_600_000;
    let resting = account(json!({"provider": "mistral", "authType": "apikey", "name": "resting", "apiKey": "a", "isActive": true}));
    rorchestrator_db::connections::update_provider_connection(&resting, &json!({"testStatus": "unavailable", "modelLock_x": jsval::date::iso(far)})).unwrap();
    account(json!({"provider": "mistral", "authType": "apikey", "name": "broken", "apiKey": "b", "isActive": true, "testStatus": "error", "lastError": "no <money>"}));
    let g = Gateway::start(dir).await;
    let form = async |provider: &str, body: &str| g.submit(&format!("{PROVIDERS}/{provider}"), body).await;

    // How each one is doing, and what the service says about its keys.
    let (_, page) = g.ask("/dashboard/providers/mistral", None).await;
    assert!(page.contains(r#"data-state="wait""#) && page.contains("Has a break for 60 min"), "{page}");
    assert!(page.contains(r#"data-state="bad""#) && page.contains("no &lt;money&gt;") && page.contains(">Get a key</a>"), "{page}");
    let (_, list) = g.ask(&format!("{PROVIDERS}?q=mistral"), None).await;
    assert!(list.contains("2 connected · 1 with a problem"), "{list}");

    // A service that needs more than a key asks for it.
    let (status, page) = form("azure", "action=account&id=azure&name=a&apiKey=k&azureEndpoint=http://x&deployment=d").await;
    assert!(status == 400 && page.contains("begins with https://"), "{page}");
    assert_eq!(form("azure", "action=account&id=azure&name=a&apiKey=k&unchecked=on&azureEndpoint=https://x.openai.azure.com&deployments=one%0Atwo").await.0, 200);
    let azure = accounts(&g, "azure").await;
    let data = azure[0].at("providerSpecificData");
    assert_eq!((data.at("deploymentMode"), data.at("enabledModels")), (&json!("pool"), &json!(["one", "two"])), "{data}");
    let edit = format!("action=edit-account&id={}&name=a&priority=1&azureEndpoint=https://y.openai.azure.com&deployment=only", azure[0].at("id").text());
    assert_eq!(form("azure", &edit).await.0, 200);
    let data = accounts(&g, "azure").await[0].at("providerSpecificData").clone();
    assert_eq!((data.at("azureEndpoint").text(), data.at("deploymentMode").text()), ("https://y.openai.azure.com", "fixed"));
    assert_eq!(form("cloudflare-ai", "action=account&id=cloudflare-ai&name=c&apiKey=k&unchecked=on").await.0, 400);
    assert_eq!(form("xiaomi-tokenplan", "action=account&id=xiaomi-tokenplan&name=x&apiKey=k&unchecked=on&region=cn").await.0, 200);
    assert_eq!(accounts(&g, "xiaomi-tokenplan").await[0].at("providerSpecificData").at("region"), &json!("cn"));

    // Many at once, with and without a name.
    let (_, page) = form("groq", "action=add-keys&id=groq&keys=work%7Cgsk-1%0Agsk-2%0A%0Awork%7Cgsk-3").await;
    assert!(page.contains("Added 2 of 3 keys."), "a name that is taken is not replaced: {page}");
    let groq = accounts(&g, "groq").await;
    let names: Vec<&str> = groq.iter().map(|a| a.at("name").text()).collect();
    assert!(names.contains(&"work") && names.iter().any(|n| n.ends_with(" 1")), "{names:?}");
    let ids: String = groq.iter().map(|a| format!("&account-{}=on", a.at("id").text())).collect();
    assert_eq!(form("groq", &format!("action=several-accounts&what=off{ids}")).await.0, 200);
    assert!(accounts(&g, "groq").await.iter().all(|a| a.at("isActive") == &Value::Bool(false)));
    assert_eq!(form("groq", &format!("action=several-accounts&what=delete{ids}")).await.0, 400, "only with a yes");
    assert_eq!(form("groq", &format!("action=several-accounts&what=delete&sure=on{ids}")).await.0, 200);
    assert!(accounts(&g, "groq").await.is_empty());

    // A free service has no form for a key that would be refused, but a proxy.
    let (_, page) = g.ask("/dashboard/providers/opencode", None).await;
    assert!(page.contains("needs no account") && page.contains("free-proxy") && !page.contains(r#"name="apiKey""#), "{page}");
    assert_eq!(form("opencode", "action=free-proxy&id=opencode&pool=&rotate=random").await.0, 200);
    assert_eq!(form("opencode", "action=free-proxy&id=opencode&pool=&rotate=never").await.0, 400);
    for value in ["true", "false"] {
        assert_eq!(form("opencode", &format!("action=provider-rotation&id=opencode&value={value}")).await.0, 200);
    }
    let settings = g.json("/api/settings", None).await.1;
    assert_eq!(settings.at("providerStrategies").at("opencode").at("rotateStrategy"), &json!("random"), "round robin leaves the proxy alone");
}

async fn a_custom_provider_can_be_changed() {
    let g = Gateway::start(database("custom-pages")).await;
    // After adding, its own page is open, where the key goes.
    let (_, page) = g.submit(&format!("{PROVIDERS}/new"), "action=node&name=Mine&prefix=mine&baseUrl=http://127.0.0.1:9/v1&type=openai-compatible&apiType=chat").await;
    assert!(page.contains("<title>Mine |") && page.contains("Edit custom provider"), "{page}");
    let id = g.json("/api/provider-nodes", None).await.1.at("nodes").nth(0).at("id").text().to_string();
    let own = format!("{PROVIDERS}/{id}");
    let (_, page) = g.submit(&own, &format!("action=edit-node&id={id}&name=Better&prefix=mine&baseUrl=http://127.0.0.1:9/v2&apiType=responses")).await;
    assert!(page.contains("<title>Better |") && page.contains("http://127.0.0.1:9/v2"), "{page}");
    assert_eq!(g.submit(&own, &format!("action=provider-headers&id={id}&headers=X-Team: a")).await.0, 200);
    let (_, page) = g.submit(&own, &format!("action=delete-node&id={id}&confirmed=yes")).await;
    assert!(!page.contains("Better") && page.contains("No custom providers"), "{page}");
}

async fn a_sign_in_can_be_finished_by_hand() {
    let g = Gateway::start(database("signin-pages")).await;
    let own = format!("{PROVIDERS}/claude");
    let (_, page) = g.submit(&own, "action=oauth&id=claude").await;
    assert!(page.contains("claude.ai/oauth/authorize") && page.contains(r#"data-poll="3""#), "{page}");
    let state = page.split(r#"value="finish-oauth""#).nth(1).and_then(|p| p.split(r#"name="id" value=""#).nth(1)).and_then(|p| p.split('"').next()).unwrap().to_string();

    // It waits; a mistake does not end it.
    let (status, page) = g.submit(&own, &format!("action=wait-oauth&id={state}")).await;
    assert!(status == 200 && page.contains("data-poll"), "{page}");
    let paste = async |answer: &str| g.submit(&own, &format!("action=finish-oauth&id={state}&answer={}", jsval::text::encode_uri_component(answer))).await;
    for (answer, says) in [
        ("two words", "Paste the whole address"),
        ("http://localhost/callback?code=c&state=other", "belongs to another sign-in"),
        ("http://localhost/callback?error=access_denied&state=x", "The service answered: access_denied"),
        ("http://localhost/callback", "has no code"),
    ] {
        let (status, page) = paste(answer).await;
        assert!(status == 400 && page.contains(says), "{answer}: {page}");
    }
    assert!(!page.contains(&format!("code_verifier={state}")));
    // Something that was never started here.
    let (status, page) = g.submit(&own, "action=finish-oauth&id=unknown&answer=c").await;
    assert!(status == 400 && page.contains("has expired"), "{page}");

    // GitLab needs an application of the user, whose secret stays on the server.
    let own = format!("{PROVIDERS}/gitlab");
    assert_eq!(g.submit(&own, "action=oauth-gitlab&id=gitlab&baseUrl=https://gitlab.com&clientId=").await.0, 400);
    let (_, page) = g.submit(&own, "action=oauth-gitlab&id=gitlab&baseUrl=https://git.example.org&clientId=app-1&clientSecret=hush-hush").await;
    assert!(page.contains("https://git.example.org/oauth/authorize?client_id=app-1") && !page.contains("hush-hush"), "{page}");
}
