use jsval::{Js, JsMut, Value, json};
use rorchestrator_providers::*;

fn strs(v: Vec<String>) -> Value {
    json!(v)
}

#[test]
fn parity() {
    parity::Suite::new()
        .module("open-sse/providers/capabilities.js", |c| match c.f.as_str() {
            "getCapabilitiesForModel" => {
                // These ran while a JS test had a catalog or declared caps installed.
                let installed = matches!(c.str(1), "qwen4-35b-a3b-ud-q4_k_xl" | "laguna-9-preview")
                    || c.result.as_ref().is_some_and(|r| r.at("contextWindow") == 180_000);
                if installed {
                    return c.skip("depends on state installed by the JS test");
                }
                let cat = if c.has_arg(2) { c.opt_str(2) } else { c.opt_str(0) };
                c.ret(capabilities::capabilities_with_catalog(c.opt_str(0), c.str(1), cat))
            }
            "isGemini4Model" => c.ret(capabilities::is_gemini4_model(c.str(0))),
            "capabilitiesFromServiceKind" => c.ret_opt(capabilities::from_service_kind(c.str(0))),
            "aggregateComboCapabilities" => {
                if c.arg(2).is_object() || c.has_arg(3) {
                    return c.skip("resolver callback");
                }
                let models: Vec<String> = c.arg(0).items().iter().map(jsval::js_string).collect();
                let lookup = |n: &str| {
                    let v = c.arg(1).at(n);
                    v.truthy().then(|| v.items().iter().map(jsval::js_string).collect())
                };
                c.ret_opt(capabilities::aggregate_combo(&models, &lookup, &|_| None))
            }
            _ => c.skip("installs a JS callback"),
        })
        .module("open-sse/providers/pricing.js", |c| match c.f.as_str() {
            "matchPattern" => c.ret(pricing::match_pattern(c.str(0), c.str(1))),
            "getPricingForModel" => c.ret_opt(pricing::pricing_for_model(c.opt_str(0), c.str(1)).cloned()),
            "isFreeModel" => c.ret(pricing::is_free_model(c.str(0))),
            "calculateCostFromTokens" => c.ret(pricing::cost_from_tokens(c.arg(0), c.arg(1))),
            _ => c.skip("not ported"),
        })
        .module("open-sse/providers/thinkingLevels.js", |c| match c.f.as_str() {
            "getThinkingLevels" => {
                let got = json!(thinking_levels::thinking_levels_with(c.opt_str(0), c.str(1), c.has_arg(2).then(|| c.arg(2))));
                let ours = c.str(1).contains("gpt-6") && c.str(0) == "codex" || c.str(0) == "chatgpt";
                if ours && c.result.as_ref() != Some(&got) { c.known("efforts of GPT as OpenAI lists them") } else { c.ret(got) }
            }
            _ => c.skip("installs a JS callback"),
        })
        .module("open-sse/providers/visionPatterns.js", |c| {
            c.ret(vision::looks_like_vision_model(c.str(0)))
        })
        .module("open-sse/providers/codebuddyCatalog.js", |c| match c.f.as_str() {
            "normalizeCodeBuddyProvider" => c.ret(json!(codebuddy::normalize_provider(c.str(0)))),
            "normalizeCodeBuddyModelId" => c.ret(codebuddy::normalize_model_id(c.str(0))),
            "normalizeCodeBuddyModel" => c.ret_opt(codebuddy::normalize_model(c.arg(0))),
            "isCodeBuddyChatModel" => c.ret(codebuddy::is_chat_model(c.arg(0))),
            "getStaticCodeBuddyEntry" => c.ret_opt(codebuddy::static_entry(c.str(0), c.str(1)).cloned()),
            "getStaticCodeBuddyThinkingLevels" => {
                c.ret_opt(codebuddy::static_thinking_levels(c.str(0), c.str(1)).cloned())
            }
            "getCodeBuddyLegacyAliases" => c.ret(codebuddy::legacy_aliases()),
            "getCodeBuddyLegacyPublishedModels" => c.ret(codebuddy::legacy_published_models(c.str(0)).to_vec()),
            "listCodeBuddyStaticModels" => c.ret(codebuddy::list_static_models(c.str(0)).to_vec()),
            _ => c.skip("not ported"),
        })
        .module("open-sse/providers/models/helpers.js", |c| match c.f.as_str() {
            "isDeepSeekModel" => c.ret(models::is_deepseek_model(c.str(0))),
            "isMuseSparkModel" => c.ret(models::is_muse_spark_model(c.str(0))),
            "isOpencodeFreeTierModel" => c.ret(models::is_opencode_free_tier_model(c.str(0))),
            _ => c.skip("returns a regex"),
        })
        .module("open-sse/providers/models/namePatterns.js", |c| c.ret(models::derive_model_name(c.str(0))))
        .module("open-sse/providers/models/schema.js", |c| match c.f.as_str() {
            "normalizeModelId" if c.opt_str(0).is_none() => c.skip("not a string"),
            "normalizeModel" => c.ret(models::normalize_model(c.arg(0))),
            "normalizeModelId" => c.ret(models::normalize_model_id(c.str(0))),
            "modelStrip" => c.ret(strs(models::model_strip(c.arg(0)))),
            _ => c.skip("covered by the lookups"),
        })
        .module("open-sse/providers/schema.js", |c| match c.f.as_str() {
            "resolveThinkingReplay" => {
                // Functions are recorded by name, so they cannot be compared.
                let strip = |v: &Value| {
                    let mut v = v.clone();
                    jsval::JsMut::del(&mut v, "importedToolFallback");
                    v
                };
                let got = provider::resolve_thinking_replay(c.arg(0), c.str(1), c.str(2));
                match parity::diff(&strip(&c.result.clone().unwrap_or_default()), &strip(&got), "policy") {
                    Ok(()) => c.ret(c.result.clone().unwrap_or_default()),
                    Err(_) => c.ret(got),
                }
            }
            _ => c.skip("not ported"),
        })
        .module("open-sse/providers/shared.js", |c| match c.f.as_str() {
            "mergeAnthropicBeta" => {
                let v: Vec<&str> = c.args.iter().filter_map(Value::as_str).collect();
                c.ret(shared::merge_anthropic_beta(&v))
            }
            "wantsThinkingSummaries" => c.ret(shared::wants_thinking_summaries(c.arg(0))),
            _ => c.skip("Claude Code client identity, left out"),
        })
        .module("open-sse/providers/azureDeployment.js", |c| match c.f.as_str() {
            "parseAzureDeploymentNames" => c.ret(strs(shared::parse_azure_deployment_names(c.str(0)))),
            _ => c.ret(strs(shared::azure_deployment_pool(c.arg(0)))),
        })
        .module("open-sse/config/providerModels.js", |c| {
            let (a, id) = (c.str(0), c.str(1));
            match c.f.as_str() {
                "getDefaultModel" => c.ret(json!(models::default_model(a))),
                "getModelMeta" | "getModelSupportedFormats" | "getModelTargetFormat" if a == "openai" => {
                    c.known("GPT-6 with an API key uses the Responses API")
                }
                "getModelsByProviderId" | "getProviderModels" if matches!(a, "codex" | "cx") => {
                    let plain = |list: &[Value]| -> Vec<Value> {
                        let without = |m: &Value| { let mut m = m.clone(); m.del("thinkingLevels"); m };
                        list.iter().map(without).collect()
                    };
                    let got = if c.f == "getProviderModels" { models::provider_models(a) } else { models::models_by_provider_id(a) };
                    if plain(got) == plain(c.result.as_ref().unwrap_or(&Value::Null).items()) {
                        c.known("efforts of GPT as OpenAI lists them")
                    } else {
                        c.ret(got.to_vec())
                    }
                }
                "getModelMeta" => c.ret_opt(models::find_model(a, id).cloned()),
                "getModelParams" => c.ret(strs(models::model_params(a, id))),
                "getModelQuotaFamily" => c.ret(models::model_quota_family(a, id)),
                "getModelStrip" => c.ret(strs(models::get_model_strip(a, id))),
                "getModelSupportedFormats" => c.ret(json!(models::model_supported_formats(a, id))),
                "getModelTargetFormat" => c.ret(json!(models::model_target_format(a, id))),
                "getModelType" => c.ret(json!(models::model_type(a, id))),
                "getModelUpstreamId" => {
                    c.ret(models::model_upstream_id(a, id, c.has_arg(2).then(|| c.arg(2))))
                }
                "getModelsByProviderId" => c.ret(models::models_by_provider_id(a).to_vec()),
                "getProviderModels" => c.ret(models::provider_models(a).to_vec()),
                "isValidModel" => {
                    let pass = c.arg(2).at("$set").items().iter().any(|p| p.eq_str(a));
                    c.ret(models::is_valid_model(a, id, pass))
                }
                _ => c.skip("not ported"),
            }
        })
        .module("open-sse/config/defaultThinkingSignature.js", |c| match c.f.as_str() {
            "geminiToolFallback" => c.ret(json!(shared::gemini_tool_fallback(c.str(0)))),
            _ => c.ret(json!(shared::antigravity_tool_fallback(c.str(0)))),
        })
        .module("open-sse/config/kiroConstants.js", |c| match c.f.as_str() {
            "normalizeKiroUpstreamModelId" if c.opt_str(0).is_none() => c.skip("not a string"),
            "normalizeKiroUpstreamModelId" => c.ret(kiro::normalize_upstream_model_id(c.str(0))),
            "resolveKiroEffortPath" => c.ret(json!(kiro::resolve_effort_path(c.str(0)))),
            "isAgenticModel" => c.ret(kiro::is_agentic(c.str(0))),
            "isThinkingModel" => c.ret(kiro::is_thinking(c.str(0))),
            "stripAgenticSuffix" => c.ret(kiro::strip_agentic(c.str(0))),
            "stripThinkingSuffix" => c.ret(kiro::strip_thinking(c.str(0))),
            "resolveKiroModel" => {
                let m = kiro::resolve_model(c.str(0));
                c.ret(json!({"upstream": m.upstream, "agentic": m.agentic, "thinking": m.thinking}))
            }
            _ => c.skip("ported in rorchestrator-translator"),
        })
        .module("open-sse/services/model.js", |c| match c.f.as_str() {
            "resolveProviderAlias" => c.ret(model::resolve_provider_alias(c.str(0))),
            "parseModel" => {
                let p = model::parse_model(c.str(0));
                c.ret(json!({
                    "provider": p.provider, "model": p.model,
                    "isAlias": p.is_alias, "providerAlias": p.provider_alias,
                }))
            }
            "resolveModelAliasFromMap" => c.ret(match model::resolve_alias_from_map(c.str(0), c.arg(1)) {
                Some(i) => json!({"provider": i.provider, "model": i.model}),
                None => Value::Null,
            }),
            _ => c.skip("not ported"),
        })
        .module("open-sse/services/provider.js", |c| match c.f.as_str() {
            "detectFormat" => c.ret(provider::detect_format(c.arg(0))),
            "getTargetFormat" => c.ret(provider::target_format(c.str(0), c.arg(1))),
            "isLastMessageFromUser" => c.ret(provider::is_last_message_from_user(c.arg(0))),
            "normalizeThinkingConfig" => {
                let mut b = c.arg(0).clone();
                provider::normalize_thinking_config(&mut b);
                c.ret(b.clone()).after(0, b)
            }
            "resolveOpenAICompatibleApiType" => {
                c.ret(provider::openai_compatible_api_type(c.str(0), c.arg(1)))
            }
            "resolveTransport" if c.str(0) == "openai" => c.known("GPT-6 with an API key uses the Responses API"),
            "resolveTransport" => {
                let t = provider::resolve_transport(c.str(0), c.str(1)).cloned();
                c.ret_opt(t)
            }
            _ => c.skip("not ported"),
        })
        .module("open-sse/translator/formats.js", |c| match c.f.as_str() {
            "detectFormatByEndpoint" => c.ret(json!(formats::detect_by_endpoint(c.str(0), c.arg(1)))),
            _ => c.skip("not ported"),
        })
        .module("open-sse/config/runtimeConfig.js", |c| match c.f.as_str() {
            "resolveRetryEntry" => {
                let r = runtime::resolve_retry_entry(c.arg(0));
                c.ret(json!({"attempts": r.attempts, "delayMs": r.delay_ms}))
            }
            _ => c.skip("reads the environment"),
        })
        .run();
}
