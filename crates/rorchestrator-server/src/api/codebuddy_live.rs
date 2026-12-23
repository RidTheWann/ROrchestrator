//! What CodeBuddy says about its models, for the capability tables
//! (`open-sse/providers/codebuddyMetadataOverride.js`, and the store of
//! `open-sse/services/codebuddyModels.js`).

use jsval::{Js, Value};
use rorchestrator_providers::capabilities::{ProviderCapsSource, set_provider_caps_source};
use rorchestrator_providers::codebuddy::{legacy_aliases, normalize_model_id, normalize_provider};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, PoisonError, RwLock};

/// By provider, as `normalize_model` made them.
static KNOWN: LazyLock<RwLock<HashMap<String, Vec<Value>>>> = LazyLock::new(Default::default);

/// `restoreCodeBuddyCatalog(provider, entries)`
pub fn remember(provider: &str, entries: &[Value]) {
    if !entries.is_empty() {
        KNOWN.write().unwrap_or_else(PoisonError::into_inner).insert(provider.into(), entries.to_vec());
    }
}

/// `getCodeBuddyModelMetadata(provider, model)`
fn find(provider: &str, model: &str) -> Option<Value> {
    let provider = normalize_provider(provider)?;
    let known = KNOWN.read().unwrap_or_else(PoisonError::into_inner);
    // Both sites have the same models.
    let entries = known.get(provider).or_else(|| known.get("codebuddy-cn").filter(|_| provider == "codebuddy-intl"))?;
    let id = normalize_model_id(model);
    let legacy = legacy_aliases();
    let by_id = |id: &str| entries.iter().find(|e| e.at("id").eq_str(id));
    let by_alias = || entries.iter().find(|e| e.at("aliases").items().iter().any(|a| a.eq_str(&id)));
    legacy.at(&id).as_str().and_then(by_id).or_else(by_alias).or_else(|| by_id(&id)).cloned()
}

struct Live;

impl ProviderCapsSource for Live {
    fn caps(&self, provider: &str, model: &str) -> Option<Value> {
        find(provider, model).map(|e| e.at("caps").clone())
    }

    fn levels(&self, provider: &str, model: &str) -> Option<Vec<String>> {
        let levels = find(provider, model)?.at("thinkingLevels").as_array()?.iter().map(|l| l.text().to_string()).collect();
        Some(levels)
    }
}

/// `installCodeBuddyMetadataSource()`
pub fn install() {
    set_provider_caps_source(Some(Arc::new(Live)));
}
