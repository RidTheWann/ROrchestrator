//! Keeps the first user turn of a conversation byte for byte the same, so that
//! Kiro's prompt cache keeps working although the prompt has a clock in it
//! (`utils/kiroSessionReplay.js`).

use indexmap::IndexMap;
use jsval::{Js, JsMut, Value, env::now_ms, json};
use rorchestrator_providers::runtime::memory::{SESSION_CLEANUP_INTERVAL_MS, SESSION_TTL_MS};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

const MAX_SESSIONS: usize = 5000;
const USER: &str = "userInputMessage";

struct Entry {
    turn: Value,
    model: String,
    system: String,
    last_used: i64,
}

#[derive(Default)]
struct Store {
    entries: IndexMap<String, Entry>,
    last_cleanup: i64,
}

static STARTS: LazyLock<Mutex<Store>> = LazyLock::new(Default::default);

fn starts() -> MutexGuard<'static, Store> {
    let mut store = STARTS.lock().unwrap_or_else(PoisonError::into_inner);
    let now = now_ms();
    if now - store.last_cleanup > SESSION_CLEANUP_INTERVAL_MS {
        store.last_cleanup = now;
        store.entries.retain(|_, e| now - e.last_used <= SESSION_TTL_MS);
    }
    store
}

pub struct Turn<'a> {
    /// Empty for a conversation without an id, which is not remembered.
    pub conversation: &'a str,
    pub connection: &'a str,
    pub model: &'a str,
    /// Tells whether the remembered turn still has the right prompt.
    pub system: &'a str,
    /// Goes before the first user turn.
    pub prefix: &'a str,
    /// Goes before the current one.
    pub current_prefix: &'a str,
    pub history: Vec<Value>,
    pub current: Value,
}

/// The first turn of a new conversation.
pub struct Start {
    key: String,
    entry: Entry,
}

impl Start {
    /// To be called once Kiro has accepted the request: one that is repeated
    /// after an error must not find itself in the history.
    pub fn remember(self) {
        let mut store = starts();
        if store.entries.len() >= MAX_SESSIONS {
            store.entries.shift_remove_index(0);
        }
        store.entries.insert(self.key, self.entry);
    }
}

pub struct Replayed {
    pub history: Vec<Value>,
    pub current: Value,
    pub replayed: bool,
    pub start: Option<Start>,
}

fn with_model(turn: &mut Value, model: &str) {
    if turn.at(USER).truthy() && !turn.at(USER).at("modelId").truthy() && !model.is_empty() {
        turn.slot(USER).set("modelId", model);
    }
}

fn prefixed(turn: &Value, prefix: &str, model: &str) -> Value {
    let mut out = if turn.truthy() { turn.clone() } else { json!({}) };
    if !out.at(USER).truthy() {
        out.set(USER, json!({"content": ""}));
    }
    with_model(&mut out, model);
    if !prefix.is_empty() {
        let content = out.at(USER).at("content").text();
        let content = if content.is_empty() { prefix.to_string() } else { format!("{prefix}\n\n{content}") };
        out.slot(USER).set("content", content);
    }
    out
}

/// `applyKiroSessionReplay({...})`
pub fn apply(turn: Turn) -> Replayed {
    let Turn { conversation, connection, model, system, prefix, current_prefix, mut history, current } = turn;
    let key = format!("{connection}:{conversation}");
    let first = history.iter().position(|t| t.at(USER).truthy());
    let answers_tools = |t: &Value| !t.at(USER).at("userInputMessageContext").at("toolResults").items().is_empty();
    let replaceable = first == Some(0) && !answers_tools(&history[0]);

    let known = (!conversation.is_empty())
        .then(|| {
            let mut store = starts();
            let entry = store.entries.get_mut(&key).filter(|e| e.model == model && e.system == system)?;
            entry.last_used = now_ms();
            Some(entry.turn.clone())
        })
        .flatten();
    if let Some(mut start) = known {
        with_model(&mut start, model);
        if replaceable {
            history[0] = start;
        } else {
            history.insert(0, start);
            if history.len() == 1 {
                history.push(json!({"assistantResponseMessage": {"content": "..."}}));
            }
        }
        history.iter_mut().for_each(|t| with_model(t, model));
        return Replayed { history, current: prefixed(&current, current_prefix, model), replayed: true, start: None };
    }

    let (start, current) = match first {
        Some(_) if replaceable => {
            let start = prefixed(&history[0], prefix, model);
            history[0] = start.clone();
            (start, prefixed(&current, current_prefix, model))
        }
        Some(_) => {
            let start = prefixed(&json!({USER: {"content": "", "modelId": model}}), prefix, model);
            history.insert(0, start.clone());
            (start, prefixed(&current, current_prefix, model))
        }
        None => {
            let start = prefixed(&current, prefix, model);
            (start.clone(), start)
        }
    };
    history.iter_mut().for_each(|t| with_model(t, model));
    let entry = Entry { turn: start, model: model.into(), system: system.into(), last_used: now_ms() };
    let start = (!conversation.is_empty()).then_some(Start { key, entry });
    Replayed { history, current, replayed: false, start }
}
