//! What a tool uses of ours now, for the form of the dashboard and for `rorchestrator connect`.

use super::{cline, codex_models, copilot, droid, hermes, jcode, kilo, omp, own_name, profile, toml};
use jsval::{Js, Value};

/// Empty where nothing is set.
#[derive(Default)]
pub(crate) struct Current {
    pub url: String,
    /// Never for a page or an answer: it stays on the server.
    pub key: String,
    /// The main one first.
    pub models: Vec<String>,
}

fn all<'a>(models: impl IntoIterator<Item = &'a Value>) -> Vec<String> {
    let name = |m: &Value| m.non_empty().or_else(|| m.at("id").non_empty()).map(str::to_owned);
    models.into_iter().filter_map(name).collect()
}

/// `info` is the answer of the settings route of `tool`, here or on another server. It has the
/// names of 9Router or ours.
pub(crate) fn seen(tool: &str, info: &Value) -> Current {
    let (config, settings) = (info.at("config"), info.at("settings"));
    let new = |url: &Value, key: &Value, models: Vec<String>| Current { url: url.text().into(), key: key.text().into(), models };
    match tool {
        "claude" => {
            let env = settings.at("env");
            new(env.at("ANTHROPIC_BASE_URL"), env.at("ANTHROPIC_AUTH_TOKEN"), Vec::new())
        }
        "openclaw" => {
            let p = profile(settings.at("models").at("providers"));
            let main = own_name(settings.at("agents").at("defaults").at("model").at("primary").text());
            new(p.at("baseUrl"), p.at("apiKey"), main.map(str::to_owned).into_iter().collect())
        }
        "codex" => {
            let doc = toml::parse(config.text()).ok().flatten().unwrap_or_default().value;
            let p = profile(doc.at("model_providers"));
            let key = p.at("http_headers").at("Authorization").text();
            let active = matches!(doc.at("model_provider").text(), "rorchestrator" | "9router");
            let (main, _) = codex_models(config.text());
            let models = if active && !main.is_empty() { vec![main] } else { Vec::new() };
            Current { url: p.at("base_url").text().into(), key: key.strip_prefix("Bearer ").unwrap_or(key).into(), models }
        }
        "copilot" => {
            let entry = copilot::entry_of(config);
            let url = entry.at("models").nth(0).at("url").text();
            let url = url.split_once("/chat/completions").map_or(url, |(base, _)| base);
            new(&url.into(), entry.at("apiKey"), all(entry.at("models").items()))
        }
        "opencode" => {
            let options = profile(config.at("provider")).at("options");
            new(options.at("baseURL"), options.at("apiKey"), all(info.at("opencode").at("models").items()))
        }
        "cowork" => new(info.at("cowork").at("baseUrl"), config.at("inferenceGatewayApiKey"), all(info.at("cowork").at("models").items())),
        "cline" if settings.at("actModeApiProvider").eq_str("openai") => {
            new(settings.at("openAiBaseUrl"), &Value::Null, all([settings.at("openAiModelId")]))
        }
        "crush" => {
            let p = profile(config.at("providers"));
            new(p.at("base_url"), p.at("api_key"), all([p.at("models").nth(0)]))
        }
        "smelt" => new(config.at("baseUrl"), config.at("apiKey"), all([config.at("model")])),
        "deepseek-tui" if settings.at("provider").eq_str("openai") => {
            let p = settings.at("providers.openai");
            new(p.at("base_url"), p.at("api_key"), all([p.at("model")]))
        }
        "droid" => {
            let mut ours: Vec<&Value> = droid::ours(settings).collect();
            ours.sort_by_key(|m| m.at("index").as_i64().unwrap_or_default());
            let first = ours.first().copied().unwrap_or(&Value::Null);
            new(first.at("baseUrl"), first.at("apiKey"), all(ours.iter().map(|m| m.at("model"))))
        }
        "grok-build" => {
            let m = settings.at("model");
            new(m.at("base_url"), m.at("api_key"), all([m.at("model")]))
        }
        "hermes" if settings.at("model").at("provider").eq_str("custom") => {
            new(settings.at("model").at("base_url"), &Value::Null, all([settings.at("model").at("default")]))
        }
        "jcode" => {
            let p = profile(config.at("providers"));
            new(p.at("base_url"), &Value::Null, all([p.at("default_model")]))
        }
        "pi" => {
            let p = profile(config.at("providers"));
            new(p.at("baseUrl"), p.at("apiKey"), all(p.at("models").items()))
        }
        "forge" | "codewhale" => {
            let p = config.at("openai");
            new(p.at("base_url"), p.at("api_key"), all([p.at("model")]))
        }
        _ => Current::default(),
    }
}

/// The same on this computer, with what the route keeps to itself.
pub(crate) fn current(tool: &str, info: &Value) -> Current {
    let mut now = seen(tool, info);
    match tool {
        "cline" => now.key = cline::key(),
        "jcode" => now.key = jcode::key(),
        "hermes" => now.key = hermes::key(info.at("profile").at("name").text()),
        "kilo" => {
            let entry = kilo::entry();
            let url = jsval::or(entry.at("baseUrl"), entry.at("baseURL"));
            now = Current { url: url.text().into(), key: entry.at("apiKey").text().into(), models: all([entry.at("model")]) };
        }
        "omp" => {
            let p = omp::current();
            now = Current { url: p.at("baseUrl").text().into(), key: p.at("apiKey").text().into(), models: Vec::new() };
        }
        _ => {}
    }
    now
}
