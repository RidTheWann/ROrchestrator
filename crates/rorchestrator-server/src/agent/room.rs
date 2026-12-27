//! What fits into a conversation of Agent Chat, and what goes first when it gets full.

use super::run::{complete, is_from_user, last_request};
use crate::chat::window::{self, Window};
use jsval::{Js, JsMut, Value, json};

/// Characters of a token, as long as a model has not counted for itself. Rather too few: a
/// conversation that is taken for too long only costs a little room.
const RATE: f64 = 3.3;
/// What is left of the room after some was made, so that it does not have to be made again soon.
const GOAL: f64 = 0.6;
pub const REMOVED: &str = "[Removed to save space. Use the tool again if you need it.]";

/// Characters of the text in a conversation, without the data of pictures.
pub fn bytes(messages: &[Value]) -> usize {
    messages.iter().map(one).sum()
}

fn one(m: &Value) -> usize {
    let content = m.at("content");
    let parts: usize = content.items().iter().map(|p| if p.at("type").eq_str("text") { p.at("text").text().len() } else { 4000 }).sum();
    content.text().len() + parts + m.at("reasoning_content").text().len() + m.at("tool_calls").items().iter().map(|c| c.at("function").at("arguments").text().len() + 60).sum::<usize>() + 20
}

/// How long a conversation with a model may get.
pub struct Room {
    /// The safe spot, in tokens.
    pub most: f64,
    pub window: f64,
    /// Characters of the last request, and its tokens as the model has counted them.
    known: (f64, f64),
}

impl Room {
    /// `tokens`: what the chat knows from the last answer. `refused`: a length that was too much
    /// for a moment ago.
    pub fn of(model: &str, tokens: &Value, refused: Option<f64>) -> Self {
        let w = window::largest(model);
        let input = refused.map_or(w.input, |r| w.input.min(r * 0.8));
        let mut known = (0.0, 0.0);
        if tokens.at("model").eq_str(model) {
            let sent = tokens.at("bytes").as_f64().unwrap_or(0.0);
            // Some providers count wrong, or only what was new.
            let rate = (sent / tokens.at("prompt").as_f64().unwrap_or(0.0)).clamp(1.5, 6.0);
            if sent > 0.0 && rate.is_finite() {
                known = (sent, sent / rate);
            }
        }
        let window = if refused.is_some() { input } else { w.whole };
        Room { most: Window { input, ..w }.room(), window, known }
    }

    fn rate(&self) -> f64 {
        if self.known.1 > 0.0 { self.known.0 / self.known.1 } else { RATE }
    }

    /// About how many tokens a request of this length has. What has come since the last answer was
    /// not counted by anybody yet.
    pub fn tokens(&self, bytes: usize) -> f64 {
        let new = bytes as f64 - self.known.0;
        if self.known.1 > 0.0 && new > 0.0 { self.known.1 + new / self.rate().min(RATE) } else { bytes as f64 / self.rate() }
    }

    /// The other way round.
    pub fn bytes(&self, tokens: f64) -> usize {
        let new = tokens - self.known.1;
        (if self.known.1 > 0.0 && new > 0.0 { self.known.0 + new * self.rate().min(RATE) } else { tokens * self.rate() }) as usize
    }

    /// How long a conversation may still be after room was made.
    pub fn goal(&self) -> usize {
        self.bytes(self.most * GOAL)
    }

    /// The latest steps that a summary leaves as they are.
    pub fn recent(&self) -> usize {
        self.bytes((self.most * 0.25).min(100_000.0))
    }
}

/// Where the latest steps begin that have no more characters than `most`. Never with the result of
/// a tool, whose question would be gone.
pub fn recent(messages: &[Value], most: usize) -> usize {
    let (mut left, mut at) = (most, messages.len());
    for (i, m) in messages.iter().enumerate().rev() {
        let Some(rest) = left.checked_sub(one(m)) else { break };
        left = rest;
        if !m.at("role").eq_str("tool") {
            at = i;
        }
    }
    at
}

/// Removes results of tools, the oldest first, until the conversation has `goal` characters. The
/// latest steps stay.
pub fn forget(messages: &mut [Value], latest: usize, goal: usize) {
    let mut all = bytes(messages);
    for m in messages.iter_mut().take(latest).filter(|m| m.at("role").eq_str("tool")) {
        if all <= goal {
            return;
        }
        let had = m.at("content").text().len();
        if had > 400 {
            m.set("content", REMOVED);
            all -= had - REMOVED.len();
        }
    }
}

/// A conversation as it goes on after a summary: with what is still to be done and the latest steps
/// word for word.
pub fn after(summary: Value, messages: &[Value], latest: usize) -> Vec<Value> {
    let (old, new) = messages.split_at(latest);
    let mut out = vec![summary];
    if new.is_empty() {
        out.extend(last_request(messages));
    } else if !new.iter().any(|m| is_from_user(m) && m.at("content").is_string()) {
        out.extend(old.iter().rfind(|m| is_from_user(m)).cloned());
    }
    out.extend(new.iter().cloned());
    out
}

/// A conversation that is to be summarized has to fit as well.
pub fn fit(messages: &mut Vec<Value>, most: usize) {
    let mut all = bytes(messages);
    let mut gone = 0;
    while all > most && messages.len() - gone > 3 {
        all -= one(&messages[gone]);
        gone += 1;
    }
    messages.drain(..gone);
    complete(messages);
    let results = messages.iter().take_while(|m| m.at("role").eq_str("tool")).count();
    messages.drain(..results);
}

/// What stands before every conversation, in characters.
#[derive(Clone, Copy, Default)]
pub struct Before {
    pub instructions: usize,
    pub project: usize,
    pub tools: usize,
}

impl Before {
    pub fn all(&self) -> usize {
        self.instructions + self.project + self.tools
    }
}

/// What fills the context, for the user: tokens by kind, which add up to `context`.
pub fn parts(messages: &[Value], before: Before, context: f64) -> Value {
    let results = messages.iter().filter(|m| m.at("role").eq_str("tool")).map(one).sum::<usize>();
    let kinds = [("instructions", before.instructions), ("project", before.project), ("tools", before.tools), ("chat", bytes(messages) - results), ("results", results)];
    let all = kinds.iter().map(|k| k.1).sum::<usize>().max(1) as f64;
    kinds.into_iter().map(|(k, n)| (k.to_string(), Value::from((context * n as f64 / all).round()))).collect::<jsval::Obj>().into()
}

/// The conversation has become shorter without an answer that would say how long it is now.
pub fn recount(tokens: &mut Value, messages: &[Value]) {
    if !tokens.has("context") {
        return;
    }
    let sent = |k: &str| tokens.at(k).as_f64().filter(|n| *n > 0.0);
    let rate = sent("bytes").zip(sent("prompt")).map_or(RATE, |(b, p)| (b / p).clamp(1.5, 6.0));
    let of = |k: &str| (tokens.at("parts").at(k).as_f64().unwrap_or(0.0) * rate) as usize;
    let before = Before { instructions: of("instructions"), project: of("project"), tools: of("tools") };
    let context = ((before.all() + bytes(messages)) as f64 / rate).round();
    tokens.set("parts", parts(messages, before, context));
    tokens.set("context", context);
}

/// What a chat knows after an answer.
pub fn counted(old: &Value, model: &str, by: &str, room: &Room, messages: &[Value], before: Before, usage: &Value) -> Value {
    let of = |v: &Value, k: &str| v.at(k).as_f64().unwrap_or(0.0);
    let (sent, prompt, output) = (bytes(messages) + before.all(), of(usage, "prompt_tokens"), of(usage, "completion_tokens"));
    let context = if prompt > 0.0 { prompt + output } else { room.tokens(sent) }.round();
    json!({
        "in": of(old, "in") + prompt, "out": of(old, "out") + output,
        "context": context, "window": room.window, "room": room.most.round(),
        "model": model, "by": by, "bytes": sent, "prompt": prompt,
        "parts": parts(messages, before, context),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(n: usize, result: usize) -> [Value; 2] {
        let id = format!("c{n}");
        [
            json!({"role": "assistant", "content": null, "tool_calls": [{"id": id, "type": "function", "function": {"name": "read_file", "arguments": "{}"}}]}),
            json!({"role": "tool", "tool_call_id": id, "content": "x".repeat(result)}),
        ]
    }

    fn chat(steps: usize) -> Vec<Value> {
        let mut all = vec![json!({"role": "user", "content": "do it"})];
        all.extend((0..steps).flat_map(|n| step(n, 1000)));
        all
    }

    #[test]
    fn the_oldest_results_go_first_and_no_more_than_needed() {
        let mut messages = chat(10);
        let goal = bytes(&messages) - 1500;
        let end = messages.len();
        forget(&mut messages, end, goal);
        let gone: Vec<bool> = messages.iter().filter(|m| m.at("role").eq_str("tool")).map(|m| m.at("content").eq_str(REMOVED)).collect();
        assert_eq!(gone, [true, true, false, false, false, false, false, false, false, false]);
        // The latest steps stay, whatever the goal is.
        forget(&mut messages, 17, 0);
        assert_eq!(messages.iter().filter(|m| m.at("content").eq_str(REMOVED)).count(), 8);
    }

    #[test]
    fn a_summary_keeps_the_request_once_and_the_latest_steps() {
        let messages = chat(10);
        let at = recent(&messages, 2500);
        assert_eq!((at, messages[at].at("role").text()), (17, "assistant"));
        let kept = after(json!({"role": "user", "content": "[Summary of the conversation so far]\n…"}), &messages, at);
        assert_eq!(kept.len(), 2 + 4);
        assert_eq!(kept[1].at("content").text(), "do it");
        let kept = after(json!({"role": "user", "content": "[Summary of the conversation so far]\n…"}), &messages, 0);
        assert_eq!(kept.iter().filter(|m| m.at("content").eq_str("do it")).count(), 1);
        // A single result can be longer than all that may stay.
        let at = recent(&messages, 100);
        assert_eq!((at, after(Value::Null, &messages, at).len()), (messages.len(), 2));
    }

    #[test]
    fn the_count_of_the_model_wins_and_an_absurd_one_does_not() {
        let known = |bytes: f64, prompt: f64| Room::of("x/unknown", &json!({"model": "x/unknown", "bytes": bytes, "prompt": prompt}), None);
        assert_eq!(known(400_000.0, 100_000.0).tokens(400_000), 100_000.0);
        // What is new is reckoned with care.
        assert_eq!(known(400_000.0, 100_000.0).tokens(433_000), 110_000.0);
        assert_eq!(known(600_000.0, 3.0).tokens(600_000), 100_000.0);
        assert_eq!(known(150_000.0, 9e9).tokens(150_000), 100_000.0);
        assert_eq!(known(0.0, 0.0).tokens(330_000), 100_000.0);
        let room = known(400_000.0, 100_000.0);
        for n in [50_000.0, 100_000.0, 150_000.0] {
            assert!((room.tokens(room.bytes(n)) - n).abs() < 1.0);
        }
    }

    #[test]
    fn the_parts_add_up() {
        let before = Before { instructions: 4000, project: 2000, tools: 1000 };
        let parts = parts(&chat(3), before, 5000.0);
        let all: f64 = ["instructions", "project", "tools", "chat", "results"].iter().map(|k| parts.at(k).as_f64().unwrap()).sum();
        assert!((all - 5000.0).abs() <= 3.0, "{parts}");
    }
}
