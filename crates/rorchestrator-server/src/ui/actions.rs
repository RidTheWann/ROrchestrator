use super::*;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

fn redirect(path: &str) -> Response {
    Redirect::to(path).into_response()
}
fn with_cookies(mut dst: Response, src: &Response) -> Response {
    for cookie in src.headers().get_all(header::SET_COOKIE) {
        dst.headers_mut().append(header::SET_COOKIE, cookie.clone());
    }
    dst
}

// The original endpoint page provisions a key on first use. Do it on
// successful login so a GET (or a speculative browser preload) never writes.
async fn first_key(c: &Context, login: &HeaderMap) {
    static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let Some(cookie) = login
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok()?.split(';').next())
        .find(|v| v.starts_with("auth_token="))
        .and_then(|v| HeaderValue::from_str(v).ok())
    else {
        return;
    };
    let mut signed = c.clone();
    signed.headers.insert(header::COOKIE, cookie);
    let _guard = LOCK.lock().await;
    if let Ok(data) = signed.get("/api/keys").await
        && data.at("keys").as_array().is_some_and(Vec::is_empty)
    {
        let _ = signed
            .json("POST", "/api/keys", json!({"name":"Default Key"}))
            .await;
    }
}

/// What a test found, as a message: whether it works, and if not, why. The answer of the API
/// says so in the words of programs.
pub(super) fn verdict(works: bool, reason: Option<&str>) -> String {
    if works {
        return format!("<span>{}</span>", lit("Works"));
    }
    let Some(reason) = reason else {
        return format!("<span>{}</span>", lit("Failed"));
    };
    let text = reason.to_lowercase();
    let says = |words: &[&str]| words.iter().any(|word| text.contains(word));
    let plain = if says(&["timeout", "timed out", "aborted"]) {
        "There was no answer in time."
    } else if says(&["fetch failed", "unable to reach", "not reachable", "econnrefused", "enotfound", "connect error"]) {
        "The address cannot be reached."
    } else if says(&["returned 401", "returned 403", "status 401", "status 403", "access denied", "revoked"]) {
        "The provider refused the account. Sign in again, or check the key."
    } else if says(&["status 407"]) {
        "The proxy asks for a name and password."
    } else if says(&["returned 429", "(429)", "rate limit"]) {
        "A limit is reached, or the provider is busy."
    } else if says(&["returned 5", "status 5", "(50"]) {
        "The other side has a problem right now."
    } else {
        ""
    };
    match plain {
        "" => format!("<span>{}</span> {}", lit("Failed:"), esc(reason)),
        _ => format!("<span>{}</span> <span>{}</span> {}", lit("Failed:"), lit(plain), esc(&format!("({reason})"))),
    }
}

pub(super) async fn submit(c: &Context, fields: Form) -> Result<Response> {
    let f = |k: &str| fields.get(k).map(String::as_str).unwrap_or_default();
    if c.path == "/login" {
        let res = c
            .call("POST", "/api/auth/login", json!({"password":f("password")}))
            .await;
        if res.status().is_success() {
            first_key(c, res.headers()).await;
            return Ok(with_cookies(redirect(c.next()), &res));
        }
        let status = res.status();
        let data = to_bytes(res.into_body(), 65536).await.unwrap_or_default();
        let data = jsval::parse_body(&data).unwrap_or_default();
        let mut page = c.login(data.at("error").non_empty().unwrap_or("Sign in failed"));
        *page.status_mut() = status;
        return Ok(page);
    }
    if !c.path.starts_with("/dashboard") {
        return Err("Invalid page".into());
    }
    if f("action") == "look" {
        return look::submit(c, &fields).await;
    }
    let aws_data = || -> Result<Value> {
        let profile = f("profile").trim();
        let region = f("region").trim();
        let id = f("accessKeyId").trim();
        let mut data = json!({"region":region,"profile":profile,"accessKeyId":id});
        if !profile.is_empty() {
            if !id.is_empty() || !f("apiKey").is_empty() || !f("sessionToken").is_empty() {
                return Err("Choose an AWS profile or enter keys separately".into());
            }
            data.set("sessionToken", Value::Null);
        } else {
            if id.is_empty() {
                return Err("Enter an AWS access key ID or a local profile name".into());
            }
            if f("clearSession") == "on" {
                data.set("sessionToken", Value::Null);
            } else if !f("sessionToken").is_empty() {
                data.set("sessionToken", f("sessionToken"));
            }
        }
        Ok(data)
    };
    let action = f("action");
    let target = f("id");
    if !target.is_empty() && !id(target) {
        return Err("Invalid identifier".into());
    }
    let needs_confirmation = action.starts_with("delete-")
        || matches!(
            action,
            "reset-pricing" | "reset-tool" | "shutdown" | "clear-log" | "import"
        );
    if needs_confirmation && f("confirmed") != "yes" {
        return Err("Confirmation required".into());
    }
    // `guard.rs` wants a session for these even with the login switched off.
    if matches!(action, "shutdown" | "export" | "import")
        && auth::session(&c.headers).is_none()
        && !c.headers.contains_key("x-9r-cli-token")
    {
        return Ok(redirect(&format!("/login?next={}", c.path)));
    }
    let name = f("name").trim();
    // A combo is called like a model, and such a name has no spaces.
    let joined = name.split_whitespace().collect::<Vec<_>>().join("-");
    let name = if matches!(action, "combo" | "edit-combo") { joined.as_str() } else { name };
    let list = |key: &str| {
        f(key)
            .split([',', '\n'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
    };
    if let Some(done) = pages::submit(c, action, &fields).await? {
        return Ok(done);
    }
    let mut body = json!({});
    let method = match action {
        "settings" | "password" | "sso" | "price-model" | "pxpipe-settings" => "PATCH",
        "provider-rotation" | "provider-thinking" => "PATCH",
        "enable-model" | "enable-models" => "DELETE",
        "edit-account" | "toggle-account" | "edit-combo" | "toggle-key" | "edit-key" | "edit-node" => "PUT",
        "test-quota" | "export" => "GET",
        _ if action.starts_with("delete-")
            || matches!(action, "reset-tool" | "reset-pricing" | "clear-log") =>
        {
            "DELETE"
        }
        _ => "POST",
    };
    let endpoint = match action {
        "locale" => {
            let response = c
                .call("POST", "/api/locale", json!({"locale":f("locale")}))
                .await;
            if !response.status().is_success() {
                return Err("Invalid locale".into());
            }
            return Ok(with_cookies(redirect(&c.path), &response));
        }
        "show-key" => {
            let key = c.get(&format!("/api/keys/{target}")).await?;
            return Ok(c.page("API Keys","",format!(r#"<section class="lg-surface"><code>{}</code><p><a href="/dashboard/endpoint">Back to your keys</a></p></section>"#,esc(key.at("key").at("key").text()))));
        }
        "poll-device" => return poll_device(c, target).await,
        "agent-send" | "delete-agent" => return agent::submit(c, &fields).await,
        "logout" => {
            return Ok(with_cookies(
                redirect("/login"),
                &c.call("POST", "/api/auth/logout", body).await,
            ));
        }
        "settings" => {
            if !matches!(
                name,
                "requireApiKey"
                    | "requireLogin"
                    | "rtkEnabled"
                    | "cavemanEnabled"
                    | "ponytailEnabled"
                    | "headroomEnabled"
                    | "enableObservability"
                    | "rgecosystemEnabled"
                    | "enableTranslator"
                    | "tunnelDashboardAccess"
                    | "outboundProxyEnabled"
                    | "quotaAutoPingEnabled"
                    | "reaAllowEnabled"
                    | "pxpipeEnabled"
                    | "pxpipeAutoInstall"
            ) {
                return Err("Invalid setting".into());
            }
            body.set(name, f("value") == "true");
            "/api/settings".into()
        }
        "password" => {
            if f("password").is_empty() || f("password") != f("confirm") {
                return Err("Enter matching passwords".into());
            }
            body = json!({"currentPassword":f("current"),"newPassword":f("password")});
            "/api/settings".into()
        }
        "sso" => {
            for k in [
                "authMode",
                "ssoType",
                "oidcIssuerUrl",
                "oidcClientId",
                "oidcClientSecret",
                "samlEntryPoint",
                "samlIssuer",
                "samlCert",
            ] {
                if !f(k).is_empty() {
                    body.set(k, f(k))
                }
            }
            "/api/settings".into()
        }
        "export" => {
            let mut ctx = Context {
                headers: c.headers.clone(),
                peer: c.peer,
                api: c.api.clone(),
                path: c.path.clone(),
                query: Form::new(),
                dark: c.dark,
                local: c.local,
                device: None,
            };
            ctx.headers.insert(
                "x-9r-password",
                HeaderValue::from_str(f("password")).map_err(|_| "Invalid password")?,
            );
            let mut res = ctx.call("GET", "/api/settings/database", Value::Null).await;
            if res.status().is_success() {
                res.headers_mut().insert(
                    header::CONTENT_DISPOSITION,
                    HeaderValue::from_static("attachment; filename=\"rorchestrator-backup.json\""),
                );
                res.headers_mut().insert(
                    header::CACHE_CONTROL,
                    HeaderValue::from_static("private, no-store"),
                );
                return Ok(res);
            }
            return Err("Backup refused. Check your dashboard password.".into());
        }
        "import" => {
            body = jsval::parse(f("backup"))
                .filter(|v| {
                    v.at("settings").is_object()
                        && v.at("apiKeys").is_array()
                        && v.at("providerConnections").is_array()
                })
                .ok_or("Invalid backup")?;
            body.set("password", f("password"));
            "/api/settings/database".into()
        }
        "key" | "edit-key" => {
            body = json!({"name":name});
            if action == "edit-key" {
                if !matches!(f("access"), "Restricted" | "All models")
                    || !fields.contains_key("limit")
                    || !fields.contains_key("expiresAt")
                {
                    return Err("Incomplete key settings".into());
                }
                body.set("note", f("note"));
                body.set(
                    "access",
                    json!({"restricted":f("access")=="Restricted","allow":list("allow")}),
                );
                body.set("limit", Value::Null);
            }
            let saved = jsval::parse(f("original")).unwrap_or_default();
            let ends = pages::endpoint::expires_at(f("expiry"), f("expiresAt"), saved.at("expiresAt").text(), jsval::env::now_ms())?;
            if action == "edit-key" || !ends.is_null() {
                body.set("expiresAt", ends);
            }
            if !f("limit").is_empty() {
                body.set("limit",json!({"value":f("limit").parse::<f64>().map_err(|_|"Invalid limit")?,"type":f("type"),"reset":f("reset")}))
            }
            if action == "edit-key" {
                pages::endpoint::changed_fields(&mut body, f("original"));
                if body.as_object().is_some_and(|fields| fields.is_empty()) {
                    return Ok(redirect(&c.path));
                }
                format!("/api/keys/{target}")
            } else {
                "/api/keys".into()
            }
        }
        "toggle-key" | "toggle-account" => {
            body.set("isActive", f("value") == "true");
            format!(
                "/api/{}/{target}",
                if action == "toggle-key" {
                    "keys"
                } else {
                    "providers"
                }
            )
        }
        "delete-key" => format!("/api/keys/{target}"),
        "delete-combo" => format!("/api/combos/{target}"),
        "edit-account" => {
            let priority = f("priority")
                .parse::<u32>()
                .map_err(|_| "Invalid priority")?;
            body = json!({"priority":priority,"defaultModel":f("defaultModel").trim(),"proxyPoolId":f("pool")});
            if !name.is_empty() {
                body.set("name", name);
            }
            if fields.contains_key("profile") {
                let saved = c.get(&format!("/api/providers/{target}")).await?;
                if !matches!(
                    saved.at("connection").at("provider").text(),
                    "bedrock" | "bedrock-xai"
                ) {
                    return Err("Invalid AWS account".into());
                }
                body.set("providerSpecificData", aws_data()?);
            } else if ["azureEndpoint", "accountId", "baseUrl", "region", "accessKeyId"].iter().any(|k| fields.contains_key(*k)) {
                let saved = c.get(&format!("/api/providers/{target}")).await?;
                body.set_opt("providerSpecificData", pages::account::read_own_fields(saved.at("connection").at("provider").text(), &fields)?);
            }
            if !f("apiKey").is_empty() {
                body.set("apiKey", f("apiKey"));
            }
            format!("/api/providers/{target}")
        }
        "provider-rotation" | "provider-thinking" => {
            let rotation = action == "provider-rotation";
            let key = if rotation {
                "providerStrategies"
            } else {
                "providerThinking"
            };
            let mut current = c.get("/api/settings").await?.at(key).clone();
            if !current.is_object() {
                current = json!({});
            }
            if rotation {
                if f("value") == "true" {
                    if !current.at(target).is_object() {
                        current.set(target, json!({}));
                    }
                    current.slot(target).set("fallbackStrategy", "round-robin");
                } else if current.at(target).is_object() {
                    // A proxy that was chosen here stays.
                    for key in ["fallbackStrategy", "stickyRoundRobinLimit"] {
                        current.slot(target).del(key);
                    }
                    if current.at(target).as_object().is_some_and(|own| own.is_empty()) {
                        current.del(target);
                    }
                }
            } else {
                match f("mode") {
                    "auto" => {
                        current.del(target);
                    }
                    m if pages::provider::is_thinking_mode(m) => current.set(target, json!({"mode":m})),
                    _ => return Err("Invalid thinking mode".into()),
                }
            }
            body = json!({(key):current});
            "/api/settings".into()
        }
        "add-model" | "delete-model" | "disable-model" | "enable-model" | "enable-models"
        | "disable-models" => {
            use jsval::text::encode_uri_component as encode;
            let alias = pages::provider::alias(target);
            let model = f("model").trim();
            if target.is_empty()
                || (model.is_empty() && !matches!(action, "enable-models" | "disable-models"))
                || model.len() > 512
                || model.chars().any(char::is_control)
            {
                return Err("Invalid model ID".into());
            }
            let query = format!("providerAlias={}", encode(alias));
            match action {
                "add-model" => {
                    body = json!({"providerAlias":alias,"id":model,"name":if name.is_empty(){model}else{name},"upstreamModelId":f("upstream")});
                    "/api/models/custom".into()
                }
                "delete-model" => format!("/api/models/custom?{query}&id={}", encode(model)),
                "enable-model" => format!("/api/models/disabled?{query}&id={}", encode(model)),
                "enable-models" => format!("/api/models/disabled?{query}"),
                _ => {
                    let ids = if action == "disable-models" {
                        if f("confirmed") != "yes" {
                            return Err("Confirmation required".into());
                        }
                        pages::provider::catalog(c, target)
                            .await?
                            .into_iter()
                            .map(|row| row.0)
                            .collect::<Vec<String>>()
                    } else {
                        vec![model.to_owned()]
                    };
                    body = json!({"providerAlias":alias,"ids":ids});
                    "/api/models/disabled".into()
                }
            }
        }
        "delete-account" => format!("/api/providers/{target}"),
        "delete-node" => format!("/api/provider-nodes/{target}"),
        "delete-pool" => format!("/api/proxy-pools/{target}"),
        "test-batch" if matches!(target, "oauth" | "free" | "apikey") => {
            body = json!({"mode":target});
            "/api/providers/test-batch".into()
        }
        "test-account" => format!("/api/providers/{target}/test"),
        "test-pool" => format!("/api/proxy-pools/{target}/test"),
        "test-quota" => format!("/api/usage/{target}"),
        "token-account" if crate::api::oauth::supports_token(target) => {
            body = json!({"name":name,"accessToken":f("accessToken"),"refreshToken":f("refreshToken"),"projectId":f("projectId")});
            format!("/api/oauth/import-access/{target}")
        }
        "account" => {
            let aws = if matches!(target, "bedrock" | "bedrock-xai") { Some(aws_data()?) } else { None };
            pages::account::add(c, target, &fields, aws).await?;
            return Ok(redirect(&c.path));
        }
        "edit-node" => {
            let api_type = if f("apiType") == "responses" { "responses" } else { "chat" };
            body = json!({"name":name,"prefix":f("prefix"),"baseUrl":f("baseUrl"),"apiType":api_type});
            format!("/api/provider-nodes/{target}")
        }
        "node" => {
            let api_type = if f("apiType") == "responses" { "responses" } else { "chat" };
            body = json!({"name":name,"baseUrl":f("baseUrl"),"prefix":f("prefix"),"type":f("type"),"apiType":api_type});
            "/api/provider-nodes".into()
        }
        "pool" => {
            body = json!({"name":name,"proxyUrl":f("proxyUrl"),"noProxy":f("noProxy"),"strictProxy":f("strict")=="on"});
            "/api/proxy-pools".into()
        }
        "combo" | "edit-combo" => {
            if list("models").is_empty() {
                return Err("Add at least one model".into());
            }
            body = json!({"name":name,"models":list("models")});
            if !f("kind").is_empty() {
                body.set("kind", f("kind"))
            }
            if action == "combo" {
                "/api/combos".into()
            } else {
                format!("/api/combos/{target}")
            }
        }
        "reset-tool" => {
            if !pages::tools::TOOLS.iter().any(|(k, _)| *k == target) {
                return Err("Unknown tool".into());
            }
            format!("/api/cli-tools/{target}-settings")
        }
        "reset-pricing" => "/api/pricing".into(),
        "price-model" => {
            let (provider, model) = (f("provider"), f("model"));
            if provider.is_empty() || model.is_empty() {
                return Err("Select a provider and model".into());
            }
            let now = c.get("/api/pricing").await?;
            let mut prices = json!({});
            for field in ["input", "output", "cached", "reasoning", "cache_creation"] {
                if !f(field).is_empty() {
                    let n = f(field)
                        .parse::<f64>()
                        .ok()
                        .filter(|n| n.is_finite() && *n >= 0.)
                        .ok_or("Invalid price")?;
                    prices.set(field, json!(n));
                } else if now.at(provider).at(model).at(field).is_number() {
                    // The built-in price would come back without a word.
                    return Err("Enter a number in every field that had a price. 0 means free.".into());
                }
            }
            body = json!({(provider):{(model):prices}});
            "/api/pricing".into()
        }
        "pxpipe-settings" => {
            for name in ["pxpipeMinChars", "pxpipeTimeoutMs"] {
                let n = f(name)
                    .parse::<u32>()
                    .ok()
                    .filter(|&n| n > 0)
                    .ok_or("Enter a positive number")?;
                body.set(name, json!(n));
            }
            "/api/settings".into()
        }
        "pxpipe" if matches!(target, "start" | "stop" | "restart" | "install" | "health") => {
            format!("/api/pxpipe/{target}")
        }
        "clear-log" => "/api/translator/console-logs".into(),
        "shutdown" => "/api/version/shutdown".into(),
        "headroom" if matches!(target, "start" | "stop" | "restart") => {
            format!("/api/headroom/{target}")
        }
        "oauth" if crate::api::oauth::has_login(target) => return authorize(c, target, "", Value::Null, f("reconnect")).await,
        "oauth-gitlab" => {
            if f("clientId").trim().is_empty() {
                return Err("Enter the application ID".into());
            }
            let meta = json!({"baseUrl": f("baseUrl").trim(), "clientId": f("clientId").trim(), "clientSecret": f("clientSecret").trim()});
            return authorize(c, "gitlab", "", meta, "").await;
        }
        "finish-oauth" => return finish_oauth(c, target, f("answer").trim()).await,
        "wait-oauth" => return wait_oauth(c, target).await,
        "mimo-account" => return mimo_account(c, f("region")).await,
        "wait-mimo" => return wait_mimo(c, target).await,
        "kiro-idc" => {
            if f("startUrl").trim().is_empty() || f("region").trim().is_empty() {
                return Err("Enter your AWS portal URL and region".into());
            }
            let params = form_urlencoded::Serializer::new(String::new())
                .append_pair("authMethod", "idc")
                .append_pair("startUrl", f("startUrl").trim())
                .append_pair("region", f("region").trim())
                .finish();
            return authorize(c, "kiro", &params, Value::Null, f("reconnect")).await;
        }
        "kiro-social" if matches!(target, "google" | "github") => return social(c, target, f("reconnect")).await,
        "finish-social" => return finish_social(c, target, f("callback")).await,
        "finish-mimo" => return finish_mimo(c, target).await,
        "load-step" => {
            let step = target
                .parse::<usize>()
                .ok()
                .filter(|n| (1..=7).contains(n))
                .ok_or("Invalid step")?;
            let file = crate::api::translator::FILES[step - 1];
            let data = c.get(&format!("/api/translator/load?file={file}")).await?;
            return Ok(c.page(
                "Translator",
                file,
                format!("<pre>{}</pre>", esc(data.at("content").text())),
            ));
        }
        "translate" | "send-step" => {
            let data = jsval::parse(f("body")).ok_or("Invalid JSON")?;
            if action == "send-step" {
                let input = json!({"provider":f("provider"),"model":f("model"),"body":data});
                let res = c.call("POST", "/api/translator/send", input).await;
                let text = to_bytes(res.into_body(), 8 << 20)
                    .await
                    .map_err(|_| "Response too large")?;
                return Ok(c.page(
                    "Provider Response",
                    "",
                    format!("<pre>{}</pre>", esc(&String::from_utf8_lossy(&text))),
                ));
            }
            let step = f("step").parse::<u32>().map_err(|_| "Invalid step")?;
            let data = if step == 3 {
                json!({"body":data,"provider":f("provider"),"model":f("model")})
            } else {
                data
            };
            body = json!({"step":step,"body":data});
            "/api/translator/translate".into()
        }
        "chat" => {
            body = json!({"model":f("model"),"messages":[{"role":"user","content":f("prompt")}],"stream":false});
            "/api/v1/chat/completions".into()
        }
        _ => return Err("Unknown action".into()),
    };
    if method == "GET" {
        body = Value::Null
    }
    let result = c.json(method, &endpoint, body).await?;
    if action == "test-batch" {
        let mut report = String::new();
        for row in result.at("results").items() {
            let status = if row.at("valid").truthy() {
                "Connected"
            } else {
                row.at("error").non_empty().unwrap_or("Failed")
            };
            report += &format!(
                "{} · {} — {}\n",
                row.at("provider").text(),
                row.at("connectionName").text(),
                status
            );
        }
        if report.is_empty() {
            report += "No active connections";
        }
        return Ok(c.notice(
            &report,
            result.at("summary").at("failed").as_u64().unwrap_or(0) == 0,
        ));
    }
    if action == "pxpipe" && target == "health" {
        return Ok(c.notice(
            if result.at("healthy").truthy() {
                "PXPIPE is healthy"
            } else {
                "PNG rendering failed"
            },
            result.at("healthy").truthy(),
        ));
    }
    if matches!(action, "combo" | "edit-combo") {
        let mut strategies = c.get("/api/settings").await?.at("comboStrategies").clone();
        if !strategies.is_object() {
            strategies = json!({})
        }
        let mut strategy = strategies.at(name).clone();
        if !strategy.is_object() {
            strategy = json!({})
        }
        strategy.set("fallbackStrategy", f("strategy"));
        strategy.set("leadModel", f("lead").trim());
        strategy.set("judgeModel", f("judge").trim());
        strategies.set(name, strategy);
        c.json(
            "PATCH",
            "/api/settings",
            json!({"comboStrategies":strategies}),
        )
        .await?;
    }
    match action{
        "key"=>Ok(c.page("API Keys","",format!("<section class=\"lg-surface\"><h2>API key created</h2><div class=\"line\"><code>{}</code>{}</div><p><a class=\"action\" href=\"/dashboard/endpoint\">Back to your keys</a></p></section>",esc(result.at("key").text()),pages::copy(result.at("key").text(),"Copy key")))),
        "test-account"=>{
            let works=result.at("valid").truthy();
            Ok(c.tell(&verdict(works,result.at("error").non_empty()),works,works))
        }
        // The other prices on the page may be typed already.
        "price-model"=>Ok(c.tell(&lit("Saved"),true,false)),
        "translate"|"test-pool"|"test-quota"=>Ok(c.notice(&jsval::stringify_pretty(&result,2),true)),
        "chat"=>Ok(c.page("Basic Chat","",pages::chat::chat(f("model"),f("prompt"),result.at("choices").nth(0).at("message").at("content").text()))),
        "shutdown"=>Ok(data_page("Shutdown",r#"<div class="min-h-dvh flex flex-col items-center justify-center gap-2 bg-bg text-center p-4"><h1 class="text-2xl font-semibold text-text-main">ROrchestrator is closed</h1><p class="text-text-muted">Shutting down... Start the program again to open the dashboard.</p></div>"#,c.dark)),
        "delete-node" if c.path.starts_with("/dashboard/providers/") => Ok(redirect("/dashboard/providers")),
        "node" if c.path.starts_with("/dashboard/providers") && !result.at("node").at("type").eq_str("custom-embedding") => {
            Ok(redirect(&result.at("node").at("id").non_empty().map_or("/dashboard/providers".into(), |id| format!("/dashboard/providers/{id}"))))
        }
        _=>Ok(redirect(&c.path))
    }
}

struct Pending {
    expires: Instant,
    provider: String,
    grant: Value,
    session: Option<String>,
}
static PENDING: LazyLock<Mutex<HashMap<String, Pending>>> = LazyLock::new(Default::default);

async fn social(c: &Context, provider: &str, reconnect: &str) -> Result<Response> {
    let mut grant = c
        .get(&format!(
            "/api/oauth/kiro/social-authorize?provider={provider}"
        ))
        .await?;
    grant.set("reconnectConnectionId", reconnect);
    let id = jsval::env::uuid();
    let url = esc(grant.at("authUrl").text());
    store(
        id.clone(),
        Pending {
            expires: Instant::now() + Duration::from_secs(300),
            provider: "kiro-social".into(),
            grant,
            session: auth::session_token(&c.headers),
        },
    )?;
    let finish = pages::form(
        "finish-social",
        &id,
        r#"<label>Callback URL<input name="callback" type="password" autocomplete="off" required></label>"#,
        "Finish sign-in",
    );
    Ok(c.page("Sign in to Kiro","",format!(r#"<section class="lg-surface"><a class="action primary" target="_blank" rel="noopener noreferrer" href="{url}">Continue to {provider}</a><p>After signing in, copy the kiro:// callback URL from the browser and paste it here. This link expires in five minutes.</p>{finish}</section>"#)))
}
fn take_login(c: &Context, id: &str, key: &str) -> Result<Pending> {
    let mut m = PENDING.lock().map_err(|_| "Authorization unavailable")?;
    let p = m.get(id).ok_or("Sign-in expired")?;
    if p.provider != key
        || p.session != auth::session_token(&c.headers)
        || p.expires <= Instant::now()
    {
        return Err("Invalid sign-in".into());
    }
    m.remove(id).ok_or_else(|| "Sign-in expired".into())
}
async fn finish_social(c: &Context, id: &str, text: &str) -> Result<Response> {
    let url = url::Url::parse(text.trim()).map_err(|_| "Invalid Kiro callback")?;
    if url.scheme() != "kiro"
        || !url
            .host_str()
            .is_some_and(|h| h.eq_ignore_ascii_case("kiro.kiroAgent"))
        || url.path() != "/authenticate-success"
    {
        return Err("Invalid Kiro callback".into());
    }
    let get = |key: &str| {
        url.query_pairs()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.into_owned())
            .unwrap_or_default()
    };
    let mut p = take_login(c, id, "kiro-social")?;
    if !p.grant.at("state").eq_str(&get("state")) || get("code").is_empty() {
        return Err("Kiro callback did not match this sign-in".into());
    }
    p.grant.set("code", get("code"));
    c.json("POST", "/api/oauth/kiro/social-exchange", p.grant)
        .await?;
    Ok(redirect("/dashboard/providers/kiro"))
}
async fn finish_mimo(c: &Context, id: &str) -> Result<Response> {
    let p = take_login(c, id, "xiaomi-mimo")?;
    let state = p.grant.at("state").text();
    let status = c
        .get(&format!("/api/oauth/xiaomi-mimo/poll-status?state={state}"))
        .await?;
    if status.at("status").eq_str("pending") {
        let page = mimo_page(c, id, &p.grant);
        store(id.to_owned(), p)?;
        return Ok(page);
    }
    c.json(
        "POST",
        "/api/oauth/xiaomi-mimo/exchange",
        json!({"state":state}),
    )
    .await?;
    Ok(redirect("/dashboard/providers/xiaomi-mimo"))
}
fn mimo_page(c: &Context, id: &str, data: &Value) -> Response {
    c.page("Sign in to Xiaomi","",format!(r#"<section class="lg-surface"><a class="action primary" target="_blank" rel="noopener noreferrer" href="{}">Continue to Xiaomi</a>{}</section>"#,esc(data.at("authorizeUrl").text()),pages::form("finish-mimo",id,"","Check sign-in")))
}

/// Opens a sign-in. `meta` is what the exchange needs besides the code, and `reconnect` the account
/// that it should renew.
async fn authorize(c: &Context, provider: &str, params: &str, meta: Value, reconnect: &str) -> Result<Response> {
    if crate::api::oauth::device_login(provider) {
        let mut data = c
            .get(&format!("/api/oauth/{provider}/device-code?{params}"))
            .await?;
        data.set("reconnectConnectionId", reconnect);
        let expires = data.at("expires_in").as_u64().unwrap_or(600).clamp(1, 1800);
        let id = jsval::env::uuid();
        let page = device_page(c, &id, &data)?;
        store(
            id,
            Pending {
                expires: Instant::now() + Duration::from_secs(expires),
                provider: provider.into(),
                grant: data,
                session: auth::session_token(&c.headers),
            },
        )?;
        return Ok(page);
    }
    let listener = matches!(provider, "zed" | "google-ai-plan" | "trae" | "windsurf");
    let redirect_uri = match provider {
        _ if listener => c
            .get(&format!("/api/oauth/{provider}/start-proxy"))
            .await?
            .at("callbackUrl")
            .non_empty()
            .ok_or("Cannot start sign-in callback")?
            .to_owned(),
        "codex" => "http://localhost:1455/auth/callback".into(),
        "chatgpt" => "http://127.0.0.1:1456/auth/callback".into(),
        "xai" => "http://127.0.0.1:56121/callback".into(),
        // Services only send people back to their own computer. From another one the address is pasted.
        _ if !c.local => format!("http://localhost:{}/callback", crate::port()),
        _ => format!("{}/callback", c.origin()),
    };
    let own = ["baseUrl", "clientId"].into_iter().filter_map(|key| Some((key, meta.at(key).non_empty()?)));
    let params = form_urlencoded::Serializer::new(String::new())
        .append_pair("redirect_uri", &redirect_uri)
        .append_pair("dashboard", "1")
        .extend_pairs(own)
        .finish();
    let mut data = c
        .get(&format!("/api/oauth/{provider}/authorize?{params}"))
        .await?;
    let url = data
        .at("authUrl")
        .non_empty()
        .or_else(|| data.at("authorizeUrl").non_empty())
        .ok_or("This provider needs device sign-in")?;
    if !url::Url::parse(url).is_ok_and(|u| u.scheme() == "https") {
        return Err("Invalid authorization URL".into());
    }
    let url = url.to_owned();
    let state = data.at("state").non_empty().ok_or("Missing OAuth state")?.to_owned();
    let state = state.as_str();
    data.set("reconnectConnectionId", reconnect);
    if meta.is_object() {
        data.set("meta", meta);
    }
    let mut problem = "";
    if provider == "xiaomi-mimo" {
        let id = jsval::env::uuid();
        let page = mimo_page(c, &id, &data);
        store(
            id,
            Pending {
                provider: provider.into(),
                grant: data,
                expires: Instant::now() + Duration::from_secs(300),
                session: auth::session_token(&c.headers),
            },
        )?;
        return Ok(page);
    }
    if listener {
        let result = c
            .json(
                "POST",
                &format!("/api/oauth/{provider}/register-session"),
                data.clone(),
            )
            .await?;
        if !result.at("success").truthy() {
            return Err("Unable to register callback".into());
        }
    } else if data.at("fixedPort").truthy() {
        let query = form_urlencoded::Serializer::new(String::new())
            .append_pair("app_port", &crate::port().to_string())
            .append_pair("state", state)
            .append_pair("code_verifier", data.at("codeVerifier").text())
            .append_pair("redirect_uri", &redirect_uri)
            .append_pair("nonce", data.at("nonce").text())
            .append_pair("reconnect_connection_id", reconnect)
            .finish();
        let result = c
            .get(&format!("/api/oauth/{provider}/start-proxy?{query}"))
            .await?;
        if !result.at("serverSide").truthy() {
            problem = "Another program uses the address that the service answers to, so this page cannot finish by itself. Paste the address below after you signed in.";
        }
    }
    store(
        state.to_owned(),
        Pending {
            expires: Instant::now() + Duration::from_secs(600),
            provider: provider.into(),
            grant: data.clone(),
            session: auth::session_token(&c.headers),
        },
    )?;
    Ok(browser_page(c, state, &url, problem))
}

/// The page of a sign-in in the browser. It goes on by itself when the service has answered; where
/// the answer cannot arrive, the address is pasted.
fn browser_page(c: &Context, state: &str, url: &str, problem: &str) -> Response {
    let paste = pages::form(
        "finish-oauth",
        state,
        r#"<label>Address or code<input class="lg-inset" name="answer" type="password" autocomplete="off" required></label>"#,
        "Finish sign-in",
    );
    let open = if c.local && problem.is_empty() { "" } else { " open" };
    let note = if problem.is_empty() { String::new() } else { format!("<p>{}</p>", lit(problem)) };
    c.page("Sign in", "", format!(
        r#"<section class="lg-surface">{note}<a class="action primary" target="_blank" rel="noopener noreferrer" href="{}">Continue to provider</a>{}<details{open}><summary>The browser shows an error, or a code</summary><p>Copy the whole address from the address bar of that page, or the code that it shows, and paste it here. This is also the way when you use the dashboard from another computer.</p>{paste}</details></section>"#,
        esc(url),
        waiting("wait-oauth", state, 3)
    ))
}

/// A form that a script sends again and again until there is an answer; a button without scripts.
fn waiting(action: &str, id: &str, seconds: u64) -> String {
    pages::form(action, id, r#"<p role="status" data-wait hidden>Waiting for the sign-in…</p>"#, "Check sign-in")
        .replacen("<form ", &format!(r#"<form data-poll="{seconds}" "#), 1)
}

/// What a sign-in was started with, if this session started it.
fn started(c: &Context, id: &str) -> Result<(String, Value)> {
    let items = PENDING.lock().map_err(|_| "Authorization unavailable")?;
    let p = items.get(id).filter(|p| p.expires > Instant::now() && p.session == auth::session_token(&c.headers));
    p.map(|p| (p.provider.clone(), p.grant.clone())).ok_or_else(|| "This sign-in has expired. Start it again.".into())
}

fn forget(id: &str) {
    if let Ok(mut items) = PENDING.lock() {
        items.remove(id);
    }
}

/// Whether the service has answered to one of the addresses that wait for it.
async fn wait_oauth(c: &Context, state: &str) -> Result<Response> {
    // Finished in the other tab, which took it out of the list.
    let Ok((provider, grant)) = started(c, state) else { return Ok(redirect(&c.path)) };
    let url = grant.at("authUrl").text();
    if crate::api::oauth::listens(&provider) {
        let found = c.get(&format!("/api/oauth/{provider}/poll-status?state={}", jsval::text::encode_uri_component(state))).await?;
        match found.at("status").text() {
            "done" => {
                forget(state);
                return Ok(redirect(&format!("/dashboard/providers/{provider}")));
            }
            "error" => {
                forget(state);
                return Err(found.at("error").non_empty().unwrap_or("The sign-in failed").into());
            }
            _ => {}
        }
    }
    Ok(browser_page(c, state, url, ""))
}

/// The code in what somebody pasted: an address with it, or the code alone.
fn pasted(provider: &str, state: &str, text: &str) -> Result<(String, Option<String>)> {
    let Ok(url) = url::Url::parse(text) else {
        let code = text.split_once('#').filter(|(_, own)| *own == state).map_or(text, |(code, _)| code);
        return if code.is_empty() || code.contains(char::is_whitespace) { Err("Paste the whole address, or only the code".into()) } else { Ok((code.into(), None)) };
    };
    let get = |name: &str| url.query_pairs().find(|(k, v)| k == name && !v.is_empty()).map(|(_, v)| v.into_owned());
    if let Some(error) = get("error_description").or_else(|| get("error")) {
        return Err(format!("The service answered: {error}"));
    }
    if get("state").is_some_and(|own| own != state) {
        return Err("This address belongs to another sign-in. Use the last page that you opened.".into());
    }
    // Zed sends the sealed token as it is, for the whole query to be read.
    if provider == "zed" && url.query().is_some() {
        return Ok((format!("{}?{}", url.path(), url.query().unwrap_or_default()), None));
    }
    let code = get("code").or_else(|| get("token")).ok_or("This address has no code. Copy it after you signed in.")?;
    Ok((code, get("client_id")))
}

#[test]
fn an_address_or_a_code_can_be_pasted() {
    let of = |provider: &str, text: &str| pasted(provider, "s1", text);
    assert_eq!(of("codex", "http://localhost:1455/auth/callback?code=a%2Fb&state=s1"), Ok(("a/b".into(), None)));
    assert_eq!(of("chatgpt", "http://127.0.0.1:1456/auth/callback?code=c&state=s1&client_id=app_1"), Ok(("c".into(), Some("app_1".into()))));
    assert_eq!(of("claude", "code-1#s1"), Ok(("code-1".into(), None)));
    assert_eq!(of("xai", "plain"), Ok(("plain".into(), None)));
    assert_eq!(of("zed", "http://127.0.0.1:58443/?user_id=1&access_token=x"), Ok(("/?user_id=1&access_token=x".into(), None)));
    for wrong in ["", "two words", "http://localhost/callback", "http://localhost/callback?code=c&state=other", "http://localhost/callback?error=access_denied&state=s1"] {
        assert!(of("codex", wrong).is_err(), "{wrong}");
    }
}

/// Finishes a sign-in with what was pasted. A mistake can be corrected: the attempt stays.
async fn finish_oauth(c: &Context, state: &str, text: &str) -> Result<Response> {
    let (provider, mut grant) = started(c, state)?;
    let (code, client_id) = pasted(&provider, state, text)?;
    grant.set("code", code);
    if let Some(id) = client_id {
        grant.set("meta", json!({"clientId": id}));
    }
    c.json("POST", &format!("/api/oauth/{provider}/exchange"), grant).await?;
    forget(state);
    if crate::api::oauth::listens(&provider) {
        let _ = c.get(&format!("/api/oauth/{provider}/stop-proxy")).await;
    }
    Ok(redirect(&format!("/dashboard/providers/{provider}")))
}

/// The Xiaomi account itself, for the models that run on its weekly quota.
async fn mimo_account(c: &Context, region: &str) -> Result<Response> {
    let mut data = c.json("POST", "/api/oauth/xiaomi-mimo/login/start", json!({"region": region})).await?;
    let id = data.at("state").text().to_owned();
    let page = mimo_account_page(c, &id, data.at("pageUrl").text());
    data.del("success");
    let pending = Pending {
        expires: Instant::now() + Duration::from_secs(840),
        provider: "mimo-account".into(),
        grant: data,
        session: auth::session_token(&c.headers),
    };
    store(id, pending)?;
    Ok(page)
}

fn mimo_account_page(c: &Context, id: &str, url: &str) -> Response {
    c.page("Sign in to Xiaomi", "", format!(
        r#"<section class="lg-surface"><p>The page runs through this computer, and the sign-in stays in the local database.</p><a class="action primary" target="_blank" rel="noopener noreferrer" href="{}">Open the sign-in page</a>{}</section>"#,
        esc(url),
        waiting("wait-mimo", id, 3)
    ))
}

async fn wait_mimo(c: &Context, id: &str) -> Result<Response> {
    let (_, grant) = started(c, id)?;
    let found = c.get(&format!("/api/oauth/xiaomi-mimo/login/status?state={id}")).await;
    let found = found.map_err(|_| "This sign-in has expired. Start it again.")?;
    if found.at("status").eq_str("pending") {
        return Ok(mimo_account_page(c, id, grant.at("pageUrl").text()));
    }
    forget(id);
    let body = json!({
        "apiKey": "", "uid": found.at("userId"), "region": found.at("region"),
        "mimoPassToken": found.at("passToken"), "mimoUserId": found.at("userId"), "mimoCUserId": found.at("cUserId"),
    });
    c.json("POST", "/api/oauth/xiaomi-mimo/api-key", body).await?;
    Ok(redirect("/dashboard/providers/xiaomi-mimo"))
}

fn store(id: String, p: Pending) -> Result<()> {
    let mut items = PENDING.lock().map_err(|_| "Authorization unavailable")?;
    items.retain(|_, v| v.expires > Instant::now());
    if items.len() >= 128 {
        return Err("Too many pending sign-ins".into());
    }
    items.insert(id, p);
    Ok(())
}

fn device_page(c: &Context, id: &str, data: &Value) -> Result<Response> {
    let url = data
        .at("verification_uri_complete")
        .non_empty()
        .or_else(|| data.at("verification_uri").non_empty())
        .ok_or("Missing device verification URL")?;
    if !url::Url::parse(url).is_ok_and(|u| u.scheme() == "https") {
        return Err("Invalid verification URL".into());
    }
    let hint = if let Some(code) = data.at("user_code").non_empty() {
        format!("Enter <code>{}</code> on the provider page.", esc(code))
    } else {
        "Sign in on the provider page, then return here.".to_string()
    };
    let every = data.at("interval").as_u64().unwrap_or(5).clamp(2, 60);
    Ok(c.page("Device login","",format!(r#"<section class="lg-surface"><p>{hint}</p><a class="action primary" href="{}" target="_blank" rel="noopener noreferrer">Open provider</a>{}</section>"#,esc(url),waiting("poll-device",id,every))))
}

async fn poll_device(c: &Context, id: &str) -> Result<Response> {
    let mut p = {
        let mut items = PENDING.lock().map_err(|_| "Authorization unavailable")?;
        let item = items.get(id).ok_or("Sign-in expired")?;
        if item.expires <= Instant::now()
            || item.session != auth::session_token(&c.headers)
            || !crate::api::oauth::device_login(&item.provider)
        {
            return Err("Sign-in expired".into());
        }
        items.remove(id).ok_or("Sign-in expired")?
    };
    let data = &p.grant;
    let body = json!({"deviceCode":data.at("device_code"),"codeVerifier":data.at("codeVerifier"),"extraData":data,"reconnectConnectionId":data.at("reconnectConnectionId")});
    // A request that got lost does not end the sign-in: the service still waits for the user.
    let result = c
        .json("POST", &format!("/api/oauth/{}/poll", p.provider), body)
        .await
        .unwrap_or_else(|_| json!({"pending": true}));
    if result.at("success").truthy() {
        return Ok(redirect(&format!("/dashboard/providers/{}", p.provider)));
    }
    let error = result.at("error").text();
    if !result.at("pending").truthy() && !matches!(error, "poll_failed" | "request_failed") {
        let why = result.at("errorDescription").non_empty().or(result.at("error").non_empty());
        return Err(why.map_or("The service declined the sign-in".into(), |why| format!("The service declined the sign-in: {why}")));
    }
    if error == "slow_down" {
        let every = p.grant.at("interval").as_u64().unwrap_or(5) + 5;
        p.grant.set("interval", every);
    }
    let page = device_page(c, id, &p.grant)?;
    store(id.into(), p)?;
    Ok(page)
}

pub(super) async fn callback(c: &Context) -> Result<Response> {
    let state = c.query.get("state").ok_or("Missing OAuth state")?;
    let code = c
        .query
        .get("code")
        .or_else(|| c.query.get("token"))
        .ok_or("Authorization cancelled or missing code")?;
    let mut pending = {
        let mut items = PENDING.lock().map_err(|_| "Authorization unavailable")?;
        let grant = items.get(state).ok_or("Unknown sign-in request")?;
        if grant.expires <= Instant::now() {
            items.remove(state);
            return Err("Sign-in expired".into());
        }
        if grant.session != auth::session_token(&c.headers) {
            // The desktop's system browser has a separate cookie jar. Send
            // only a validated callback to the webview. The original session
            // is still required there and the grant can be consumed once.
            if c.peer.0.ip().is_loopback()
                && !c.headers.contains_key("x-real-ip")
                && !c.query.contains_key("desktop")
                && let Some(tell) = crate::ON_CALLBACK.get()
            {
                let query = form_urlencoded::Serializer::new(String::new())
                    .append_pair("state", state)
                    .append_pair("code", code)
                    .append_pair("desktop", "1")
                    .finish();
                drop(items);
                tell(&query);
                return Ok(data_page(
                    "Sign in",
                    "<p>Return to the ROrchestrator window to finish signing in.</p>",
                    c.dark,
                ));
            }
            return Err("Sign-in opened in a different session".into());
        }
        items.remove(state).ok_or("Unknown sign-in request")?
    };
    pending.grant.set("code", code.as_str());
    c.json(
        "POST",
        &format!("/api/oauth/{}/exchange", pending.provider),
        pending.grant,
    )
    .await?;
    Ok(redirect(&format!(
        "/dashboard/providers/{}",
        pending.provider
    )))
}
