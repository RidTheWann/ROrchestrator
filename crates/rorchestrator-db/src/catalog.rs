//! Model catalog synced from models.dev (`open-sse/providers/catalogOverride.js`)
//! and the capabilities ticked for custom models (`customCapsOverride.js`).
//!
//! `model-catalog.json` is the source of truth; a parsed copy is kept until the
//! file changes, because capabilities are looked up on every request.

use crate::data_dir::data_dir;
use jsval::{Js, Value};
use crate::{aliases, nodes};
use rorchestrator_providers::capabilities::{CatalogSource, DeclaredCapsSource, set_catalog_source, set_declared_caps_source};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

static CACHE: Mutex<Option<(SystemTime, Arc<Value>)>> = Mutex::new(None);

fn load() -> Arc<Value> {
    let file = data_dir().join("model-catalog.json");
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let Ok(modified) = std::fs::metadata(&file).and_then(|m| m.modified()) else {
        *cache = None;
        return Arc::default();
    };
    if let Some((at, v)) = cache.as_ref()
        && *at == modified
    {
        return v.clone();
    }
    let text = std::fs::read(&file).unwrap_or_default();
    let v = Arc::new(jsval::parse(&String::from_utf8_lossy(&text)).unwrap_or_default());
    *cache = Some((modified, v.clone()));
    v
}

/// `zai-org/GLM-4.6V:free` → `glm-4.6v`
fn base_id(model: &str) -> String {
    let name = model.rsplit('/').next().unwrap_or(model).to_lowercase();
    name.split(':').next().unwrap_or("").to_string()
}

fn truthy(v: &Value) -> Option<Value> {
    v.truthy().then(|| v.clone())
}

/// List price of this provider and model, shaped like `MODEL_PRICING`.
pub fn get_catalog_pricing(provider: &str, model: &str) -> Option<Value> {
    if provider.is_empty() || model.is_empty() {
        return None;
    }
    truthy(load().at("prices").at(&format!("{provider}:{}", base_id(model))))
}

struct Synced;

impl CatalogSource for Synced {
    // Gateways disagree about the same model, so the key includes the provider.
    fn modalities(&self, provider: Option<&str>, model: &str) -> Option<Value> {
        let provider = provider.filter(|p| !p.is_empty())?;
        truthy(load().at("models").at(&format!("{provider}:{}", base_id(model))))
    }
    fn limits(&self, provider: Option<&str>, model: &str) -> Option<Value> {
        let all = load();
        let limits = all.at("providers").at(provider?);
        truthy(limits.at(model)).or_else(|| truthy(limits.at(&base_id(model))))
    }
}

struct Declared;

impl DeclaredCapsSource for Declared {
    /// `getDeclaredCaps(provider, model)`; `provider` is a node id or its prefix.
    fn declared(&self, provider: Option<&str>, model: &str) -> Option<Value> {
        let provider = provider.filter(|p| !p.is_empty() && !model.is_empty())?;
        let models = aliases::get_custom_models().ok()?;
        let caps_of = |alias: &str| {
            let of_model = |m: &&Value| m.at("id").eq_str(model) && m.at("providerAlias").eq_str(alias);
            // Only `true` is a declaration: the dialog saves every checkbox.
            models.items().iter().filter(of_model).filter_map(|m| {
                let ticked = m.at("caps").as_object()?.iter().filter(|(_, v)| **v == Value::Bool(true));
                let caps: jsval::Obj = ticked.map(|(k, v)| (k.clone(), v.clone())).collect();
                (!caps.is_empty()).then_some(Value::Object(caps))
            }).last()
        };
        if models.items().iter().any(|m| m.at("providerAlias").eq_str(provider)) {
            return caps_of(provider);
        }
        let nodes = nodes::get_provider_nodes(None).ok()?;
        caps_of(nodes.iter().rfind(|n| n.at("prefix").eq_str(provider))?.at("id").text())
    }
}

/// `installCatalogSource()`, `installCustomCapsSource()`: capability lookups
/// read the synced catalog and the custom models from here on.
pub fn install_catalog_source() {
    set_catalog_source(Some(Arc::new(Synced)));
    set_declared_caps_source(Some(Arc::new(Declared)));
}
