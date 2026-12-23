use jsval::{Js, Value, json, num, to_number};
use rorchestrator_translator::concerns::*;

#[test]
fn parity() {
    parity::Suite::new()
        .module("open-sse/translator/concerns/chunk.js", |c| {
            let (m, f) = (c.arg(0), c.arg(2));
            // `model: undefined` drops the key in JS.
            let mut out = chunk::build_chunk(m.at("id"), m.at("created"), m.at("model"), c.arg(1).clone(), f.as_str());
            if !m.has("model") {
                jsval::JsMut::del(&mut out, "model");
            }
            c.ret(out)
        })
        .module("open-sse/translator/concerns/finishReason.js", |c| match c.f.as_str() {
            "toOpenAIFinish" => c.ret(finish::to_openai(c.arg(0), c.str(1))),
            _ => c.ret(finish::to_claude(c.str(0))),
        })
        .module("open-sse/translator/concerns/json.js", |c| {
            c.ret(message::safe_parse_json(c.arg(0), c.arg(1).clone()))
        })
        .module("open-sse/translator/concerns/message.js", |c| match c.f.as_str() {
            "stripAnthropicBillingHeader" => c.ret(message::strip_anthropic_billing_header(c.str(0))),
            _ => c.ret(message::collapse_text_parts(
                c.arg(0).items().to_vec(),
                c.arg(1).at("preserveCacheControl").truthy(),
            )),
        })
        .module("open-sse/translator/concerns/reasoning.js", |c| match c.f.as_str() {
            "reasoningDelta" => c.ret(reasoning::reasoning_delta(c.arg(0).clone(), c.bool(1))),
            "liftReasoningAliases" => {
                let mut d = c.arg(0).clone();
                reasoning::lift_reasoning_aliases(&mut d);
                c.ret(d)
            }
            _ => c.ret(reasoning::extract_reasoning_text(c.arg(0))),
        })
        .module("open-sse/translator/concerns/thinking.js", |c| match c.f.as_str() {
            "effortToBudget" => c.ret(json!(thinking::effort_to_budget(c.str(0)))),
            "effortToThinkingLevel" => c.ret(thinking::effort_to_thinking_level(c.str(0))),
            "budgetToLevel" => c.ret(json!(thinking::budget_to_level(c.f64(0)))),
            _ => c.ret(json!(thinking::budget_to_effort(c.f64(0)))),
        })
        .module("open-sse/translator/concerns/usage.js", |c| match c.f.as_str() {
            "buildUsage" => {
                let n = |k: &str| c.arg(0).at(k).as_f64().unwrap_or(0.0);
                c.ret(usage::build_usage(usage::Usage {
                    prompt: n("promptTokens"),
                    completion: n("completionTokens"),
                    total: n("totalTokens"),
                    cached: n("cachedTokens"),
                    cache_creation: n("cacheCreationTokens"),
                    reasoning: n("reasoningTokens"),
                }))
            }
            _ => c.ret_opt(usage::to_openai_usage(c.arg(0), c.str(1))),
        })
        .module("open-sse/translator/formats/maxTokens.js", |c| {
            let ceiling = c.has_arg(1).then(|| to_number(c.arg(1)));
            c.ret(max_tokens::adjust_max_tokens(c.arg(0), ceiling))
        })
        .module("open-sse/translator/concerns/toolCall.js", |c| match c.f.as_str() {
            "fallbackToolCallId" => c.ret(tool_call::fallback_tool_call_id(c.has_arg(0).then(|| c.arg(0)))),
            "generateToolCallId" => {
                let n = |i: usize| c.arg(i).as_u64().unwrap_or(0) as usize;
                c.ret(tool_call::generate_tool_call_id(n(0), n(1), c.str(2)))
            }
            "ensureToolCallIds" => {
                let mut b = c.arg(0).clone();
                tool_call::ensure_tool_call_ids(&mut b);
                c.ret(b.clone()).after(0, b)
            }
            "fixMissingToolResponses" => {
                let mut b = c.arg(0).clone();
                tool_call::fix_missing_tool_responses(&mut b);
                c.ret(b.clone()).after(0, b)
            }
            "getToolCallIds" => c.ret(tool_call::tool_call_ids(c.arg(0))),
            "hasToolResults" => c.ret(tool_call::has_tool_results(c.arg(0), c.arg(1).items())),
            "defaultClaudeToolType" => {
                let mut t = c.arg(0).clone();
                tool_call::default_claude_tool_type(&mut t);
                c.ret(t)
            }
            _ => c.ret(tool_call::should_default_claude_tool_type(c.str(0), c.str(1), c.arg(2))),
        })
        .run();
    let _: (Value, Value) = (num(0.0), json!(null));
}
