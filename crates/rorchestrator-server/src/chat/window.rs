//! How much a model takes in. Agent Chat makes room by it, and a combo sends a long conversation to
//! a member that can hold it.

use super::client::split_context_marker;
use super::{capacity, leftover, log, resolve};
use jsval::{Js, Value, re};
use rorchestrator_providers::capabilities::capabilities_for;
use rorchestrator_translator::concerns::thinking_unified::strip_thinking_suffix;
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, MutexGuard};

/// Tokens.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Window {
    /// The window as it is advertised.
    pub whole: f64,
    /// How long a request may be.
    pub input: f64,
    /// The longest answer.
    pub output: f64,
}

impl Window {
    /// The safe spot: up to here a conversation may grow. A tenth stays free, as Codex does it, or
    /// what a long step of an agent needs if that is more, but never over a quarter.
    pub fn room(&self) -> f64 {
        self.input - (self.input * 0.1).max(self.output.min(16_000.0).min(self.input * 0.25))
    }
}

/// Limits that providers have turned out to have, by model.
static LEARNED: LazyLock<Mutex<HashMap<String, f64>>> = LazyLock::new(Mutex::default);

fn learned() -> MutexGuard<'static, HashMap<String, f64>> {
    LEARNED.lock().unwrap_or_else(|e| e.into_inner())
}

/// A request of about `tokens` was refused as too long, so the next ones have to be shorter. It
/// counts until the program ends: the account may have another plan by then.
pub fn learn(model: &str, tokens: f64) {
    let known = of(model);
    let input = (tokens * 0.8).min(known.input * 0.8).max(4_000.0);
    log::warn("CONTEXT", &format!("{model} refused about {tokens:.0} tokens, taking {input:.0} as its limit"));
    learned().insert(model.to_string(), input);
}

/// The window of one model.
pub fn of(name: &str) -> Window {
    let info = resolve::model_info(name).ok();
    let provider = info.as_ref().and_then(|i| i.provider.as_deref());
    let model = strip_thinking_suffix(info.as_ref().map_or(name, |i| &i.model));
    let (plain, marker) = split_context_marker(&model);
    // Codex lists its long models under the name with the mark.
    let model = if provider == Some("claude") { &plain } else { &model };
    let caps = capabilities_for(provider, model);
    let number = |key: &str, other: f64| caps.at(key).as_f64().filter(|n| *n > 0.0).unwrap_or(other);
    let (mut whole, output) = (number("contextWindow", 200_000.0), number("maxOutput", 64_000.0));
    if marker.is_some() {
        whole = whole.max(1_000_000.0);
    }
    // OpenAI keeps the room for the longest answer free: 272k of 400k can be filled. What is known of
    // Codex is that limit already.
    let shares = provider != Some("codex") && whole >= 400_000.0 && re!(r"(^|/)gpt-([5-9]|\d\d)", "i").test(model);
    let input = if shares && output <= whole / 2.0 { whole - output } else { whole };
    match learned().get(name) {
        Some(most) if *most < input => Window { whole: *most, input: *most, output },
        _ => Window { whole, input, output },
    }
}

/// The models behind a name: of a combo all members, through combos inside of it, and the lead of a
/// team first. A name that is no combo stands for itself.
pub fn models(name: &str) -> Vec<String> {
    let settings = rorchestrator_db::settings::get_settings().unwrap_or_default();
    let (mut out, mut open, mut entered) = (Vec::new(), vec![name.to_string()], Vec::new());
    while let Some(next) = open.pop() {
        let members = resolve::combo_models(&next).ok().flatten();
        let Some(members) = members.filter(|_| !entered.contains(&next)) else {
            if !entered.contains(&next) && !out.contains(&next) {
                out.push(next);
            }
            continue;
        };
        let own = settings.at("comboStrategies").at(&next);
        let strategy = jsval::or(own.at("fallbackStrategy"), settings.at("comboStrategy"));
        let lead = own.at("leadModel").non_empty().filter(|_| strategy.eq_str("orchestrator"));
        entered.push(next);
        open.extend(members.items().iter().filter_map(Value::as_str).rev().map(str::to_string));
        open.extend(lead.map(|l| l.trim().to_string()));
    }
    out
}

/// The window of the member that takes in most, which is who gets a conversation in the end that
/// fits nobody else. A model stands for itself.
pub fn largest(name: &str) -> Window {
    let members = models(name);
    let here: Vec<&String> = members.iter().filter(|m| !leftover::out_of_reach(m)).collect();
    let here = if here.is_empty() { members.iter().collect() } else { here };
    here.into_iter().map(|m| of(m)).max_by(|a, b| a.input.total_cmp(&b.input)).unwrap_or_else(|| of(name))
}

/// Members that are clearly too small for a request of `need` tokens go behind the others. None is
/// left out: the numbers may be old, and then the last one still answers.
pub fn fitting_first(models: Vec<String>, need: f64) -> Vec<String> {
    // The smallest windows there are. Most requests end here, without a look into the database.
    if models.len() < 2 || need < 4_000.0 {
        return models;
    }
    let (mut fit, small): (Vec<String>, Vec<String>) = models.into_iter().partition(|m| largest(m).input >= need);
    if !fit.is_empty() && !small.is_empty() {
        log::info("COMBO", &format!("about {need:.0} tokens are too much for {}, trying the others first", small.join(", ")));
    }
    fit.extend(small);
    fit
}

/// About how many tokens a request has at least.
pub fn tokens(body: &Value) -> f64 {
    capacity::length(body) as f64 / 4.0
}

/// Whether a provider refused a request because it is too long. Limits for each minute are something else.
pub fn is_overflow(error: &str) -> bool {
    re!(r"context[ _-]?(length|window|limit|size)|maximum context|(prompt|input|conversation|request)( is)? too (long|large)|(prompt|input)[ _]tokens? (limit )?exceed|input token count|maximum number of tokens|content_length_exceeds|reduce the length|too many (input )?tokens", "i").test(error)
        && !re!(r"per[ -](minute|day|hour)|\b(tpm|tpd|rpm)\b|rate[ _-]?limit|quota", "i").test(error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_safe_spot() {
        let room = |input: f64, output: f64| Window { whole: input, input, output }.room();
        assert_eq!(room(1_000_000.0, 128_000.0), 900_000.0);
        assert_eq!(room(200_000.0, 64_000.0), 180_000.0);
        assert_eq!(room(272_000.0, 128_000.0), 244_800.0);
        assert_eq!(room(64_000.0, 32_000.0), 48_000.0);
        // A model can be so small that a long answer would take all of it.
        assert_eq!(room(16_000.0, 16_000.0), 12_000.0);
    }

    #[test]
    fn a_refusal_is_told_from_a_limit_of_time() {
        for text in [
            "prompt is too long: 215000 tokens > 200000 maximum",
            "Your input exceeds the context window of this model. Please adjust your input and try again.",
            "This model's maximum context length is 128000 tokens. However, your messages resulted in 130000 tokens.",
            "Input tokens exceed the configured limit of 272000 tokens.",
            "The input token count (1100000) exceeds the maximum number of tokens allowed (1048576).",
            "CONTENT_LENGTH_EXCEEDS_THRESHOLD",
            "Input is too long for requested model.",
            "context_length_exceeded",
        ] {
            assert!(is_overflow(text), "{text}");
        }
        for text in [
            "Request too large for model x on tokens per minute (TPM): Limit 6000, Requested 9000",
            "Rate limit reached: too many tokens",
            "You exceeded your current quota",
            "The model could not be reached (HTTP 502).",
            "max_tokens is too large: 200000",
        ] {
            assert!(!is_overflow(text), "{text}");
        }
    }
}
