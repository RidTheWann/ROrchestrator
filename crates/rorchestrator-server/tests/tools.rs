//! The pages that connect coding apps, with the settings of the apps in a folder of the test.

use jsval::{Js, Value, json, re};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

/// Everything that decides where an app keeps its settings points into `dir`.
fn at_home(c: &mut Command, dir: &Path) {
    c.env("HOME", dir).env("USERPROFILE", dir).env("PATH", "").env("ProgramFiles", dir.join("programs"));
    c.env("APPDATA", dir.join("roaming")).env("LOCALAPPDATA", dir.join("local")).env("XDG_CONFIG_HOME", dir.join(".config"));
    c.env("RORCHESTRATOR_OFFLINE", "1").env("DATA_DIR", dir.join("data")).current_dir(dir);
}

fn folder() -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!("rorchestrator-tools-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

struct Server {
    child: Child,
    port: u16,
    dir: PathBuf,
    http: reqwest::Client,
    cookie: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Server {
    /// Signed in to the dashboard.
    async fn start(dir: PathBuf) -> Self {
        let port = free_port();
        let mut c = Command::new(env!("CARGO_BIN_EXE_rorchestrator"));
        at_home(&mut c, &dir);
        c.env("PORT", port.to_string()).env("HOSTNAME", "127.0.0.1").env("INITIAL_PASSWORD", "native-test");
        let child = c.env("RORCHESTRATOR_MITM_FAKE", "busy").stdout(Stdio::null()).spawn().unwrap();
        let http = reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).build().unwrap();
        let mut s = Server { child, port, dir, http, cookie: String::new() };
        for _ in 0..400 {
            if tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let res = s.post("/login", "password=native-test").await;
        s.cookie = res.headers()["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_owned();
        s
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    async fn post(&self, path: &str, body: &str) -> reqwest::Response {
        let req = self.http.post(self.url(path)).header("content-type", "application/x-www-form-urlencoded");
        req.header("origin", self.url("")).header("cookie", &self.cookie).body(body.to_owned()).send().await.unwrap()
    }

    async fn get(&self, path: &str) -> String {
        self.http.get(self.url(path)).header("cookie", &self.cookie).send().await.unwrap().text().await.unwrap()
    }

    async fn json(&self, path: &str) -> Value {
        jsval::parse(&self.get(path).await).unwrap()
    }

    /// Opens the page of a tool and sends its form with these changes.
    async fn apply(&self, tool: &str, changes: &[(&str, &str)]) -> String {
        let path = format!("/dashboard/cli-tools/{tool}");
        let html = self.get(&path).await;
        let mut fields = form(&html);
        assert!(!fields.is_empty(), "{tool}: {html}");
        for (name, value) in changes {
            fields.retain(|(known, _)| known != name);
            if !value.is_empty() {
                fields.push((name.to_string(), value.to_string()));
            }
        }
        let body = form_urlencoded::Serializer::new(String::new()).extend_pairs(&fields).finish();
        let res = self.post(&path, &body).await;
        let status = res.status().as_u16();
        let text = res.text().await.unwrap();
        assert_eq!(status, 303, "{tool}: {fields:?} {}", text.split(r#"role="status">"#).nth(1).unwrap_or(&text));
        html
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.dir.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn read(&self, path: &str) -> String {
        std::fs::read_to_string(self.dir.join(path)).unwrap_or_else(|e| panic!("{path}: {e}"))
    }

    fn read_json(&self, path: &str) -> Value {
        jsval::parse(&self.read(path)).unwrap()
    }
}

/// What a browser would send if nobody touched the form that applies the settings.
fn form(html: &str) -> Vec<(String, String)> {
    let Some(start) = html.find(r#"<input type="hidden" name="action" value="tool">"#) else { return Vec::new() };
    let html = &html[start..];
    let html = &html[..html.find("</form>").unwrap()];
    let plain = |s: &str| s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'").replace("&amp;", "&");
    let attribute = |tag: &str, name: &str| re!(r#"\s([a-z]+)="([^"]*)""#, "g").all(tag).iter().find(|c| c.s(1) == name).map(|c| plain(c.s(2)));
    let mut fields = Vec::new();
    for c in re!(r#"<input([^>]*)>|<textarea([^>]*)>([\s\S]*?)</textarea>|<select([^>]*)>([\s\S]*?)</select>"#, "g").all(html) {
        let tag = [c.s(1), c.s(2), c.s(4)].concat();
        let Some(name) = attribute(&tag, "name") else { continue };
        let value = if !c.s(4).is_empty() {
            let options = re!(r"<option([^>]*)>", "g").all(c.s(5));
            let chosen = options.iter().find(|o| o.s(1).ends_with(" selected")).or(options.first()).map(|o| o.s(1).to_string());
            chosen.and_then(|o| attribute(&o, "value")).unwrap_or_default()
        } else if attribute(&tag, "type").as_deref() == Some("checkbox") {
            if !tag.ends_with(" checked") {
                continue;
            }
            "on".into()
        } else if c.s(2).is_empty() {
            attribute(&tag, "value").unwrap_or_default()
        } else {
            plain(c.s(3))
        };
        fields.push((name, value));
    }
    fields
}

/// In `~`: VS Code and Claude Desktop have a place of their own on each system.
fn copilot_file() -> &'static str {
    match std::env::consts::OS {
        "windows" => "roaming/Code/User/chatLanguageModels.json",
        "macos" => "Library/Application Support/Code/User/chatLanguageModels.json",
        _ => ".config/Code/User/chatLanguageModels.json",
    }
}

fn cowork_dir() -> &'static str {
    match std::env::consts::OS {
        "windows" => "local/Claude-3p/configLibrary",
        "macos" => "Library/Application Support/Claude-3p/configLibrary",
        _ => ".config/Claude-3p/configLibrary",
    }
}

const KEY: &str = "sk-set-before-1234";
const URL: &str = "http://localhost:20128/v1";

/// The files as 9Router leaves them, with a few changes that a person made by hand.
fn files_of_9router(s: &Server) {
    let droid = |i: usize, model: &str, limit: u32| {
        json!({"model": model, "id": format!("custom:9Router-{i}"), "index": i + 1, "baseUrl": URL, "apiKey": KEY, "displayName": model,
            "maxOutputTokens": limit, "noImageSupport": false, "provider": "openai"})
    };
    let own = json!({"model": "mine", "id": "own", "index": 0, "baseUrl": "https://own.example", "apiKey": "own-key"});
    s.write(".factory/settings.json", &json!({"theme": "dark", "customModels": [own, droid(0, "cc/a", 5000), droid(1, "cc/b", 131072)]}).to_string());

    let pi = |id: &str, window: u32| json!({"id": id, "name": "My model", "contextWindow": window, "maxTokens": 1000, "input": ["text", "image"], "reasoning": true});
    let provider = json!({"baseUrl": URL, "apiKey": KEY, "api": "openai-completions", "models": [pi("cc/a", 111000), pi("cc/b", 222000)]});
    s.write(".pi/agent/models.json", &json!({"providers": {"9router": provider}}).to_string());

    let copilot = |id: &str| json!({"id": id, "name": id, "url": format!("{URL}/chat/completions#models.ai.azure.com"), "toolCalling": true,
        "vision": true, "maxInputTokens": 128000, "maxOutputTokens": 16000});
    let entry = json!({"name": "9Router", "vendor": "azure", "apiKey": KEY, "models": [copilot("cc/a"), copilot("cc/b")]});
    s.write(copilot_file(), &json!([{"name": "Other", "vendor": "ollama"}, entry]).to_string());

    let agent = |id: &str| s.dir.join(".openclaw/agents").join(id).to_string_lossy().into_owned();
    let provider = json!({"baseUrl": URL, "apiKey": KEY, "api": "openai-completions", "models": [{"id": "cc/a", "name": "a"}, {"id": "cc/b", "name": "b"}]});
    s.write(".openclaw/openclaw.json", &json!({
        "agents": {
            "defaults": {"model": {"primary": "9router/cc/a"}, "models": {"9router/cc/a": {}, "9router/cc/b": {}}},
            "list": [{"id": "main", "agentDir": agent("main")}, {"id": "writer", "agentDir": agent("writer"), "model": "9router/cc/b"}, {"id": "own", "model": "other/x"}],
        },
        "models": {"providers": {"9router": provider}},
    }).to_string());

    let model = |name: &str| json!({"name": name, "modalities": {"input": ["text", "image"], "output": ["text"]}, "limit": {"context": 1000, "output": 100}});
    s.write(".config/opencode/opencode.json", &json!({
        "theme": "x",
        "provider": {"9router": {"npm": "@ai-sdk/openai-compatible", "options": {"baseURL": URL, "apiKey": KEY}, "models": {"cc/a": model("cc/a"), "cc/b": model("cc/b")}}},
        "model": "9router/cc/b",
        "agent": {"explorer": {"description": "Fast explorer subagent for codebase exploration", "mode": "subagent", "model": "9router/cc/small"}},
    }).to_string());

    s.write(&format!("{}/_meta.json", cowork_dir()), r#"{"appliedId":"p1","entries":[{"id":"p1","name":"Default"}]}"#);
    let custom = json!({"name": "wiki", "url": "https://wiki.example/mcp", "transport": "http", "custom": true, "headers": {"X-Team": "a"}});
    let exa = json!({"name": "exa", "url": "https://mcp.exa.ai/mcp", "transport": "http", "toolPolicy": {"web_search_exa": "ask"}});
    s.write(&format!("{}/p1.json", cowork_dir()), &json!({
        "coworkEgressAllowedHosts": ["intranet.example"], "inferenceProvider": "gateway", "inferenceGatewayBaseUrl": URL, "inferenceGatewayApiKey": KEY,
        "inferenceModels": [{"name": "cc/a"}, {"name": "cc/b"}], "managedMcpServers": [exa, custom],
    }).to_string());

    s.write(".grok/config.toml", &format!(
        "[ui]\ntheme = \"dark\"\n\n[models]\ndefault = \"9router\"\n\n# 9router-prev-default = \"grok-4\"\n[model.9router]\nmodel = \"cc/a\"\nbase_url = \"{URL}\"\nname = \"9Router\"\napi_backend = \"chat_completions\"\napi_key = \"{KEY}\"\ncontext_window = 123456\n\n[model.9router-explore]\nmodel = \"cc/b\"\nbase_url = \"{URL}\"\nname = \"9Router explore\"\napi_backend = \"chat_completions\"\napi_key = \"{KEY}\"\ncontext_window = 65432\n\n[subagents.models]\nexplore = \"9router-explore\"\nplan = \"grok-plan\"\n"
    ));

    s.write(".jcode/config.toml", &format!(
        "[ui]\ntheme = \"dark\"\n\n[providers.9router]\ntype = \"openai-compatible\"\nbase_url = \"{URL}\"\nauth = \"bearer\"\napi_key_env = \"JCODE_9ROUTER_API_KEY\"\nenv_file = \"provider-9router.env\"\ndefault_model = \"cc/a\"\nrequires_api_key = true\n"
    ));
    s.write(".config/jcode/provider-9router.env", &format!("# jcode provider environment variables\nJCODE_9ROUTER_API_KEY=\"{KEY}\"\n"));

    s.write(".cline/data/globalState.json", &json!({"actModeApiProvider": "openai", "planModeApiProvider": "openai", "openAiBaseUrl": "http://localhost:20128",
        "openAiModelId": "cc/a", "planModeOpenAiModelId": "cc/b", "other": 1}).to_string());
    s.write(".cline/data/secrets.json", &json!({"openAiApiKey": KEY, "otherKey": "x"}).to_string());
    s.write(".local/share/kilo/auth.json", &json!({"openai-compatible": {"type": "api-key", "apiKey": KEY, "baseUrl": URL, "model": "cc/a"}}).to_string());
    s.write(".config/crush/crush.json", &json!({"providers": {"9router": {"type": "openai-compat", "base_url": URL, "api_key": KEY,
        "models": [{"id": "cc/a", "name": "A", "context_window": 1000}, {"id": "cc/b", "name": "B", "context_window": 2000}]}}}).to_string());
    s.write(".smelt/config.json", &json!({"baseUrl": URL, "apiKey": KEY, "model": "cc/a", "_managedBy": "9router", "own": true}).to_string());
    s.write(".forge/config.toml", &format!("# Forge config — managed by 9Router\n\n[openai]\napi_key = \"{KEY}\"\nbase_url = \"{URL}\"\nmodel = \"cc/a\"\ntemperature = 0.5\n"));
    s.write(".codex/config.toml", &format!("model = \"cc/a\"\nmodel_provider = \"9router\"\n\n[model_providers.9router]\nname = \"9Router\"\nbase_url = \"{URL}\"\nwire_api = \"responses\"\n\n[model_providers.9router.http_headers]\nAuthorization = \"Bearer {KEY}\"\n\n[agents]\ndefault_subagent_model = \"cc/b\"\n"));
}

#[tokio::test]
async fn applying_a_page_without_a_change_keeps_what_9router_had_set() {
    let s = Server::start(folder()).await;
    files_of_9router(&s);
    let cowork = format!("{}/p1.json", cowork_dir());
    let files = [
        ("droid", ".factory/settings.json"),
        ("pi", ".pi/agent/models.json"),
        ("copilot", copilot_file()),
        ("openclaw", ".openclaw/openclaw.json"),
        ("opencode", ".config/opencode/opencode.json"),
        ("cowork", cowork.as_str()),
        ("grok-build", ".grok/config.toml"),
        ("jcode", ".jcode/config.toml"),
        ("cline", ".cline/data/globalState.json"),
        ("kilo", ".local/share/kilo/auth.json"),
        ("crush", ".config/crush/crush.json"),
        ("smelt", ".smelt/config.json"),
        ("forge", ".forge/config.toml"),
        ("codex", ".codex/config.toml"),
    ];
    let all = s.json("/api/cli-tools/all-statuses").await;
    for (tool, file) in files {
        assert_eq!(all.at(tool).at("hasROrchestrator"), &json!(true), "{tool}: {}", all.at(tool));
        let html = s.apply(tool, &[]).await;
        assert!(html.contains("The key that is set now") && !html.contains(KEY) && html.contains(">Configured<"), "{tool}: {html}");
        let first = s.read(file);
        assert!(first.contains("http://localhost:20128") && first.contains("cc/a"), "{tool}: {first}");
        // Once the entries are ours, nothing changes any more.
        let html = s.apply(tool, &[]).await;
        assert!(!html.contains(KEY));
        assert_eq!(s.read(file), first, "{tool}");
    }

    let droid = s.read_json(".factory/settings.json");
    let names: Vec<&str> = droid.at("customModels").items().iter().map(|m| m.at("id").text()).collect();
    assert_eq!(names, ["own", "custom:ROrchestrator-0", "custom:ROrchestrator-1"]);
    assert_eq!((droid.at("customModels").nth(1).at("maxOutputTokens"), droid.at("customModels").nth(1).at("apiKey")), (&json!(5000), &json!(KEY)));

    let pi = s.read_json(".pi/agent/models.json");
    let models = pi.at("providers").at("rorchestrator").at("models");
    assert_eq!((models.items().len(), models.nth(1).at("contextWindow"), models.nth(1).at("name")), (2, &json!(222000), &json!("My model")));
    assert_eq!(models.nth(1).at("input"), &json!(["text", "image"]));

    let copilot = s.read_json(copilot_file());
    assert_eq!((copilot.items().len(), copilot.nth(1).at("name")), (2, &json!("ROrchestrator")));
    let model = copilot.nth(1).at("models").nth(1);
    assert_eq!((model.at("id"), model.at("vision")), (&json!("cc/b"), &json!(true)));
    assert_eq!(model.at("url").text(), format!("{URL}/chat/completions#models.ai.azure.com"));

    let openclaw = s.read_json(".openclaw/openclaw.json");
    let agents = openclaw.at("agents").at("list");
    assert_eq!(agents.nth(0).get("model"), None, "it follows the main model");
    assert_eq!((agents.nth(1).at("model"), agents.nth(2).at("model")), (&json!("rorchestrator/cc/b"), &json!("other/x")));
    assert_eq!(openclaw.at("agents").at("defaults").at("model").at("primary"), &json!("rorchestrator/cc/a"));

    let opencode = s.read_json(".config/opencode/opencode.json");
    let ours = opencode.at("provider").at("rorchestrator").at("models");
    assert_eq!((ours.as_object().unwrap().len(), ours.at("cc/b").at("limit").at("context")), (2, &json!(1000)));
    assert_eq!((opencode.at("model"), opencode.at("agent").at("explorer").at("model")), (&json!("rorchestrator/cc/b"), &json!("rorchestrator/cc/small")));

    let cowork = s.read_json(&cowork);
    assert_eq!(cowork.at("inferenceModels"), &json!([{"name": "cc/a"}, {"name": "cc/b"}]));
    let servers = cowork.at("managedMcpServers").items();
    assert_eq!(servers.iter().map(|m| m.at("name").text()).collect::<Vec<_>>(), ["exa", "wiki"]);
    assert_eq!((servers[0].at("toolPolicy").at("web_search_exa"), servers[1].at("headers").at("X-Team")), (&json!("ask"), &json!("a")));
    assert_eq!(cowork.at("coworkEgressAllowedHosts"), &json!(["intranet.example"]));

    let grok = s.read(".grok/config.toml");
    for kept in ["theme = \"dark\"", "context_window = 123456", "context_window = 65432", "explore = \"rorchestrator-explore\"", "plan = \"grok-plan\"", "prev-default = \"grok-4\""] {
        assert!(grok.contains(kept), "{kept}: {grok}");
    }
    let env = s.read(".config/jcode/provider-rorchestrator.env");
    assert!(env.contains(KEY) && !s.dir.join(".config/jcode/provider-9router.env").exists(), "{env}");
    for file in [".factory/settings.json", copilot_file(), ".grok/config.toml", ".jcode/config.toml"] {
        assert!(!s.read(file).to_lowercase().contains("9router"), "{file}: {}", s.read(file));
    }
    let cline = s.read_json(".cline/data/globalState.json");
    assert_eq!((cline.at("openAiModelId"), cline.at("planModeOpenAiModelId"), cline.at("other")), (&json!("cc/a"), &json!("cc/b"), &json!(1)));
    assert_eq!(s.read_json(".cline/data/secrets.json"), json!({"openAiApiKey": KEY, "otherKey": "x"}));
    assert_eq!(s.read_json(".config/crush/crush.json").at("providers").at("rorchestrator").at("models").nth(1).at("id"), &json!("cc/b"));
    assert!(s.read(".forge/config.toml").contains("temperature = 0.5"));
    assert!(s.read(".codex/config.toml").contains("default_subagent_model = \"cc/b\""));

    // A reset takes the old entries away too.
    files_of_9router(&s);
    for (tool, file) in files.iter().filter(|(t, _)| matches!(*t, "droid" | "copilot" | "grok-build" | "jcode")) {
        let path = format!("/dashboard/cli-tools/{tool}");
        assert_eq!(s.post(&path, &format!("action=reset-tool&id={tool}&confirmed=yes")).await.status(), 303);
        assert!(!s.read(file).contains("cc/a") && !s.read(file).to_lowercase().contains("9router"), "{tool}: {}", s.read(file));
    }
    assert!(s.read(".grok/config.toml").contains("default = \"grok-4\""));
}

#[tokio::test]
async fn a_change_in_the_form_changes_just_that() {
    let s = Server::start(folder()).await;
    files_of_9router(&s);
    s.apply("opencode", &[("models", "cc/b\ncc/c")]).await;
    let opencode = s.read_json(".config/opencode/opencode.json");
    let models = opencode.at("provider").at("rorchestrator").at("models").as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    assert_eq!((models, opencode.at("model")), (vec!["cc/b".to_string(), "cc/c".into()], &json!("rorchestrator/cc/b")));
    s.apply("openclaw", &[("agent:1", "")]).await;
    assert_eq!(s.read_json(".openclaw/openclaw.json").at("agents").at("list").nth(1).get("model"), None);
    s.apply("cowork", &[("custom:wiki", ""), ("plugin:tavily", "on"), ("local:browsermcp", "on")]).await;
    let cowork = s.read_json(&format!("{}/p1.json", cowork_dir()));
    let names: Vec<&str> = cowork.at("managedMcpServers").items().iter().map(|m| m.at("name").text()).collect();
    assert_eq!(names, ["exa", "tavily", "browsermcp"]);
    s.apply("grok-build", &[("subagent:explore", ""), ("subagent:plan", "cc/p")]).await;
    let grok = s.read(".grok/config.toml");
    assert!(!grok.contains("explore =") && grok.contains("plan = \"rorchestrator-plan\""), "{grok}");

    // A typed address is offered again, until somebody forgets it.
    s.apply("droid", &[("address", "custom"), ("baseUrl", "https://gateway.example/v1/")]).await;
    assert!(s.read(".factory/settings.json").contains("https://gateway.example/v1\""));
    let html = s.get("/dashboard/cli-tools/pi").await;
    assert!(html.contains(r#"<option value="https://gateway.example">"#), "{html}");
    let forget = "action=forget-address&address=https://gateway.example";
    assert_eq!(s.post("/dashboard/cli-tools/pi", forget).await.status(), 303);
    assert!(!s.get("/dashboard/cli-tools/pi").await.contains("gateway.example"));
    for bad in ["javascript:alert(1)", "https://user:secret@gateway.example", "gateway"] {
        let body = format!("action=tool&id=smelt&address=custom&baseUrl={bad}&model=x&keyId=keep");
        assert_eq!(s.post("/dashboard/cli-tools/smelt", &body).await.status(), 400, "{bad}");
    }

    // A role of Hermes on another provider and the models that Claude Code leaves out stay as they are.
    let hermes = format!("model:\n  default: \"cc/a\"\n  provider: \"custom\"\n  base_url: \"{URL}\"\n  api_key: ${{OPENAI_API_KEY}}\nauxiliary:\n  vision:\n    provider: \"openrouter\"\n    model: \"x/y\"\n");
    s.write(".hermes/config.yaml", &hermes);
    s.write(".hermes/.env", &format!("OPENAI_API_KEY={KEY}\nOTHER=1\n"));
    assert!(!s.apply("hermes", &[]).await.contains(KEY));
    assert_eq!(s.read(".hermes/config.yaml"), hermes);
    assert_eq!(s.read(".hermes/.env"), format!("OPENAI_API_KEY={KEY}\nOTHER=1\n"));
    s.write(".claude/settings.json", &json!({"env": {"ANTHROPIC_BASE_URL": URL, "ANTHROPIC_AUTH_TOKEN": KEY, "ANTHROPIC_DEFAULT_OPUS_MODEL": "cc/a"}}).to_string());
    assert!(!s.apply("claude", &[]).await.contains(KEY));
    let env = json!({"ANTHROPIC_BASE_URL": URL, "ANTHROPIC_AUTH_TOKEN": KEY, "ANTHROPIC_DEFAULT_OPUS_MODEL": "cc/a"});
    assert_eq!(s.read_json(".claude/settings.json").at("env"), &env);

    // An app that belongs to another service gets our address and a key of ours, not its own.
    s.write(".smelt/config.json", r#"{"baseUrl":"https://other.example/v1","apiKey":"sk-of-the-other","model":"theirs"}"#);
    let html = s.apply("smelt", &[("model", "cc/a")]).await;
    assert!(!html.contains("The key that is set now") && !html.contains("sk-of-the-other"));
    let smelt = s.read_json(".smelt/config.json");
    assert_eq!(smelt.at("baseUrl").text(), format!("http://127.0.0.1:{}/v1", s.port));
    assert_eq!(smelt.at("apiKey"), s.json("/api/keys").await.at("keys").nth(0).at("key"));
}

#[tokio::test]
async fn a_file_with_comments_is_read_but_never_overwritten() {
    let s = Server::start(folder()).await;
    let commented = format!("{{\n  // my models\n  \"customModels\": [{{\"id\": \"custom:ROrchestrator-0\", \"model\": \"cc/a\", \"baseUrl\": \"{URL}\", \"apiKey\": \"{KEY}\",}},],\n}}\n");
    s.write(".factory/settings.json", &commented);
    let status = s.json("/api/cli-tools/droid-settings").await;
    assert_eq!((status.at("installed"), status.at("hasROrchestrator")), (&json!(true), &json!(true)));
    let refused = async |body: &str| {
        let res = s.post("/dashboard/cli-tools/droid", body).await;
        assert_eq!(res.status(), 400);
        res.text().await.unwrap()
    };
    let html = refused("action=tool&id=droid&address=custom&baseUrl=http://localhost:20128&models=cc/a&keyId=keep").await;
    assert!(html.contains("settings.json has a comment in line 2") && !html.contains(KEY), "{html}");
    assert!(refused("action=reset-tool&id=droid&confirmed=yes").await.contains("has a comment in line 2"));
    assert_eq!(s.read(".factory/settings.json"), commented);

    // Only a comma too many is no reason to refuse.
    s.write(".factory/settings.json", &commented.replace("  // my models\n", ""));
    s.apply("droid", &[]).await;
    assert_eq!(s.read_json(".factory/settings.json").at("customModels").nth(0).at("model"), &json!("cc/a"));

    let broken = "{\n  \"customModels\": [\n  \"apiKey\": \"sk-private\"\n}";
    s.write(".factory/settings.json", broken);
    let all = s.json("/api/cli-tools/all-statuses").await;
    let error = all.at("droid").at("error").text();
    assert!(error.contains("settings.json is not valid JSON, see line 3") && !error.contains("sk-private"), "{error}");
    assert!(s.get("/dashboard/cli-tools").await.contains("Needs attention"));
    assert!(s.get("/dashboard/cli-tools/droid").await.contains("is not valid JSON"));
    assert_eq!(s.read(".factory/settings.json"), broken);
}

#[tokio::test]
async fn copilot_is_connected_with_the_right_address() {
    let s = Server::start(folder()).await;
    assert_eq!(s.json("/api/cli-tools/all-statuses").await.at("copilot").at("installed"), &json!(false));
    std::fs::create_dir_all(s.dir.join(copilot_file()).parent().unwrap()).unwrap();
    assert_eq!(s.json("/api/cli-tools/all-statuses").await.at("copilot").at("installed"), &json!(true));
    let html = s.apply("copilot", &[("models", "cc/a")]).await;
    assert!(html.contains(r#"selected>Default Key</option>"#) && html.contains("YOUR_API_KEY"));
    let model = s.read_json(copilot_file()).nth(0).at("models").nth(0).clone();
    assert_eq!(model.at("url").text(), format!("http://127.0.0.1:{}/v1/chat/completions#models.ai.azure.com", s.port));
    assert_eq!(s.json("/api/cli-tools/all-statuses").await.at("copilot").at("hasROrchestrator"), &json!(true));
}

#[tokio::test]
async fn guides_show_a_key_only_when_it_was_chosen() {
    let s = Server::start(folder()).await;
    let keys = s.json("/api/keys").await;
    let (id, key) = (keys.at("keys").nth(0).at("id").text(), keys.at("keys").nth(0).at("key").text());
    let list = s.get("/dashboard/cli-tools").await;
    for guide in ["cursor", "roo", "continue", "amp", "qwen", "opendesign"] {
        let path = format!("/dashboard/cli-tools/{guide}");
        assert!(list.contains(&format!(r#"href="{path}""#)), "{guide}");
        let html = s.get(&path).await;
        assert!(html.contains("<ol") && !html.contains(key), "{guide}");
        assert!(guide == "opendesign" || html.contains("YOUR_API_KEY"), "{guide}");
        if guide == "opendesign" {
            continue;
        }
        let body = format!("action=guide&id={guide}&address=custom&baseUrl=https://gateway.example&keyId={id}&model=cc/a");
        let res = s.post(&path, &body).await;
        assert_eq!((res.status().as_u16(), res.headers()["cache-control"].to_str().unwrap()), (200, "private, no-store"));
        let html = res.text().await.unwrap();
        assert!(html.contains(key) && html.contains("https://gateway.example/v1") && html.contains("cc/a"), "{guide}: {html}");
        assert_eq!(s.post(&path, &body.replace(id, "nope")).await.status(), 400);
    }
}

#[tokio::test]
async fn mitm_names_the_program_on_its_port_and_asks_before_ending_it() {
    let s = Server::start(folder()).await;
    let keys = s.json("/api/keys").await;
    let start = format!("action=mitm-start&id=&keyId={}&router={}", keys.at("keys").nth(0).at("id").text(), s.url(""));
    let running = async || s.json("/api/cli-tools/antigravity-mitm").await.at("running").clone();
    let res = s.post("/dashboard/mitm", &start).await;
    assert_eq!(res.status(), 200);
    let html = res.text().await.unwrap();
    assert!(html.contains("nginx (PID 4321)") && html.contains("End this program and start MITM") && !html.contains(keys.at("keys").nth(0).at("key").text()));
    // Neither without a yes nor for another program than the one that was shown.
    for wrong in ["&endPid=4321", "&endPid=1234&confirmed=yes"] {
        assert_eq!(s.post("/dashboard/mitm", &format!("{start}{wrong}")).await.status(), 200, "{wrong}");
        assert_eq!(running().await, json!(false), "{wrong}");
    }
    assert_eq!(s.post("/dashboard/mitm", &format!("{start}&endPid=4321&confirmed=yes")).await.status(), 303);
    assert_eq!(running().await, json!(true));
}

#[tokio::test]
async fn connect_takes_a_pasted_link_the_model_of_each_tool_and_keeps_a_copy() {
    let s = Server::start(folder()).await;
    files_of_9router(&s);
    s.apply("codex", &[("model", "cc/for-codex")]).await;
    let home = folder();
    let own = r#"{"customModels":[{"id":"own","model":"mine"}]}"#;
    std::fs::create_dir_all(home.join(".factory")).unwrap();
    std::fs::write(home.join(".factory/settings.json"), own).unwrap();
    for server in [format!("127.0.0.1:{}", s.port), s.url("/dashboard/cli-tools/droid?x=1")] {
        let mut c = Command::new(env!("CARGO_BIN_EXE_rorchestrator"));
        at_home(&mut c, &home);
        c.args(["connect", &server, "--tools", "droid,codex", "--password", "native-test", "--key-name", "test"]);
        let done = c.stdin(Stdio::null()).output().unwrap();
        let said = String::from_utf8_lossy(&done.stderr).into_owned();
        assert!(done.status.success(), "{server}: {said}");
        let read = |file: &str| std::fs::read_to_string(home.join(file)).unwrap();
        let droid = jsval::parse(&read(".factory/settings.json")).unwrap();
        let first = droid.at("customModels").nth(0);
        assert_eq!((first.at("model").text(), first.at("baseUrl").text()), ("cc/a", s.url("/v1").as_str()));
        assert!(read(".codex/config.toml").contains("model = \"cc/for-codex\""));
        assert_eq!(read(".factory/settings.json.bak-rorchestrator"), own);
        assert!(!home.join(".codex/config.toml.bak-rorchestrator").exists() || server.contains("dashboard"));
    }
    std::fs::remove_dir_all(home).unwrap();
}

/// Runs until the end; what it says on stderr.
fn fails(configure: impl FnOnce(&mut Command, &Path)) -> String {
    let dir = folder();
    let mut c = Command::new(env!("CARGO_BIN_EXE_rorchestrator"));
    at_home(&mut c, &dir);
    configure(&mut c, &dir);
    let mut child = c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
    let start = std::time::Instant::now();
    while child.try_wait().unwrap().is_none() {
        if start.elapsed() > Duration::from_secs(20) {
            let _ = child.kill();
            panic!("it still runs");
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    let done = child.wait_with_output().unwrap();
    let _ = std::fs::remove_dir_all(dir);
    assert!(!done.status.success());
    String::from_utf8_lossy(&done.stderr).into_owned()
}

#[test]
fn a_start_that_fails_says_why_in_the_terminal() {
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port().to_string();
    for host in ["127.0.0.1", "0.0.0.0"] {
        let said = fails(|c, _| {
            c.args(["--port", &port, "--host", host, "--no-browser"]);
        });
        assert!(said.contains(&format!("Port {port} is already in use")) && said.contains("--port"), "{host}: {said}");
    }
    let said = fails(|c, dir| {
        std::fs::create_dir_all(dir.join("data/db")).unwrap();
        std::fs::write(dir.join("data/db/data.sqlite"), "this is not a database, and it is long enough to be read as one".repeat(200)).unwrap();
        c.args(["--port", &free_port().to_string(), "--host", "127.0.0.1", "--no-browser"]);
    });
    assert!(said.contains("cannot open its database in") && said.contains("data"), "{said}");
}
