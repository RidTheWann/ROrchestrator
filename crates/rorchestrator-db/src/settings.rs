//! Settings row (`repos/settingsRepo.js`).

use crate::driver::{Db, Result, p, parse_json, with, write};
use jsval::{Js, JsMut, Value, json, stringify, trim};

fn defaults() -> Value {
    let headroom = std::env::var("HEADROOM_URL").ok().filter(|u| !u.is_empty());
    json!({
        "cloudEnabled": false,
        "tunnelEnabled": false,
        "tunnelUrl": "",
        "tunnelProvider": "cloudflare",
        "tailscaleEnabled": false,
        "tailscaleUrl": "",
        "stickyRoundRobinLimit": 3,
        "providerStrategies": {},
        "quotaVisibility": {},
        "comboStrategy": "fallback",
        "comboStickyRoundRobinLimit": 1,
        "comboStrategies": {},
        "capacityAdapter": {
            "vision": {"enabled": true, "roundRobin": false, "models": []},
            "pdf": {"enabled": false, "roundRobin": false, "models": []},
            "audioInput": {"enabled": true, "roundRobin": false, "models": []},
            "videoInput": {"enabled": false, "roundRobin": false, "models": []},
        },
        "requireLogin": true,
        "requireApiKey": true,
        "tunnelDashboardAccess": true,
        "authMode": "password",
        "ssoType": "oidc",
        "oidcIssuerUrl": "",
        "oidcClientId": "",
        "oidcClientSecret": "",
        "oidcScopes": "openid profile email",
        "oidcLoginLabel": "Sign in with OIDC",
        "samlEntryPoint": "",
        "samlIssuer": "urn:rorchestrator:sp",
        "samlCert": "",
        "samlLoginLabel": "Sign in with SAML SSO",
        "samlAttributeEmail": "email",
        "samlAttributeName": "name",
        "enableObservability": false,
        "observabilityMaxRecords": 1000,
        "observabilityBatchSize": 20,
        "observabilityFlushIntervalMs": 5000,
        "observabilityMaxJsonSize": 5,
        "outboundProxyEnabled": false,
        "outboundProxyUrl": "",
        "outboundNoProxy": "",
        "mitmRouterBaseUrl": "http://localhost:20128",
        "dnsToolEnabled": {},
        "rtkEnabled": true,
        "headroomEnabled": false,
        "headroomUrl": headroom.as_deref().unwrap_or("http://localhost:8787"),
        "headroomCompressUserMessages": false,
        "headroomTimeoutMs": 3000,
        "cavemanEnabled": false,
        "cavemanLevel": "full",
        "ponytailEnabled": false,
        "ponytailLevel": "full",
        "customPromptEnabled": false,
        "customPrompt": "",
        "customPromptConfig": null,
        "reaAllowEnabled": false,
        "pxpipeEnabled": false,
        "pxpipeAutoInstall": true,
        "pxpipeMinChars": 25000,
        "pxpipeTimeoutMs": 15000,
        "providerOverrides": {},
    })
}

pub(crate) fn read_raw(db: &Db) -> Result<Value> {
    let row = db.get("SELECT data FROM settings WHERE id = 1", &[])?;
    Ok(row.map_or_else(|| json!({}), |r| parse_json(r.at("data"), json!({}))))
}

/// `{...target, ...source}`
pub(crate) fn assign(target: &mut Value, source: &Value) {
    for (k, v) in source.as_object().into_iter().flatten() {
        target.set(k, v.clone());
    }
}

/// `mergeWithDefaults(raw)`: stored settings over the defaults.
pub fn merge_with_defaults(raw: &Value) -> Value {
    let mut merged = defaults();
    assign(&mut merged, raw);
    if let Some(caps) = merged.slot("capacityAdapter").as_object_mut() {
        for entry in caps.values_mut() {
            for m in entry.get_mut("models").and_then(Value::as_array_mut).into_iter().flatten() {
                if m.eq_str("oc/mimo-v2.5-free") {
                    *m = "oc/mimo-v2.6-flash-free".into();
                }
            }
        }
    }
    let config = merged.at("customPromptConfig");
    if config.at("presets").is_array() {
        let active = config.at("presets").items().iter().find(|p| p.get("name") == config.get("active"));
        let system = active.map(|p| p.at("system").clone()).filter(|s| !s.is_null());
        merged.set("customPrompt", system.unwrap_or_else(|| "".into()));
    } else {
        let config = legacy_prompt_config(merged.at("customPrompt"));
        merged.set("customPromptConfig", config);
    }
    merged
}

fn legacy_prompt_config(system: &Value) -> Value {
    if system.non_empty().is_none() {
        return json!({"active": "", "presets": []});
    }
    json!({"active": "Default", "presets": [{"name": "Default", "system": system, "pairs": []}]})
}

pub fn get_settings() -> Result<Value> {
    Ok(merge_with_defaults(&export_settings()?))
}

/// The row as stored, without the defaults.
pub fn export_settings() -> Result<Value> {
    with(read_raw)
}

/// Merges `updates` into the stored settings and returns the result with the
/// defaults filled in.
pub fn update_settings(updates: &Value) -> Result<Value> {
    let next = write(|db| {
        let mut next = read_raw(db)?;
        if !next.is_object() {
            next = json!({});
        }
        let stored = next.at("customPromptConfig").clone();
        assign(&mut next, updates);
        // Older clients edit only the active preset's system text, never its pairs.
        let prompt = updates.at("customPrompt");
        if prompt.is_string() && !updates.at("customPromptConfig").truthy() {
            let active = stored.at("presets").items().iter().position(|p| p.get("name") == stored.get("active"));
            match active {
                Some(i) => {
                    if !updates.has("customPromptConfig")
                        && let Some(preset) = next.slot("customPromptConfig").slot("presets").get_mut(i)
                    {
                        preset.set("system", prompt.clone());
                    }
                }
                None => next.set("customPromptConfig", legacy_prompt_config(prompt)),
            }
        }
        if next.at("customPromptConfig").truthy() {
            next.del("customPrompt");
        }
        db.run(
            "INSERT INTO settings(id, data) VALUES(1, ?) ON CONFLICT(id) DO UPDATE SET data = excluded.data",
            p![stringify(&next)],
        )?;
        Ok(next)
    })?;
    Ok(merge_with_defaults(&next))
}

pub fn is_cloud_enabled() -> Result<bool> {
    Ok(get_settings()?.at("cloudEnabled") == &Value::Bool(true))
}

pub fn get_cloud_url() -> Result<String> {
    if let Some(url) = get_settings()?.at("cloudUrl").non_empty() {
        return Ok(url.to_string());
    }
    let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    Ok(var("CLOUD_URL").or_else(|| var("NEXT_PUBLIC_CLOUD_URL")).unwrap_or_default())
}

/// `String(value).trim()`, `""` for a missing value.
pub(crate) fn text(v: &Value) -> String {
    if v.is_null() { String::new() } else { trim(&jsval::js_string(v)).to_string() }
}
