//! Recorded calls of the JavaScript executors and their helpers.

use base64::Engine;
use http::{HeaderMap, HeaderName};
use jsval::Js;
use rorchestrator_exec::http::connection_proxy_url;
use rorchestrator_exec::executors::{bedrock, chatgpt, codex, commandcode, default, google, iflow, kimchi, opencode_go, small, xiaomi_mimo};
use rorchestrator_exec::{ExecRequest, attribution, aws, error, gemini_long_decode, refresh_providers, token_refresh};
use rorchestrator_providers::provider::is_anthropic_compatible;
use rorchestrator_translator::request::openai_to_commandcode::session_uuid;
use parity::{Case, Outcome, Suite};
use serde_json::Value;

/// Providers the old app keeps, whose cases check a client imitation.
const NOT_PORTED: [&str; 9] = [
    "antigravity", "claude", "codebuddy-cn", "codebuddy-intl", "cursor", "grok-cli", "kiro", "opencode", "qoder",
];

fn default_case(c: &Case) -> Outcome {
    let provider = c.this.at("provider").text();
    let config = c.this.at("config");
    if NOT_PORTED.contains(&provider) {
        return c.skip("provider stays with the old app");
    }
    if provider.starts_with("bedrock") {
        return c.skip("Bedrock has its own executor");
    }
    match c.f.rsplit('.').next().unwrap_or("") {
        "buildUrl" => match default::build_url(provider, config, c.str(0), c.arg(1).truthy(), c.arg(3)) {
            Ok(url) => c.ret(url),
            Err(e) => c.threw(e.message),
        },
        "buildHeaders" => {
            let stream = !c.has_arg(1) || c.arg(1).truthy();
            let mut headers = default::build_headers(provider, config, c.arg(0), stream, c.str(3), c.arg(4));
            // These name the machine.
            for name in ["X-Msh-Device-Name", "X-Msh-Device-Model", "X-Msh-Os-Version", "X-Mavis-Timezone-Offset"] {
                if let Some(recorded) = c.result.as_ref().and_then(|r| r.get(name)).filter(|_| headers.get(name).is_some()) {
                    headers[name] = recorded.clone();
                }
            }
            if c.result.as_ref().is_some_and(|r| r.at("X-Msh-Platform").eq_str("9router")) {
                assert_eq!(headers["X-Msh-Platform"], "rorchestrator");
                headers["X-Msh-Platform"] = "9router".into();
                assert_eq!(headers["X-Msh-Version"], attribution::APP_VERSION);
                headers["X-Msh-Version"] = "0.6.5".into();
            }
            let official = c.result.as_ref().is_some_and(|r| r.at("Accept-Encoding").truthy());
            if is_anthropic_compatible(provider) && official {
                return c.known("the Claude Code beta flag is left out of API-key requests");
            }
            if provider.starts_with("cline") {
                return c.known("the Node version header is \"unknown\"; wire.rs compares the rest");
            }
            c.ret(headers)
        }
        "transformRequest" => {
            let stream = c.arg(2) == &Value::Bool(true);
            let body = c.arg(1).clone();
            let mut out = default::transform_request(provider, config, c.str(0), body, stream, c.arg(3));
            // Golden calls predate the rename. Validate generated Nous tags
            // against the new brand before comparing the rest of the body.
            if let Some(tags) = out.get_mut("tags").and_then(Value::as_array_mut) {
                for (idx, tag) in tags.iter_mut().enumerate() {
                    let Some(expected) = c.result.as_ref().and_then(|v| v.get("tags")?.get(idx)) else { continue };
                    if matches!(expected.text(), "product=9router" | "client=9router" | "user=9router")
                        && !c.arg(1).at("tags").items().contains(expected)
                    {
                        assert_eq!(tag.text(), expected.text().replace("9router", "rorchestrator"));
                        *tag = expected.clone();
                    }
                }
            }
            c.ret(out)
        }
        other => c.skip(format!("{other} is not called")),
    }
}

fn request(c: &Case) -> ExecRequest {
    ExecRequest {
        provider: c.this.at("provider").text().into(),
        model: c.str(0).into(),
        body: c.arg(1).clone(),
        ..Default::default()
    }
}

#[test]
fn recorded_cases() {
    Suite::new()
        .module("open-sse/executors/default.js", default_case)
        .module("open-sse/executors/chatgpt.js", |c| match c.f.as_str() {
            "prepareChatGptRequest" => match chatgpt::prepare_request(c.str(0), c.arg(1)) {
                Some(body) => c.ret(body),
                // The text of the error is not used.
                None => c.threw(c.threw.clone().unwrap_or_default()),
            },
            _ => {
                let mut headers = chatgpt::build_headers(c.arg(0));
                assert_eq!(headers["User-Agent"], "ROrchestrator");
                if c.result.as_ref().is_some_and(|v| v.at("User-Agent").eq_str("9Router")) {
                    headers["User-Agent"] = "9Router".into();
                }
                c.ret(headers)
            }
        })
        .module("open-sse/executors/commandcode.js", |c| match c.f.as_str() {
            "parseCommandCodeError" if c.threw.is_some() => {
                c.known("a message that is not text gets an error; the JS calls toLowerCase on it")
            }
            "parseCommandCodeError" if !c.arg(0).at("type").eq_str("error") => c.skip("only called for errors"),
            "parseCommandCodeError" => {
                let (status, message, kind) = commandcode::parse_stream_error(c.arg(0));
                // The JS puts the message into this text one step later.
                let recorded = c.result.as_ref().map_or(&Value::Null, |r| r.at("message"));
                let same = message == format!("[CommandCode error: {}]", jsval::js_string(recorded));
                let message = if same { recorded.clone() } else { message.into() };
                c.ret(serde_json::json!({"statusCode": status, "message": message, "type": kind}))
            }
            "CommandCodeExecutor.parseError" => {
                let own = c.result.as_ref().map_or(0.0, |r| jsval::to_number(r.at("status")));
                if !(200.0..=599.0).contains(&own) || own.fract() != 0.0 {
                    return c.known("a code that is no HTTP status is not used as one");
                }
                if !c.result.as_ref().is_some_and(|r| r.at("message").is_string()) {
                    return c.known("a message that is not text becomes text");
                }
                let error = commandcode::parse_error(c.arg(0).at("status").as_u64().unwrap() as u16, c.str(1));
                let empty = c.str(1).is_empty() || error.message == "X";
                let message = if empty { c.arg(0).at("statusText").clone() } else { error.message.into() };
                c.ret(serde_json::json!({"status": error.status, "message": message}))
            }
            _ if c.arg(1).is_null() => c.skip("there is always a body"),
            _ => c.ret(commandcode::transform_request(c.arg(1).clone())),
        })
        .module("open-sse/shared/commandCodeHeaders.js", |c| match c.f.as_str() {
            "slugifyPath" => c.ret(commandcode::slugify_path(c.str(0))),
            _ => c.ret(session_uuid(c.str(0))),
        })
        .module("open-sse/executors/iflow.js", |c| {
            let stream = c.arg(if c.f.ends_with("buildHeaders") { 1 } else { 2 }).truthy();
            c.ret(match c.f.as_str() {
                "IFlowExecutor.buildHeaders" => iflow::build_headers(c.this.at("config"), c.arg(0), stream),
                _ => iflow::transform_request(c.arg(1).clone(), stream),
            })
        })
        .module("open-sse/executors/bedrock.js", |c| match c.f.as_str() {
            "BedrockExecutor.buildUrl" if !c.arg(3).at("providerSpecificData").at("region").truthy() => {
                c.skip("the region came from the environment of the recording")
            }
            "BedrockExecutor.buildUrl" => {
                let provider = c.this.at("provider").text();
                match bedrock::build_url(provider, c.str(0), c.arg(1).truthy(), c.arg(3)) {
                    Ok(url) => c.ret(url),
                    Err(e) => c.threw(e.message),
                }
            }
            "BedrockExecutor.buildHeaders" => {
                c.ret(bedrock::build_headers(!c.has_arg(1) || c.arg(1).truthy()))
            }
            _ => c.ret(bedrock::transform_request(c.this.at("provider").text(), c.arg(1).clone())),
        })
        .module("open-sse/utils/awsSigv4.js", |c| {
            if c.f == "escapeUri" {
                return c.ret(aws::escape_uri(c.str(0)));
            }
            let (a, creds) = (c.arg(0), c.arg(0).at("credentials"));
            if a.at("doubleEncodePath") == false || a.at("date").truthy() {
                return c.skip("only for other services and dates");
            }
            let keys = aws::Keys {
                access_key_id: creds.at("accessKeyId").text().into(),
                secret_access_key: creds.at("secretAccessKey").text().into(),
                session_token: creds.at("sessionToken").text().into(),
            };
            let text = |key: &str| a.at(key).text();
            let body = text("body").as_bytes();
            let (url, region, service) = (text("url"), text("region"), text("service"));
            match aws::sign_request(text("method"), url, a.at("headers"), body, region, service, &keys) {
                Ok(headers) => c.ret(headers),
                Err(e) => c.threw(e.message),
            }
        })
        .module("open-sse/shared/awsCredentials.js", |c| {
            if c.f != "resolveRegion" {
                return c.skip("not a function here");
            }
            let env = c.arg(1).clone();
            if env.is_null() && !c.arg(0).at("providerSpecificData").at("region").truthy() {
                return c.skip("the region came from the environment of the recording");
            }
            match aws::resolve_region(c.arg(0), &|name| env.at(name).non_empty().map(str::to_string)) {
                Ok(region) => c.ret(region),
                Err(e) => c.threw(e.message),
            }
        })
        .module("open-sse/utils/awsEventStream.js", |c| {
            let Some(bytes) = c.arg(0).at("$b64").as_str() else {
                return c.skip("frames are only encoded by tests");
            };
            let bytes = base64::prelude::BASE64_STANDARD.decode(bytes).unwrap();
            if c.f == "crc32" {
                return c.ret(aws::crc32(&bytes));
            }
            match aws::parse_event_frame(&bytes) {
                Ok(f) => c.ret(serde_json::json!({"headers": f.headers, "payload": f.payload})),
                Err(message) => c.threw(message),
            }
        })
        .module("open-sse/executors/codex.js", |c| match c.f.as_str() {
            "CodexExecutor.transformRequest" => {
                let mut req = request(c);
                req.credentials = c.arg(3).clone();
                let got = codex::transform_request(&mut req);
                let effort = |v: &Value| v.at("reasoning").at("effort").text().to_string();
                if effort(&got) == "max" && c.result.as_ref().is_some_and(|r| effort(r) == "ultra") {
                    return c.known("\"ultra\" goes out as the highest effort, as Codex itself does it");
                }
                c.ret(got)
            }
            "CodexExecutor.buildHeaders" => {
                // The session id is on the instance, which was not recorded.
                let session = c.result.as_ref().map_or("", |r| r.at("session_id").text());
                let stream = !c.has_arg(1) || c.arg(1).truthy();
                c.ret(codex::build_headers(c.arg(0), stream, c.str(3), c.arg(4), session))
            }
            _ => c.skip("the URL depends on the previous request; see wire.rs"),
        })
        .module("open-sse/executors/xiaomi-mimo.js", |c| {
            let creds = if c.f.ends_with("buildHeaders") { c.arg(0) } else { c.arg(3) };
            let model = if c.f.ends_with("buildHeaders") { c.str(3) } else { c.str(0) };
            // The account route has an address, headers and defaults of its own.
            if xiaomi_mimo::is_account_route(model, creds) {
                return match c.f.as_str() {
                    "XiaomiMimoExecutor.buildUrl" => c.ret(xiaomi_mimo::account_url(model, creds)),
                    "XiaomiMimoExecutor.buildHeaders" => match xiaomi_mimo::account_headers(model, creds, c.arg(1).truthy()) {
                        Some(headers) => c.ret(headers),
                        None => c.known("without a session the request is refused; the JS sends the API key there"),
                    },
                    "XiaomiMimoExecutor.transformRequest" => {
                        let config = c.this.at("config");
                        let stream = c.arg(2) == &Value::Bool(true);
                        let mut out = default::transform_request("xiaomi-mimo", config, model, c.arg(1).clone(), stream, creds);
                        xiaomi_mimo::account_request(c.arg(1), &mut out);
                        c.ret(out)
                    }
                    _ => c.skip("not mapped"),
                };
            }
            default_case(c)
        })
        .module("open-sse/executors/azure.js", |c| match c.f.as_str() {
            "AzureExecutor.buildUrl" => c.ret(small::azure_url(c.str(0), c.arg(3))),
            _ => c.skip("not mapped"),
        })
        .module("open-sse/executors/mistral.js", |c| {
            let config = c.this.at("config");
            let mut body =
                default::transform_request("mistral", config, c.str(0), c.arg(1).clone(), c.bool(2), c.arg(3));
            small::mistral_metadata(&mut body);
            c.ret(body)
        })
        .module("open-sse/executors/kimi.js", |c| {
            let config = c.this.at("config");
            match c.f.as_str() {
                "KimiExecutor.buildUrl" => {
                    let creds = small::kimi_credentials(config, c.arg(3));
                    c.ret(default::build_url("kimi", config, c.str(0), c.bool(1), &creds).unwrap())
                }
                _ => {
                    let creds = small::kimi_credentials(config, c.arg(0));
                    let stream = !c.has_arg(1) || c.bool(1);
                    c.ret(default::build_headers("kimi", config, &creds, stream, c.str(3), c.arg(4)))
                }
            }
        })
        .module("open-sse/executors/kimchi.js", |c| {
            let mut body = c.arg(0).clone();
            kimchi::strip_reasoning_content(&mut body);
            c.void().after(0, body)
        })
        .module("open-sse/executors/opencode-go.js", |c| {
            let config = c.this.at("config");
            match c.f.as_str() {
                "OpenCodeGoExecutor.buildUrl" => c.ret(opencode_go::build_url(c.str(0)).unwrap_or_else(|| {
                    default::build_url("opencode-go", config, c.str(0), c.bool(1), c.arg(3)).unwrap()
                })),
                "OpenCodeGoExecutor.buildHeaders" => {
                    let stream = !c.has_arg(1) || c.bool(1);
                    let creds = c.arg(0);
                    let mut h =
                        default::build_headers("opencode-go", config, creds, stream, c.str(3), &Value::Null);
                    opencode_go::add_session_header(creds, &mut h);
                    c.ret(h)
                }
                _ => c.ret(opencode_go::transform_request(&request(c))),
            }
        })
        .module("open-sse/executors/vertex.js", |c| {
            let provider = c.this.at("provider").text();
            match c.f.as_str() {
                "VertexExecutor.buildUrl" => match google::vertex_url(provider, c.str(0), c.bool(1), c.arg(3)) {
                    Ok(url) => c.ret(url),
                    Err(e) => c.threw(e.message),
                },
                _ => c.ret(google::vertex_headers(c.arg(0), !c.has_arg(1) || c.bool(1))),
            }
        })
        .module("open-sse/shared/clineAuth.js", |c| match c.f.as_str() {
            "getClineAccessToken" => c.ret(attribution::cline_access_token(c.arg(0))),
            "buildClineHeaders" => c.known("the Node version header is \"unknown\" here"),
            _ => c.skip("only used inside buildClineHeaders"),
        })
        .module("open-sse/services/tokenRefresh.js", |c| match c.f.as_str() {
            "getRefreshLeadMs" => c.ret(token_refresh::refresh_lead_ms(c.str(0))),
            "parseVertexSaJson" => {
                c.ret(google::service_account(&serde_json::json!({"apiKey": c.arg(0)})).unwrap_or_default())
            }
            _ => c.skip("only used by the dashboard"),
        })
        .module("open-sse/services/tokenRefresh/providers.js", |c| {
            c.ret(refresh_providers::classify_oauth_error(c.str(0), c.f64(1) as u16))
        })
        .module("open-sse/utils/error.js", |c| match c.f.as_str() {
            "buildErrorBody" => c.ret(error::build_error_body(c.f64(0) as u16, c.str(1))),
            _ => {
                if c.result.as_ref().is_some_and(|r| r.text().contains("(cause: ")) {
                    return c.skip("the recording lost the cause; wire.rs compares such errors");
                }
                let thrown = c.arg(0).at("$err");
                let message = if thrown.is_null() { c.arg(0).at("message") } else { thrown };
                let error = rorchestrator_exec::ExecError::new(message.text());
                c.ret(error::format_provider_error(&error, c.f64(3) as u16))
            }
        })
        .module("open-sse/executors/base.js", |c| match c.f.as_str() {
            "BaseExecutor.parseError" => c.skip("provider stays with the old app"),
            _ if c.this.at("config").at("baseUrls").truthy() => {
                c.skip("only Kiro and Antigravity have several URLs")
            }
            _ => default_case(c),
        })
        .module("open-sse/executors/index.js", |c| c.skip("replaced by is_native"))
        .module("open-sse/services/kimi.js", |c| match c.f.as_str() {
            "isKimiPlatformApiKey" => c.ret(small::is_kimi_platform_key(c.arg(0))),
            _ => c.skip("only used by the dashboard"),
        })
        .module("open-sse/services/nous.js", |c| c.skip("only used by the dashboard"))
        .module("open-sse/utils/proxyFetch.js", |c| match c.f.as_str() {
            "resolveConnectionProxyUrl" => {
                let url = reqwest::Url::parse(c.str(0)).unwrap();
                c.ret(connection_proxy_url(&url, c.arg(1)))
            }
            _ => c.skip("undici sockets; tls_proxy.rs and wire.rs cover them"),
        })
        .module("open-sse/utils/upstreamHeaders.js", |c| {
            let mut headers = HeaderMap::new();
            for pair in c.arg(0).at("$headers").items() {
                let name = HeaderName::from_bytes(pair.nth(0).text().as_bytes()).unwrap();
                headers.append(name, pair.nth(1).text().parse().unwrap());
            }
            c.ret(error::upstream_response_headers(&headers))
        })
        .module("open-sse/utils/geminiLongDecode.js", |c| match c.f.as_str() {
            "addGeminiUsage" => c.ret(gemini_long_decode::add_usage(c.arg(0), c.arg(1))),
            "getGeminiLongDecodeHops" => {
                c.ret(gemini_long_decode::hops(c.str(0), c.str(1), c.arg(2), c.bool(3)))
            }
            "wantsGeminiLongDecode" => {
                c.ret(gemini_long_decode::hops(c.str(0), c.str(1), c.arg(2), c.bool(3)) > 0)
            }
            _ => c.skip("only used by the old app"),
        })
        .run();
}
