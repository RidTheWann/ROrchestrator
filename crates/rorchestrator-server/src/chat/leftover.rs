//! Eligibility of accounts and formats in a combo.

use super::reply::{Reply, error};
use super::resolve::{model_info, provider_id};
use super::log;
use rorchestrator_db::connections::get_provider_connections;
use rorchestrator_providers::data::provider_config;

/// The reply to a request for `model`, or for a provider when it has no model.
pub fn refuse(model: &str, provider: &str) -> Reply {
    let known = model_info(model).ok().filter(|_| !model.is_empty()).and_then(|i| i.provider);
    let message = refusal(known.as_deref().unwrap_or(provider));
    log::warn("CHAT", &message);
    error(501, &message, Vec::new())
}

/// What the user reads.
pub fn refusal(provider: &str) -> String {
    let what = match provider {
        "" => "This request".to_string(),
        p if rorchestrator_exec::may_run_here(p) => format!("This {p} account or model"),
        p => format!("Provider {p}"),
    };
    format!("{what} does not support this connection type. Check the provider and authentication settings.")
}

/// Whether a request for this model would be refused.
pub fn out_of_reach(name: &str) -> bool {
    // Combos and unknown names have no provider.
    let Some((provider, model)) = model_info(name).ok().and_then(|i| Some((i.provider?, i.model))) else {
        return false;
    };
    if !rorchestrator_exec::may_run_here(&provider) {
        return provider_config(&provider).is_object();
    }
    let accounts = get_provider_connections(Some(provider_id(&provider)), Some(true)).unwrap_or_default();
    !accounts.is_empty() && accounts.iter().all(|a| !rorchestrator_exec::runs_here(&provider, &model, a))
}

/// The members of a combo that can answer. When none can, the first one stays
/// to tell why.
pub fn within_reach(members: Vec<String>) -> Vec<String> {
    let (gone, mut kept): (Vec<_>, Vec<_>) = members.into_iter().partition(|m| out_of_reach(m));
    if kept.is_empty() {
        kept.extend(gone.into_iter().take(1));
    } else if !gone.is_empty() {
        log::warn("COMBO", &format!("unsupported connections: {} left out", gone.join(", ")));
    }
    kept
}
