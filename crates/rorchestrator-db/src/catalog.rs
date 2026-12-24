//! Model catalog synced from models.dev (`open-sse/providers/catalogOverride.js`)
//! and the capabilities ticked for custom models (`customCapsOverride.js`).
//!
//! `model-catalog.json` is the source of truth; what is looked up on every request is kept
//! until the file changes. As a tree the file would take ten times its size in memory, and
//! most of its values are the same few, so only an index and each different value are kept.

use crate::data_dir::data_dir;
use jsval::{Js, Value};
use crate::{aliases, nodes};
use rorchestrator_providers::capabilities::{CatalogSource, DeclaredCapsSource, set_catalog_source, set_declared_caps_source};
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

#[derive(Default)]
struct Catalog {
    /// The hash of a part of the file and a name in it, and where its value is in `values`.
    index: HashMap<u64, u32>,
    values: Vec<Box<str>>,
}

fn key(part: &str, provider: &str, name: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    (part, provider, name).hash(&mut hasher);
    hasher.finish()
}

impl Catalog {
    fn read(text: &str) -> Catalog {
        let mut catalog = Catalog::default();
        let mut known: HashMap<&str, u32> = HashMap::new();
        let mut add = |place: u64, value| {
            let values = &mut catalog.values;
            let at = *known.entry(value).or_insert_with(|| {
                values.push(value.into());
                values.len() as u32 - 1
            });
            catalog.index.insert(place, at);
        };
        for (part, inside) in entries(text) {
            for (name, value) in entries(inside) {
                match part.as_str() {
                    "providers" => entries(value).for_each(|(model, limits)| add(key(&part, &name, &model), limits)),
                    "models" | "prices" => add(key(&part, "", &name), value),
                    _ => {}
                }
            }
        }
        catalog.index.shrink_to_fit();
        catalog.values.shrink_to_fit();
        catalog
    }

    fn get(&self, part: &str, provider: &str, name: &str) -> Option<Value> {
        let at = *self.index.get(&key(part, provider, name))?;
        jsval::parse(&self.values[at as usize]).filter(Value::truthy)
    }
}

/// The names of a JSON object and the text of their values. Nothing for anything else, and
/// it ends where the text is broken.
fn entries(text: &str) -> impl Iterator<Item = (String, &str)> {
    let bytes = text.as_bytes();
    let blank = |mut at: usize| {
        while bytes.get(at).is_some_and(|b| b.is_ascii_whitespace() || matches!(b, b',' | b':')) {
            at += 1;
        }
        at
    };
    let string_end = |mut at: usize| {
        at += 1;
        while *bytes.get(at)? != b'"' {
            at += if bytes[at] == b'\\' { 2 } else { 1 };
        }
        Some(at + 1)
    };
    let mut at = blank(0);
    let is_object = bytes.get(at) == Some(&b'{');
    at += 1;
    std::iter::from_fn(move || {
        let start = blank(at);
        if !is_object || bytes.get(start) != Some(&b'"') {
            return None;
        }
        let name_end = string_end(start)?;
        let value = blank(name_end);
        let (mut end, mut depth) = (value, 0);
        loop {
            match bytes.get(end)? {
                b'"' => end = string_end(end)?,
                b'{' | b'[' => (end, depth) = (end + 1, depth + 1),
                b'}' | b']' if depth > 0 => (end, depth) = (end + 1, depth - 1),
                b',' | b'}' if depth == 0 => break,
                _ => end += 1,
            }
        }
        at = end;
        let name = text.get(start..name_end)?;
        let name = if name.contains('\\') { jsval::parse(name)?.text().to_owned() } else { name[1..name.len() - 1].to_owned() };
        Some((name, text.get(value..end)?.trim_end()))
    })
}

static CACHE: Mutex<Option<(SystemTime, Arc<Catalog>)>> = Mutex::new(None);

fn load() -> Arc<Catalog> {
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
    let v = Arc::new(Catalog::read(&String::from_utf8_lossy(&text)));
    *cache = Some((modified, v.clone()));
    v
}

/// `zai-org/GLM-4.6V:free` → `glm-4.6v`
fn base_id(model: &str) -> String {
    let name = model.rsplit('/').next().unwrap_or(model).to_lowercase();
    name.split(':').next().unwrap_or("").to_string()
}

/// List price of this provider and model, shaped like `MODEL_PRICING`.
pub fn get_catalog_pricing(provider: &str, model: &str) -> Option<Value> {
    if provider.is_empty() || model.is_empty() {
        return None;
    }
    load().get("prices", "", &format!("{provider}:{}", base_id(model)))
}

struct Synced;

impl CatalogSource for Synced {
    // Gateways disagree about the same model, so the key includes the provider.
    fn modalities(&self, provider: Option<&str>, model: &str) -> Option<Value> {
        let provider = provider.filter(|p| !p.is_empty())?;
        load().get("models", "", &format!("{provider}:{}", base_id(model)))
    }
    fn limits(&self, provider: Option<&str>, model: &str) -> Option<Value> {
        let (all, provider) = (load(), provider?);
        all.get("providers", provider, model).or_else(|| all.get("providers", provider, &base_id(model)))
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

#[cfg(test)]
mod tests {
    use super::*;
    use jsval::json;

    #[test]
    fn the_index_answers_like_the_whole_file() {
        let file = json!({
            "v": 3, "etag": "W/\"a{b\"", "syncedAt": 1,
            "models": {"a:one": {"vision": true}, "b:one": {"vision": true}, "c:\"q\\u00e9{": {"pdf": true}, "d:none": null},
            "providers": {"a": {"one": {"contextWindow": 1000, "maxOutput": 5}, "zai/GLM": {"contextWindow": 7}}, "empty": {}, "é": {"x": {"maxOutput": 1}}},
            "prices": {"a:one": {"input": 2, "output": 0.5, "long_context": {"threshold": 9, "tiers": [1, {"b": "}],"}]}}, "a:two": {"input": 2, "output": 1}},
        });
        for text in [jsval::stringify(&file), jsval::stringify_pretty(&file, 2)] {
            let catalog = Catalog::read(&text);
            for part in ["models", "prices"] {
                for (name, value) in file.at(part).as_object().unwrap() {
                    assert_eq!(catalog.get(part, "", name), Some(value.clone()).filter(Value::truthy), "{part} {name}");
                }
            }
            for (provider, models) in file.at("providers").as_object().unwrap() {
                for (model, limits) in models.as_object().unwrap() {
                    assert_eq!(catalog.get("providers", provider, model).as_ref(), Some(limits), "{provider} {model}");
                }
            }
            assert_eq!(catalog.get("models", "", "a:two"), None);
            assert_eq!(catalog.get("providers", "a:one", ""), None);
        }
        let same = Catalog::read(r#"{"models":{"a":{"x":1},"b":{"x":1},"c":{"x":1}}}"#);
        assert_eq!((same.index.len(), same.values.len()), (3, 1), "equal values are kept once");
        for broken in ["", "null", "[1]", r#"{"models":{"a":{"x":1"#, r#"{"models":"#, r#"{"models"#] {
            assert_eq!(Catalog::read(broken).get("models", "", "a"), None, "{broken}");
        }
    }
}
