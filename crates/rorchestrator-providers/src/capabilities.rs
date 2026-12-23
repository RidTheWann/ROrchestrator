//! What each model can read and do (`providers/capabilities.js`).
//!
//! Lookup order, first match wins, merged over the defaults: provider
//! override, canonical id, glob pattern, floor. The synced catalog, the caps a
//! user declared for a custom model and the name heuristic then refine it.

use crate::codebuddy;
use crate::data::CAPS;
use crate::pricing::Glob;
use crate::vision::looks_like_vision_model;
use jsval::{Js, JsMut, re};
use serde_json::{Value, json};
use std::sync::{Arc, LazyLock, RwLock};

/// Synced models.dev catalog.
pub trait CatalogSource: Send + Sync {
    fn modalities(&self, provider: Option<&str>, model: &str) -> Option<Value>;
    fn limits(&self, provider: Option<&str>, model: &str) -> Option<Value>;
}

/// Capabilities ticked by the user for a custom model.
pub trait DeclaredCapsSource: Send + Sync {
    fn declared(&self, provider: Option<&str>, model: &str) -> Option<Value>;
}

/// Live provider metadata (CodeBuddy product config).
pub trait ProviderCapsSource: Send + Sync {
    fn caps(&self, provider: &str, model: &str) -> Option<Value>;
    fn levels(&self, provider: &str, model: &str) -> Option<Vec<String>>;
}

#[derive(Default, Clone)]
struct Sources {
    catalog: Option<Arc<dyn CatalogSource>>,
    declared: Option<Arc<dyn DeclaredCapsSource>>,
    provider: Option<Arc<dyn ProviderCapsSource>>,
}

static SOURCES: LazyLock<RwLock<Sources>> = LazyLock::new(Default::default);

fn sources() -> Sources {
    SOURCES.read().unwrap_or_else(|e| e.into_inner()).clone()
}

pub fn set_catalog_source(s: Option<Arc<dyn CatalogSource>>) {
    SOURCES.write().unwrap_or_else(|e| e.into_inner()).catalog = s;
}
pub fn set_declared_caps_source(s: Option<Arc<dyn DeclaredCapsSource>>) {
    SOURCES.write().unwrap_or_else(|e| e.into_inner()).declared = s;
}
pub fn set_provider_caps_source(s: Option<Arc<dyn ProviderCapsSource>>) {
    SOURCES.write().unwrap_or_else(|e| e.into_inner()).provider = s;
}
pub(crate) fn provider_caps_source() -> Option<Arc<dyn ProviderCapsSource>> {
    sources().provider
}

static PATTERNS: LazyLock<Vec<(Glob, &'static Value)>> = LazyLock::new(|| {
    CAPS.at("patterns")
        .items()
        .iter()
        .map(|p| (Glob::new(p.at("pattern").text()), p.at("caps")))
        .collect()
});

/// `DEFAULT_CAPABILITIES`
pub fn defaults() -> &'static Value {
    CAPS.at("default")
}

/// `{ ...DEFAULT_CAPABILITIES, ...over }`
fn over_defaults(over: &Value) -> Value {
    let mut out = defaults().clone();
    merge(&mut out, over);
    out
}

fn merge(into: &mut Value, from: &Value) {
    if let Some(m) = from.as_object() {
        for (k, v) in m {
            into.set(k, v.clone());
        }
    }
}

/// `capabilitiesFromServiceKind(kind)`
pub fn from_service_kind(kind: &str) -> Option<Value> {
    Some(match kind {
        "imageToText" => json!({"vision": true}),
        "image" => json!({"imageOutput": true}),
        "stt" => json!({"audioInput": true}),
        "tts" => json!({"audioOutput": true}),
        "embedding" => json!({"tools": false}),
        _ => return None,
    })
}

fn declared_for(
    src: &Sources,
    provider: Option<&str>,
    catalog_provider: Option<&str>,
    model: &str,
) -> Option<Value> {
    let source = src.declared.as_ref()?;
    if let Some(d) = source.declared(provider, model) {
        return Some(d);
    }
    // Only CodeBuddy's short aliases resolve to a canonical provider id.
    if provider.and_then(codebuddy::normalize_provider).is_some()
        && catalog_provider.is_some_and(|c| !c.is_empty())
        && catalog_provider != provider
    {
        return source.declared(catalog_provider, model);
    }
    None
}

/// A declared capability only ever turns an existing boolean on.
fn turn_on(result: &mut Value, declared: Option<Value>) {
    if let Some(Value::Object(d)) = declared {
        for k in d.keys() {
            if result.at(k).is_boolean() {
                result.set(k, true);
            }
        }
    }
}

/// Provider-table hits skip [`refine`], but CodeBuddy still needs the caps
/// declared for its custom models.
fn apply_declared(
    mut result: Value,
    src: &Sources,
    provider: Option<&str>,
    catalog_provider: Option<&str>,
    model: &str,
) -> Value {
    if provider.and_then(codebuddy::normalize_provider).is_some() {
        turn_on(&mut result, declared_for(src, provider, catalog_provider, model));
    }
    result
}

fn refine(
    base: &Value,
    src: &Sources,
    catalog_provider: Option<&str>,
    model: &str,
    provider: Option<&str>,
) -> Value {
    let mut result = over_defaults(base);
    if let Some(cat) = &src.catalog {
        if let Some(m) = cat.modalities(catalog_provider, model) {
            for key in ["vision", "pdf", "audioInput", "videoInput"] {
                if m.at(key) == &Value::Bool(true) {
                    result.set(key, true);
                }
            }
        }
        if let Some(l) = cat.limits(catalog_provider, model) {
            for key in ["contextWindow", "maxOutput"] {
                if l.at(key).as_f64().is_some_and(|n| n > 0.0) {
                    result.set(key, l.at(key).clone());
                }
            }
        }
    }
    turn_on(&mut result, declared_for(src, provider, catalog_provider, model));
    if !result.at("vision").truthy() && looks_like_vision_model(model) {
        result.set("vision", true);
    }
    result
}

/// Command Code models without image input; everything else there has vision.
const COMMANDCODE_TEXT_ONLY: [&str; 23] = [
    "deepseek/deepseek-v4-pro",
    "deepseek/deepseek-v4-flash",
    "deepseek/deepseek-v4-flash-fast",
    "zai-org/glm-5.3",
    "zai-org/glm-5.2",
    "zai-org/glm-5.2-fast",
    "zai-org/glm-5.1",
    "zai-org/glm-5",
    "minimaxai/minimax-m2.7",
    "minimax/minimax-m2.7-free",
    "minimaxai/minimax-m2.5",
    "xiaomi/mimo-v2.5-pro",
    "qwen/qwen3.6-max-preview",
    "qwen/qwen3.7-max",
    "meituan/longcat-2.0:free",
    "stepfun/step-3.5-flash",
    "tencent/hy4-preview",
    "tencent/hy3",
    "tencent/hy3-paid",
    "nvidia/nemotron-3-ultra-550b-a55b",
    "poolside/laguna-s-2.1-free",
    "inclusionai/ling-3.0-flash-free",
    "inclusionai/ling-3.0-flash-sante:free",
];

fn is_commandcode_text_only(model: &str) -> bool {
    let key = model.to_lowercase();
    COMMANDCODE_TEXT_ONLY.iter().any(|id| {
        let base = id.rsplit('/').next().unwrap_or(id);
        key == *id
            || key == base
            || key.strip_suffix(base).is_some_and(|rest| rest.ends_with('/'))
    })
}

/// `getCapabilitiesForModel(provider, model)`
pub fn capabilities_for(provider: Option<&str>, model: &str) -> Value {
    capabilities_with_catalog(provider, model, provider)
}

/// `getCapabilitiesForModel(provider, model, catalogProvider)`
pub fn capabilities_with_catalog(
    provider: Option<&str>,
    model: &str,
    catalog_provider: Option<&str>,
) -> Value {
    if model.is_empty() {
        return defaults().clone();
    }
    let src = sources();
    let base = model.rsplit('/').next().unwrap_or(model);
    let cb = provider.and_then(codebuddy::normalize_provider);
    let provider = cb.or(provider);
    let catalog_provider = catalog_provider
        .and_then(codebuddy::normalize_provider)
        .or(catalog_provider);
    let table = CAPS.at("providers");

    // Command Code speaks one wire format for every model, so family patterns
    // must not decide its thinking format or vision.
    if matches!(provider, Some("commandcode" | "cmc")) {
        let caps = table.at("commandcode");
        let entry = jsval::or(caps.at(model), caps.at(base));
        let result = if entry.truthy() {
            over_defaults(entry)
        } else {
            over_defaults(&json!({
                "reasoning": true,
                "thinkingFormat": "commandcode",
                "thinkingEffortSupported": true,
                "vision": !is_commandcode_text_only(model),
                "contextWindow": 1_000_000,
                // The gateway rejects max_tokens above this.
                "maxOutput": 200_000,
            }))
        };
        return apply_declared(result, &src, provider, catalog_provider, model);
    }

    // Live CodeBuddy metadata is complete and must not inherit pattern flags.
    if let (Some(p), Some(live)) = (cb, src.provider.as_ref()) {
        let other = catalog_provider.filter(|c| !c.is_empty() && *c != p);
        let remote = live
            .caps(p, model)
            .or_else(|| live.caps(p, base))
            .or_else(|| other.and_then(|c| live.caps(c, model)))
            .or_else(|| other.and_then(|c| live.caps(c, base)));
        if let Some(r) = remote {
            return apply_declared(over_defaults(&r), &src, provider, catalog_provider, model);
        }
    }

    if let Some(p) = provider.filter(|p| !p.is_empty()) {
        let caps = table.at(p);
        let entry = jsval::or(caps.at(model), caps.at(base));
        if entry.truthy() {
            return apply_declared(over_defaults(entry), &src, provider, catalog_provider, model);
        }
    }

    let normalized = re!(r"^glm-(\d+)-(\d+)(?=-|$)", "i").sub(base, "glm-$1.$2");
    let exact = CAPS.at("models");
    for id in [base, model, normalized.as_str()] {
        if exact.at(id).truthy() {
            return refine(exact.at(id), &src, catalog_provider, model, provider);
        }
    }

    let dashed = re!(r"[\s_]+", "g").sub(&normalized, "-").to_lowercase();
    let (n, m) = (normalized.to_lowercase(), model.to_lowercase());
    for (glob, caps) in PATTERNS.iter() {
        if glob.matches_lower(&n) || glob.matches_lower(&m) || (dashed != n && glob.matches_lower(&dashed)) {
            return refine(caps, &src, catalog_provider, model, provider);
        }
    }
    refine(&Value::Null, &src, catalog_provider, model, provider)
}

/// `isGemini4Model(model)`: drops sampling params and needs merged user turns.
pub fn is_gemini4_model(model: &str) -> bool {
    re!(r"(?:^|\/)gemini-(?:4|helium)(?:$|[-.(])", "i").test(model)
}

/// `aggregateComboCapabilities(comboModels, comboLookup, resolveCaps)`
pub fn aggregate_combo(
    models: &[String],
    lookup: &dyn Fn(&str) -> Option<Vec<String>>,
    resolve: &dyn Fn(&str) -> Option<Value>,
) -> Option<Value> {
    aggregate(models, lookup, resolve, 0)
}

fn aggregate(
    models: &[String],
    lookup: &dyn Fn(&str) -> Option<Vec<String>>,
    resolve: &dyn Fn(&str) -> Option<Value>,
    depth: usize,
) -> Option<Value> {
    if models.is_empty() || depth > 6 {
        return None;
    }
    let all: Vec<Value> = models
        .iter()
        .map(|full| {
            if !full.contains('/')
                && let Some(nested) = lookup(full)
            {
                return aggregate(&nested, lookup, resolve, depth + 1)
                    .or_else(|| resolve(full))
                    .unwrap_or_else(|| capabilities_for(None, full));
            }
            let (provider, model) = match full.split_once('/') {
                Some((p, m)) => (Some(p), m),
                None => (None, full.as_str()),
            };
            let mut local = capabilities_for(provider, model);
            if let Some(o) = resolve(full) {
                merge(&mut local, &o);
            }
            local
        })
        .collect();
    let first = &all[0];
    let any = |k: &str| all.iter().any(|c| c.at(k).truthy());
    let nums = |k: &str| all.iter().map(|c| c.at(k).as_f64().unwrap_or(f64::NAN)).collect::<Vec<_>>();
    let min = nums("contextWindow").into_iter().fold(f64::INFINITY, js_min);
    let max = nums("maxOutput").into_iter().fold(f64::NEG_INFINITY, js_max);
    let mut out = json!({});
    for k in ["vision", "pdf", "audioInput", "videoInput", "imageOutput", "audioOutput", "search"] {
        out.set(k, any(k));
    }
    out.set("tools", all.iter().all(|c| c.at("tools").truthy()));
    for k in ["reasoning", "thinkingFormat", "thinkingCanDisable", "thinkingRange"] {
        out.set_opt(k, first.get(k).cloned());
    }
    out.set("contextWindow", jsval::num(min));
    out.set("maxOutput", jsval::num(max));
    Some(out)
}

fn js_min(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() { f64::NAN } else { a.min(b) }
}
fn js_max(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() { f64::NAN } else { a.max(b) }
}
