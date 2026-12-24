//! Exported tables, parsed once on first use.

use jsval::{Js, NULL};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::LazyLock;

fn load(name: &str, text: &str) -> Value {
    // Tests that replay recordings need the tables of then, see `parity::as_recorded`.
    let other = std::env::var_os("RORCHESTRATOR_TABLES").filter(|d| cfg!(debug_assertions) && !d.is_empty());
    let other = other.map(|dir| std::fs::read_to_string(std::path::Path::new(&dir).join(name)).unwrap_or_else(|e| panic!("{name}: {e}")));
    serde_json::from_str(other.as_deref().unwrap_or(text)).unwrap_or_else(|e| panic!("embedded {name} is invalid: {e}"))
}

static REGISTRY: LazyLock<Value> = LazyLock::new(|| {
    let mut v = load("registry.json", include_str!("../assets/registry.json"));
    patch_env(&mut v);
    v
});
static TABLES: LazyLock<Value> = LazyLock::new(|| {
    let mut v = load("providers.json", include_str!("../assets/providers.json"));
    patch_env(&mut v);
    v
});
pub(crate) static CAPS: LazyLock<Value> =
    LazyLock::new(|| load("capabilities.json", include_str!("../assets/capabilities.json")));
pub(crate) static PRICING: LazyLock<Value> =
    LazyLock::new(|| load("pricing.json", include_str!("../assets/pricing.json")));
pub(crate) static CODEBUDDY: LazyLock<Value> =
    LazyLock::new(|| load("codebuddy.json", include_str!("../assets/codebuddy.json")));

const SEARXNG_DEFAULT: &str = "http://localhost:8888/search";

/// `SEARXNG_URL` is read when the JS registry loads; the export holds its default.
fn patch_env(v: &mut Value) {
    let Some(url) = std::env::var("SEARXNG_URL")
        .ok()
        .map(|u| jsval::trim(&u).to_string())
        .filter(|u| !u.is_empty())
    else {
        return;
    };
    fn walk(v: &mut Value, url: &str) {
        match v {
            Value::String(s) if s == SEARXNG_DEFAULT => *s = url.to_string(),
            Value::Array(a) => a.iter_mut().for_each(|x| walk(x, url)),
            Value::Object(m) => m.values_mut().for_each(|x| walk(x, url)),
            _ => {}
        }
    }
    walk(v, &url);
}

static BY_ID: LazyLock<HashMap<&'static str, &'static Value>> = LazyLock::new(|| {
    registry()
        .iter()
        .filter_map(|e| e.at("id").as_str().map(|id| (id, e)))
        .collect()
});

/// `REGISTRY`: every provider entry, in registry order.
pub fn registry() -> &'static [Value] {
    REGISTRY.items()
}

/// The registry entry with this id.
pub fn registry_entry(id: &str) -> Option<&'static Value> {
    BY_ID.get(id).copied()
}

/// `PROVIDERS`: transport config by provider id.
pub fn providers() -> &'static Value {
    TABLES.at("providers")
}

/// `PROVIDERS[id]`, or `null`.
pub fn provider_config(id: &str) -> &'static Value {
    providers().at(id)
}

/// `PROVIDER_MODELS`: model lists by provider alias.
pub fn provider_models() -> &'static Value {
    TABLES.at("models")
}

/// `PROVIDER_OAUTH[id]`, or `null`.
pub fn provider_oauth(id: &str) -> &'static Value {
    TABLES.at("oauth").at(id)
}

pub fn all_oauth() -> &'static Value {
    TABLES.at("oauth")
}

/// `PROVIDER_MEDIA[id]`, or `null`.
pub fn provider_media(id: &str) -> &'static Value {
    TABLES.at("media").at(id)
}

pub fn all_media() -> &'static Value {
    TABLES.at("media")
}

/// `null` with a static lifetime.
pub fn null() -> &'static Value {
    &NULL
}
