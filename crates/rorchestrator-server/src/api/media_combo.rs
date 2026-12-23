//! Combos on the image and speech routes: `handleComboChat` of
//! `open-sse/services/combo.js`, called without nested combos, sessions or a
//! router model.

use crate::chat::capacity::Ranker;
use crate::chat::fallback::{check_error, format_retry_after};
use crate::chat::reply::{Reply, unavailable};
use crate::chat::resolve::{self, provider_id};
use crate::chat::run::{Finding, buffered, peek, plain_error};
use crate::chat::{combo, log};
use jsval::{Js, Value, js_string, or};
use rorchestrator_db::{Result, settings};
use std::time::Duration;

/// The members of a combo in the order to try them, and what went wrong so far.
pub struct Combo {
    pub models: Vec<String>,
    last_error: String,
    last_status: Option<u16>,
    retry_after: Option<String>,
    rejected: Option<Reply>,
}

impl Combo {
    pub fn new(body: &Value, name: &str, members: &Value, old_app: impl Fn(&str) -> bool) -> Result<Option<Self>> {
        let mut models: Vec<String> = members.items().iter().filter_map(|m| m.non_empty()).map(str::to_string).collect();
        for m in &models {
            if resolve::model_info(m)?.provider.is_some_and(|p| old_app(&p)) {
                return Ok(None);
            }
        }
        let settings = settings::get_settings()?;
        let own = settings.at("comboStrategies").at(name).at("fallbackStrategy");
        if or(own, settings.at("comboStrategy")).eq_str("round-robin") {
            models = combo::rotate(&models, name, settings.at("comboStickyRoundRobinLimit"));
        }
        let required = combo::required_capabilities(body);
        if !required.is_empty() {
            let mut ranker = Ranker::new(&required, None, None);
            let (yes, no): (Vec<String>, Vec<String>) = models.into_iter().partition(|m| ranker.supports(m));
            models = [yes, no].concat();
        }
        Ok(Some(Combo { models, last_error: String::new(), last_status: None, retry_after: None, rejected: None }))
    }

    /// The answer of member `i`, or `None` when the next one should be tried.
    pub async fn judge(&mut self, i: usize, reply: Reply) -> Option<Reply> {
        let is_last = i + 1 == self.models.len();
        let model = self.models.get(i)?;
        if reply.ok() {
            let peeked = peek(reply).await;
            let (status, reason) = match &peeked.finding {
                Finding::NotAStream if !is_last && peeked.reply.json_body().is_some_and(|b| combo::is_zero_content(&b)) => {
                    (Some(200), "Zero usable content".to_string())
                }
                Finding::Empty(finish) if !is_last && !rorchestrator_stream::is_no_retry_finish(finish.as_deref()) => {
                    let finish = finish.as_deref().unwrap_or("no-content");
                    (self.last_status.or(Some(502)), format!("empty generation ({finish})"))
                }
                _ => {
                    log::info("COMBO", &format!("Model {model} succeeded"));
                    return Some(peeked.reply);
                }
            };
            log::warn("COMBO", &format!("Model {model}: {reason}, trying next"));
            (self.last_status, self.last_error) = (status, reason);
            return None;
        }

        let status = reply.status;
        let reply = buffered(reply).await;
        let answer = reply.json_body().unwrap_or_default();
        let message = or(or(answer.at("error").at("message"), answer.at("error")), answer.at("message"));
        let message = if message.truthy() { js_string(message) } else { String::new() };
        if let Some(at) = answer.at("retryAfter").non_empty() {
            let time = |s: &str| jsval::date::parse(s).unwrap_or(i64::MAX);
            if self.retry_after.as_deref().is_none_or(|r| time(at) < time(r)) {
                self.retry_after = Some(at.to_string());
            }
        }
        log::warn("COMBO", &format!("Model {model} failed ({status}), trying next"));
        let verdict = check_error(status, &message, 0, model.split_once('/').map(|(p, _)| provider_id(p)));
        self.last_error = if message.is_empty() { status.to_string() } else { message };
        self.last_status = self.last_status.or(Some(status));
        if verdict.request_scoped {
            self.rejected.get_or_insert(reply);
        } else if (1..=5000).contains(&verdict.cooldown_ms) && matches!(status, 502..=504) {
            // A briefly overloaded provider gets a moment before the next member.
            tokio::time::sleep(Duration::from_millis(verdict.cooldown_ms as u64)).await;
        }
        None
    }

    /// The answer when every member failed.
    pub fn failed(self) -> Reply {
        if let Some(r) = self.rejected {
            return r;
        }
        let disabled = self.last_error.to_lowercase().contains("no credentials");
        let status = if disabled { 503 } else { self.last_status.unwrap_or(503) };
        let message = if self.last_error.is_empty() { "All combo models unavailable" } else { &self.last_error };
        log::warn("COMBO", &format!("All models failed | {message}"));
        match self.retry_after {
            Some(at) => unavailable(status, message, &at, &format_retry_after(&at), Vec::new()),
            None => plain_error(status, message),
        }
    }
}
