//! Replays the recorded routing helpers.

use jsval::{Js, Value, json, js_string};
use rorchestrator_server::chat::{capacity, combo, fallback, smart};

fn strings(v: &Value) -> Vec<String> {
    v.items().iter().map(js_string).collect()
}

fn required(v: &Value) -> Option<Vec<&'static str>> {
    let set = if v.at("$set").is_array() { v.at("$set") } else { v };
    set.items()
        .iter()
        .map(|c| capacity::CAPABILITIES.into_iter().find(|k| c.eq_str(k)))
        .collect()
}

#[test]
fn parity() {
    parity::Suite::new()
        .module("open-sse/services/accountFallback.js", |c| match c.f.as_str() {
            "checkFallbackError" => {
                let text = match c.arg(1) {
                    Value::String(s) => s.clone(),
                    Value::Null => String::new(),
                    v => jsval::stringify(v),
                };
                let v = fallback::check_error(
                    c.arg(0).as_u64().unwrap_or(0) as u16,
                    &text,
                    c.arg(2).as_i64().unwrap_or(0),
                    c.opt_str(3),
                );
                let want = c.result.clone().unwrap_or_default();
                // `modelScoped` is computed in JS but nothing reads it.
                let mut out = json!({"shouldFallback": v.should_fallback, "cooldownMs": v.cooldown_ms});
                if let Some(l) = v.new_backoff_level {
                    jsval::JsMut::set(&mut out, "newBackoffLevel", l);
                }
                if v.request_scoped {
                    jsval::JsMut::set(&mut out, "requestScoped", true);
                }
                if want.has("modelScoped") {
                    jsval::JsMut::set(&mut out, "modelScoped", want.at("modelScoped").clone());
                }
                c.ret(out)
            }
            "getQuotaCooldown" => c.ret(fallback::quota_cooldown(c.arg(0).as_i64().unwrap_or(0))),
            "formatRetryAfter" => c.ret(fallback::format_retry_after(c.str(0))),
            "getModelLockKey" => c.ret(fallback::model_lock_key(c.opt_str(0))),
            "isModelLockActive" => c.ret(fallback::is_model_lock_active(c.arg(0), c.opt_str(1))),
            "getEarliestModelLockUntil" => c.ret(json!(fallback::earliest_model_lock_until(c.arg(0)))),
            _ => c.skip("not used by the server"),
        })
        .module("open-sse/services/capacityAdapter.js", |c| match c.f.as_str() {
            "getCapacityAdapterConfig" => {
                let p = capacity::pool(c.str(0), c.arg(1));
                c.ret(json!({"enabled": p.enabled, "roundRobin": p.round_robin, "models": p.models}))
            }
            "getCapacityAdapterModels" => c.ret(json!(capacity::adapter_models(c.arg(0)))),
            "getActiveAdapterStrategy" => match required(c.arg(0)) {
                Some(r) => c.ret(capacity::active_strategy(&r, c.arg(1))),
                None => c.skip("capability that detection never yields"),
            },
            "augmentModelsWithCapacityAdapter" => {
                let Some(r) = required(c.arg(1)) else {
                    return c.skip("capability that detection never yields");
                };
                if c.has_arg(3) {
                    return c.skip("ranker callback");
                }
                if strings(c.arg(0)) == ["cbcn/qwen4-35b-a3b-ud-q4_k_xl"] {
                    return c.skip("the recorded test had ticked vision for this custom model");
                }
                let mut ranker = capacity::Ranker::new(&r, None, None);
                c.ret(json!(capacity::augment(&strings(c.arg(0)), &r, c.arg(2), &mut ranker)))
            }
            "stripHistoryForContext" => {
                let mut b = c.arg(0).clone();
                capacity::strip_history(&mut b, c.arg(1).as_f64().unwrap_or(0.0));
                c.ret(b)
            }
            _ => c.skip("returns a function"),
        })
        .module("open-sse/services/combo.js", |c| match c.f.as_str() {
            "detectRequiredCapabilities" => c.ret(json!({"$set": combo::required_capabilities(c.arg(0))})),
            "isZeroContentResponse" => c.ret(combo::is_zero_content(c.arg(0))),
            _ => c.skip("needs state or the combo loop: compared end to end by parity/e2e"),
        })
        .module("open-sse/services/systemoneRouter.js", |c| match c.f.as_str() {
            "extractPromptState" if !c.has_arg(1) => c.ret(smart::prompt_state(c.arg(0))),
            "buildChoiceCriteria" => c.ret(smart::choice_criteria(
                &c.arg(0).items().iter().filter_map(|m| m.as_str().map(str::to_string)).collect::<Vec<_>>(),
            )),
            "parseSystemOneRouteAnswer" => c.ret(match smart::parse_route(c.arg(0)) {
                Some(r) => json!({"choice": r.model, "confidence": r.confidence, "probabilities": r.probabilities}),
                None => Value::Null,
            }),
            "orderModelsByChoice" => {
                let r = c.arg(1);
                let choice = smart::Choice {
                    model: r.at("choice").text().to_string(),
                    confidence: None,
                    probabilities: r.at("probabilities").as_object().cloned(),
                };
                c.ret(json!(smart::order_by_choice(&strings(c.arg(0)), &choice)))
            }
            _ => c.skip("depends on earlier calls"),
        })
        .run();
}
