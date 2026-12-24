//! The settings of a tool as text, to put into its files on another computer. Made by the same
//! functions that write the files here.

use super::{codex, copilot, deepseek_tui, droid, grok_build, hermes_yaml, jcode, kilo, omp, openclaw, opencode, pi, simple, toml};
use jsval::{JsMut, Value, json, stringify_pretty};

/// Stands for a key: the text of a page never has a real one.
const KEY: &str = "YOUR_API_KEY";

fn toml_of(value: Value) -> String {
    let mut doc = toml::Document::default();
    doc.value = value;
    toml::stringify(&doc).unwrap_or_default()
}

/// The files and what goes into them. `url` ends with `/v1`, `sub` are the models of
/// subagents in the order of the form.
pub(crate) fn manual(tool: &str, url: &str, models: &[String], sub: &[String]) -> Vec<(&'static str, String)> {
    let example = ["provider/model-id".to_string()];
    let models = if models.is_empty() { &example } else { models };
    let model = models[0].as_str();
    let (key, first) = (Value::from(KEY), Value::from(model));
    let sub_or_main = sub.first().filter(|m| !m.is_empty()).map_or(model, String::as_str);
    let json = |v: Value| stringify_pretty(&v, 2);
    let values: Vec<Value> = models.iter().map(|m| m.as_str().into()).collect();
    match tool {
        "claude" => {
            let mut env = json!({ "ANTHROPIC_BASE_URL": url, "ANTHROPIC_AUTH_TOKEN": KEY });
            for (tier, model) in ["FABLE", "OPUS", "SONNET", "HAIKU"].iter().zip(sub).filter(|(_, m)| !m.is_empty()) {
                env.set(&format!("ANTHROPIC_DEFAULT_{tier}_MODEL"), model.as_str());
            }
            vec![("~/.claude/settings.json", json(json!({ "hasCompletedOnboarding": true, "env": env })))]
        }
        "openclaw" => {
            let provider = openclaw::provider(url, &key, &models[..1], &Value::Null);
            let config = json!({
                "agents": { "defaults": { "model": { "primary": format!("rorchestrator/{model}") } } },
                "models": { "providers": { "rorchestrator": provider } },
            });
            vec![("~/.openclaw/openclaw.json", json(config))]
        }
        "codex" => {
            let config = json!({
                "model": model,
                "model_provider": "rorchestrator",
                "model_providers": { "rorchestrator": codex::provider(url, KEY) },
                "agents": { "default_subagent_model": sub_or_main },
            });
            vec![("~/.codex/config.toml", toml_of(config))]
        }
        "copilot" => {
            let text = json(json!([copilot::entry(url, KEY, &values, &Value::Null)]));
            vec![
                (r"%APPDATA%\Code\User\chatLanguageModels.json", text.clone()),
                ("~/Library/Application Support/Code/User/chatLanguageModels.json", text.clone()),
                ("~/.config/Code/User/chatLanguageModels.json", text),
            ]
        }
        "opencode" => {
            let entries: Value = models.iter().map(|m| (m.clone(), opencode::model_entry(m, &Value::Null))).collect();
            let options = json!({ "baseURL": url, "apiKey": KEY });
            let provider = json!({ "npm": "@ai-sdk/openai-compatible", "options": options, "models": entries });
            let config = json!({
                "provider": { "rorchestrator": provider },
                "model": format!("rorchestrator/{model}"),
                "agent": { "explorer": opencode::explorer(sub_or_main) },
            });
            vec![("~/.config/opencode/opencode.json", json(config))]
        }
        "cowork" => {
            let names: Vec<Value> = models.iter().map(|m| json!({ "name": m })).collect();
            let text = json(json!({
                "inferenceProvider": "gateway",
                "inferenceGatewayBaseUrl": url,
                "inferenceGatewayApiKey": KEY,
                "inferenceModels": names,
            }));
            vec![
                (r"%LOCALAPPDATA%\Claude-3p\configLibrary\<appliedId>.json", text.clone()),
                ("~/Library/Application Support/Claude-3p/configLibrary/<appliedId>.json", text),
            ]
        }
        "cline" => {
            let state = json!({
                "actModeApiProvider": "openai",
                "planModeApiProvider": "openai",
                "openAiBaseUrl": url.strip_suffix("/v1").unwrap_or(url),
                "openAiModelId": model,
                "planModeOpenAiModelId": sub_or_main,
            });
            vec![
                ("~/.cline/data/globalState.json", json(state)),
                ("~/.cline/data/secrets.json", json(json!({ "openAiApiKey": KEY }))),
            ]
        }
        "crush" => {
            let provider = simple::crush_provider(url, KEY, &first, &Value::Null);
            vec![("~/.config/crush/crush.json", json(json!({ "providers": { "rorchestrator": provider } })))]
        }
        "smelt" => {
            let config = json!({ "baseUrl": url, "apiKey": KEY, "model": model, "_managedBy": "rorchestrator" });
            vec![("~/.smelt/config.json", json(config))]
        }
        "deepseek-tui" => vec![("~/.deepseek/config.toml", deepseek_tui::text(url, KEY, model))],
        "droid" => {
            let entries: Vec<Value> = models.iter().enumerate().map(|(i, m)| droid::entry(i, m, url, &key, &Value::Null)).collect();
            vec![("~/.factory/settings.json", json(json!({ "customModels": entries })))]
        }
        "grok-build" => vec![("~/.grok/config.toml", grok_build::text(url, KEY, model, sub))],
        "hermes" => vec![
            ("~/.hermes/config.yaml", hermes_yaml::build_model(model, url)),
            ("~/.hermes/.env", format!("OPENAI_API_KEY={KEY}\n")),
        ],
        "jcode" => vec![
            ("~/.jcode/config.toml", toml_of(json!({ "providers": { "rorchestrator": jcode::provider(url, &first, &Value::Null) } }))),
            ("~/.config/jcode/provider-rorchestrator.env", format!("{}=\"{KEY}\"\n", jcode::KEY)),
        ],
        "kilo" => vec![("~/.local/share/kilo/auth.json", json(json!({ "openai-compatible": kilo::provider(url, &key, &first) })))],
        "omp" => {
            let config = json!({ "providers": { "rorchestrator": omp::provider(url, KEY) } });
            vec![("~/.omp/agent/models.yml", serde_yaml_ng::to_string(&config).unwrap_or_default())]
        }
        "pi" => {
            let entries: Vec<Value> = models.iter().map(|m| pi::model_entry(&json!({ "id": m }), &[])).collect();
            let provider = json!({ "baseUrl": url, "apiKey": KEY, "api": "openai-completions", "models": entries });
            vec![("~/.pi/agent/models.json", json(json!({ "providers": { "rorchestrator": provider } })))]
        }
        "forge" | "codewhale" => {
            let (file, tool) = match tool {
                "forge" => ("~/.forge/config.toml", simple::FORGE),
                _ => ("~/.codewhale/config.toml", simple::CODEWHALE),
            };
            let mut doc = toml::Document::default();
            doc.value = json!({ "openai": simple::toml_block(&tool, url, KEY, &first) });
            vec![(file, simple::toml_text(&tool, &doc).unwrap_or_default())]
        }
        _ => Vec::new(),
    }
}
