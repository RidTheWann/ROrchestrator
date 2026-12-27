//! Runs combos: tries members in order, or fans out to a fusion panel
//! (`handleComboChat` and `handleFusionChat` in `open-sse/services/combo.js`).

use super::capacity::{self, Ranker};
use super::fallback::{check_error, format_retry_after};
use super::handler::{Ctx, single};
use super::reply::{Payload, Reply, unavailable};
use super::resolve::provider_id;
use super::smart::{self, Choice};
use super::{combo, leftover, log, orchestrate, window};
use bytes::Bytes;
use futures_util::{FutureExt, StreamExt, future::BoxFuture, stream};
use jsval::{Js, Obj, Value, js_string, json};
use rorchestrator_providers::runtime::EMPTY_PEEK_DEADLINE_MS;
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep, timeout, timeout_at};

/// What Agent Chat says along with a request of its own. It never leaves the program, so no HTTP
/// client can send it.
#[derive(Clone, Default)]
pub struct Inside {
    pub seat: Seat,
    /// The model that was asked last.
    pub asked: Arc<Mutex<String>>,
}

/// Who answers for an orchestrator combo.
#[derive(Clone, Default, PartialEq)]
pub enum Seat {
    /// The lead, after a plan and the work of the others.
    #[default]
    Team,
    /// The lead at once: it hands out work by itself.
    Lead,
    /// This member, and the others if it fails.
    Worker(String),
}

/// Where a request is inside nested combos.
#[derive(Clone, Default)]
pub struct Branch {
    /// A planner or panel is at work on this path: another planner does not
    /// start inside it.
    pub parallel: bool,
    /// Combos being expanded, so none is entered twice.
    pub path: BTreeSet<String>,
    /// Members by combo name, read once per request.
    pub lookup: Option<Arc<Obj>>,
    /// About how many tokens the request has.
    pub need: Option<f64>,
}

/// One member to try.
pub struct Attempt {
    model: String,
    branch: Branch,
    /// Added by the capacity adapter: history is trimmed to its window.
    trim: bool,
    /// Fusion seats that cannot read the request, run as a combo of their own.
    seats: Option<Vec<String>>,
    /// Combo and session to forget when this member fails.
    sticky: Option<(String, String)>,
    /// A nested combo that hands its last resorts back to this one.
    nested: bool,
    last_resort: bool,
}

/// Attempts a nested combo leaves to its parent; `None` at the top level.
pub type Later<'a> = Option<&'a mut Vec<Attempt>>;

fn names(v: &Value) -> Vec<String> {
    v.items().iter().filter_map(|m| m.non_empty()).map(str::to_string).collect()
}

/// `handleChatCombo(body, name, members, context)`
pub fn combo<'a>(ctx: &'a Arc<Ctx>, body: Value, name: &'a str, members: &Value, branch: Branch, later: Later<'a>) -> BoxFuture<'a, Reply> {
    let members = members.as_array().map(|_| names(members));
    async move {
        let Some(mut members) = members else {
            return super::reply::error(400, "Invalid combo members", Vec::new());
        };
        let mut branch = branch;
        branch.path.insert(name.to_string());
        members.retain(|m| !branch.path.contains(m));
        if members.is_empty() {
            return super::reply::error(400, "No reachable combo members", Vec::new());
        }
        members = leftover::within_reach(members);
        // Reckoned once for all combos inside of this one.
        let need = *branch.need.get_or_insert_with(|| window::tokens(&body));
        let own = ctx.settings.at("comboStrategies").at(name);
        let strategy = jsval::or(own.at("fallbackStrategy"), ctx.settings.at("comboStrategy")).text();
        let required = combo::required_capabilities(&body);
        if branch.lookup.is_none() && !required.is_empty() && members.iter().any(|m| !m.contains('/')) {
            let all = rorchestrator_db::combos::get_combos().unwrap_or_default();
            branch.lookup = Some(Arc::new(
                all.iter().map(|c| (c.at("name").text().to_string(), c.at("models").clone())).collect(),
            ));
        }
        let nested = branch.parallel;
        branch.parallel |= matches!(strategy, "orchestrator" | "fusion");
        // A nested combo keeps its strategy. `path` ends the nesting.
        if strategy == "fusion" {
            let members = window::fitting_first(members, need);
            return fusion_combo(ctx, body, name, members, own, &required, branch, later).await;
        }
        let orchestrated = strategy == "orchestrator";
        let mut alone = false;
        if orchestrated {
            // Only the combo that was asked for has seats to choose from.
            let seat = ctx.inside.as_ref().map(|i| &i.seat).filter(|_| branch.path.len() == 1);
            let own_lead = Some(jsval::trim(own.at("leadModel").text())).filter(|l| !l.is_empty());
            let lead = match seat {
                Some(Seat::Worker(w)) if members.contains(w) => {
                    // Whoever takes over from this member is not the lead, who waits for the result.
                    let lead = own_lead.map(str::to_string).or_else(|| members.first().cloned());
                    members.retain(|m| m == w || Some(m) != lead.as_ref());
                    let at = members.iter().position(|m| m == w).unwrap_or(0);
                    members.rotate_left(at);
                    Some(w.as_str())
                }
                _ => own_lead,
            };
            alone = matches!(seat, Some(Seat::Lead | Seat::Worker(_)));
            let lead = lead.filter(|l| !branch.path.contains(*l));
            let mut ordered = window::fitting_first(orchestrate::lead_first(members.clone(), lead), need);
            if let Some(access) = &ctx.access {
                access.filter_added(&mut ordered, &members);
            }
            members = ordered;
        }
        let mut models = {
            let mut ranker = Ranker::new(&required, branch.lookup.as_deref(), Some(&branch.path));
            capacity::augment(&members, &required, &ctx.settings, &mut ranker)
        };
        if let Some(access) = &ctx.access {
            access.filter_added(&mut models, &members);
        }
        models.retain(|m| members.contains(m) || !leftover::out_of_reach(m));
        let sticky_limit = ctx.settings.at("comboStickyRoundRobinLimit");
        log::info("CHAT", &format!("Combo \"{name}\" with {} models (strategy: {strategy})", models.len()));
        let mut body = body;
        if orchestrated && !nested && !alone {
            // Only members that can read the request plan and work on it.
            let mut able = models.clone();
            if !required.is_empty() {
                let mut ranker = Ranker::new(&required, branch.lookup.as_deref(), Some(&branch.path));
                able.retain(|m| ranker.supports(m));
            }
            body = orchestrate::with_results(ctx, body, &able, &branch).await;
        }
        let mut sticky = None;
        let models = match strategy {
            "smart" => smart_order(ctx, &body, name, models, own, &mut sticky).await,
            "round-robin" => combo::rotate(&models, name, sticky_limit),
            _ => models,
        };
        let models = window::fitting_first(models, need);
        sequence(ctx, body, models, &members, &required, branch, sticky.map(|m| (name.to_string(), m)), later).await
    }
    .boxed()
}

/// A single model the capacity adapter added fallbacks to.
pub async fn with_adapters(ctx: &Arc<Ctx>, body: Value, model: &str, models: Vec<String>, required: &[&'static str]) -> Reply {
    let models = match capacity::active_strategy(required, &ctx.settings) {
        "round-robin" => combo::rotate(&models, model, &json!(1)),
        _ => models,
    };
    sequence(ctx, body, models, &[model.to_string()], required, Branch::default(), None, None).await
}

/// `strategy: "smart"`: the router's choice first, keeping a session on its model.
async fn smart_order(ctx: &Arc<Ctx>, body: &Value, name: &str, models: Vec<String>, own: &Value, sticky: &mut Option<String>) -> Vec<String> {
    let policy = own.at("smartPolicy").non_empty().unwrap_or("smart").to_lowercase();
    let per_turn = policy == "per-turn" || own.at("sessionSticky") == &Value::Bool(false);
    let custom = own.at("confidenceThreshold").as_f64().unwrap_or(0.8);
    let threshold = match policy.as_str() {
        "smart-switch-70" => 0.7,
        "smart-switch-90" => 0.9,
        "strict" | "per-turn" => 0.8,
        p if (p == "custom" || p == "smart" || p.starts_with("smart-switch")) && custom > 0.0 => custom,
        _ => 0.8,
    };
    let session = ctx.session_id.as_deref().filter(|_| !per_turn);
    let current = session.and_then(|s| smart::sticky_model(name, s, &models));
    let keep = |m: &str| -> Vec<String> {
        std::iter::once(m.to_string()).chain(models.iter().filter(|x| *x != m).cloned()).collect()
    };
    if let Some(m) = current.as_deref().filter(|_| policy == "strict") {
        *sticky = current.clone();
        return keep(m);
    }
    let choice: Option<Choice> = route(ctx, body, &models, own.at("routerModel")).await;
    let choice = choice.filter(|c| models.contains(&c.model));
    let accepted = match (&choice, &current) {
        (Some(c), Some(m)) => c.model != *m && c.confidence.is_some_and(|x| x >= threshold),
        (Some(c), None) => c.confidence.is_none_or(|x| x >= threshold),
        (None, _) => false,
    };
    if let Some(c) = choice.filter(|_| accepted) {
        log::info("COMBO", &format!("smart-router selected {}", c.model));
        if let Some(s) = session {
            smart::set_sticky_model(name, s, &c.model);
            *sticky = Some(c.model.clone());
        }
        return smart::order_by_choice(&models, &c);
    }
    *sticky = current.clone();
    match current {
        Some(m) => keep(&m),
        None => models,
    }
}

/// `resolveSmartChoice`: asks the routing model, `None` on any failure.
async fn route(ctx: &Arc<Ctx>, body: &Value, models: &[String], router: &Value) -> Option<Choice> {
    let state = smart::prompt_state(body);
    if models.len() <= 1 || state.is_empty() {
        return None;
    }
    let question = json!({
        "model": smart::router_model(router),
        "state": state,
        "questions": {"route": {
            "type": "choice",
            "instructions": "Which of these configured models is the most appropriate for this request?",
            "criteria": smart::choice_criteria(models),
        }},
    });
    let ask = crate::api::systemone::decide(ctx, &question);
    let reply = timeout(Duration::from_millis(smart::ROUTER_TIMEOUT_MS), ask).await.ok()??;
    if !reply.ok() {
        log::warn("COMBO", &format!("smart-router: evaluation failed ({})", reply.status));
        return None;
    }
    smart::parse_route(&buffered(reply).await.json_body()?)
}

/// Reads a streamed body to its end.
pub async fn buffered(mut reply: Reply) -> Reply {
    if let Payload::Stream(mut s) = reply.body {
        let mut all = Vec::new();
        while let Some(Ok(b)) = s.next().await {
            all.extend_from_slice(&b);
        }
        reply.body = Payload::Full(all.into());
    }
    reply
}

/// `handleComboChat`: tries members in order until one answers.
#[allow(clippy::too_many_arguments)]
async fn sequence(
    ctx: &Arc<Ctx>, body: Value, models: Vec<String>, members: &[String], required: &[&'static str],
    branch: Branch, sticky: Option<(String, String)>, mut later: Later<'_>,
) -> Reply {
    let has_parent = later.is_some();
    let mut capable = models.len();
    let mut models = models;
    if !required.is_empty() {
        // Members that can read the request go first; order is otherwise kept.
        let mut ranker = Ranker::new(required, branch.lookup.as_deref(), Some(&branch.path));
        let (yes, no): (Vec<String>, Vec<String>) = models.into_iter().partition(|m| ranker.supports(m));
        capable = yes.len();
        models = [yes, no].concat();
    }
    // Nested combos hand back members that cannot read the request, so capable
    // siblings are tried before them.
    let nest = !required.is_empty() && branch.lookup.is_some() && (has_parent || capable >= 2);
    let mut attempts: Vec<Attempt> = models
        .into_iter()
        .enumerate()
        .map(|(i, model)| Attempt {
            nested: nest && i < capable && branch.lookup.as_ref().is_some_and(|l| l.contains_key(&model)),
            last_resort: nest && has_parent && i >= capable,
            trim: !members.contains(&model),
            seats: None,
            sticky: sticky.as_ref().filter(|(_, m)| *m == model).and_then(|(c, _)| Some((c.clone(), ctx.session_id.clone()?))),
            branch: branch.clone(),
            model,
        })
        .collect();
    let mut insert_at = capable;

    let mut last_error = String::new();
    let mut last_status = None;
    let mut retry_after: Option<String> = None;
    let mut rejected: Option<Reply> = None;
    let mut i = 0;
    while i < attempts.len() {
        if let Some(parent) = later.as_deref_mut().filter(|_| attempts[i].last_resort) {
            parent.extend(attempts.drain(i..));
            break;
        }
        let a = &attempts[i];
        let model = a.model.clone();
        let failed = a.sticky.clone();
        let fail = || {
            if let Some((c, s)) = &failed {
                smart::clear_sticky(Some(c), Some(s));
            }
        };
        log::info("COMBO", &format!("Trying model {}/{}: {model}", i + 1, attempts.len()));
        let mut handed_back = Vec::new();
        let collect = a.nested.then_some(&mut handed_back);
        if let Some(inside) = &ctx.inside {
            *inside.asked.lock().unwrap_or_else(|e| e.into_inner()) = model.clone();
        }
        let reply = attempt(ctx, &body, a, collect).await;
        let n = handed_back.len();
        attempts.splice(insert_at..insert_at, handed_back);
        insert_at += n;
        i += 1;
        let is_last = i == attempts.len();

        if reply.ok() {
            // A 200 can still be an aborted generation without any content.
            let peeked = peek(reply).await;
            let empty = match &peeked.finding {
                Finding::Content => None,
                Finding::NotAStream => (!is_last && peeked.reply.json_body().is_some_and(|b| combo::is_zero_content(&b)))
                    .then(|| "Zero usable content".to_string()),
                Finding::Empty(finish) => (!is_last && !rorchestrator_stream::is_no_retry_finish(finish.as_deref()))
                    .then(|| format!("empty generation ({})", finish.as_deref().unwrap_or("no-content"))),
            };
            let Some(reason) = empty else {
                log::info("COMBO", &format!("Model {model} succeeded"));
                return peeked.reply;
            };
            log::warn("COMBO", &format!("Model {model}: {reason}, trying next"));
            fail();
            if matches!(peeked.finding, Finding::NotAStream) {
                last_status = Some(if has_parent { 502 } else { 200 });
            } else {
                last_status = last_status.or(Some(502));
            }
            last_error = reason;
            continue;
        }

        fail();
        let status = reply.status;
        let reply = buffered(reply).await;
        let mut error = String::new();
        if let Some(b) = reply.json_body() {
            let found = [b.at("error").at("message"), b.at("error"), b.at("message")];
            if let Some(e) = found.into_iter().find(|e| e.truthy()) {
                error = if e.is_object() || e.is_array() { jsval::stringify(e) } else { js_string(e) };
            }
            if let Some(at) = b.at("retryAfter").non_empty() {
                let time = |s: &str| jsval::date::parse(s).unwrap_or(i64::MAX);
                if retry_after.as_deref().is_none_or(|r| time(at) < time(r)) {
                    retry_after = Some(at.to_string());
                }
            }
        }
        let provider = model.split_once('/').map(|(p, _)| provider_id(p));
        let verdict = check_error(status, &error, 0, provider);
        last_error = if error.is_empty() { status.to_string() } else { error };
        last_status = last_status.or(Some(status));
        if verdict.request_scoped {
            log::warn("COMBO", &format!("Model {model} rejected the request ({status}), trying next"));
            if let Some(need) = branch.need.filter(|n| *n > 4_000.0 && window::is_overflow(&last_error)) {
                window::learn(&model, need);
            }
            rejected.get_or_insert(reply);
            continue;
        }
        // A briefly overloaded provider gets a moment before the next member.
        if (1..=5000).contains(&verdict.cooldown_ms) && matches!(status, 502..=504) {
            sleep(Duration::from_millis(verdict.cooldown_ms as u64)).await;
        }
        log::warn("COMBO", &format!("Model {model} failed ({status}), trying next"));
    }

    if let Some(r) = rejected {
        return r;
    }
    let status = if last_error.to_lowercase().contains("no credentials") { 503 } else { last_status.unwrap_or(503) };
    let message = if last_error.is_empty() { "All combo models unavailable" } else { &last_error };
    if let Some(at) = retry_after {
        return unavailable(status, message, &at, &format_retry_after(&at), Vec::new());
    }
    log::warn("COMBO", &format!("All models failed | {message}"));
    plain_error(status, message)
}

pub fn plain_error(status: u16, message: &str) -> Reply {
    let mut reply = Reply::json(status, &json!({"error": {"message": message}}));
    reply.headers.truncate(1);
    reply
}

async fn attempt(ctx: &Arc<Ctx>, body: &Value, a: &Attempt, later: Later<'_>) -> Reply {
    let mut body = body.clone();
    if let Some(seats) = &a.seats {
        return combo(ctx, body, &a.model, &json!(seats), a.branch.clone(), None).await;
    }
    if a.trim {
        capacity::strip_for_model(&mut body, &a.model);
    }
    single(ctx, body, &a.model, a.branch.clone(), None, later).await
}

pub enum Finding {
    NotAStream,
    Content,
    Empty(Option<String>),
}

pub struct Peeked {
    pub reply: Reply,
    pub finding: Finding,
}

/// `peekComboResponse`: holds a stream until its first content, its end, or a
/// deadline, then hands every byte on.
pub async fn peek(mut reply: Reply) -> Peeked {
    if !reply.header("content-type").to_lowercase().contains("text/event-stream") {
        let reply = if reply.header("content-type").contains("application/json") { buffered(reply).await } else { reply };
        return Peeked { reply, finding: Finding::NotAStream };
    }
    let mut upstream = match reply.body {
        Payload::Stream(s) => s,
        Payload::Full(b) => stream::iter([Ok(b)]).boxed(),
    };
    let deadline = Instant::now() + Duration::from_millis(*EMPTY_PEEK_DEADLINE_MS);
    let mut scan = rorchestrator_stream::Peek::default();
    let mut head: Vec<Result<Bytes, std::io::Error>> = Vec::new();
    let mut ended = false;
    let content = loop {
        match timeout_at(deadline, upstream.next()).await {
            // Too slow to judge: never hold a stream that may be fine.
            Err(_) => break true,
            Ok(None) => {
                ended = true;
                break scan.end();
            }
            Ok(Some(chunk)) => {
                let seen = chunk.as_ref().is_ok_and(|b| scan.push(b));
                let broken = chunk.is_err();
                head.push(chunk);
                if seen || broken {
                    break seen;
                }
            }
        }
    };
    let head = stream::iter(head);
    reply.body = Payload::Stream(if ended { head.boxed() } else { head.chain(upstream).boxed() });
    Peeked { reply, finding: if content { Finding::Content } else { Finding::Empty(scan.finish_reason) } }
}

/// The fusion branch of `handleChatCombo`.
#[allow(clippy::too_many_arguments)]
async fn fusion_combo(
    ctx: &Arc<Ctx>, body: Value, name: &str, members: Vec<String>, own: &Value, required: &[&'static str],
    branch: Branch, later: Later<'_>,
) -> Reply {
    let (panel, remaining): (Vec<String>, Vec<String>) = if later.is_some() && !required.is_empty() {
        let mut ranker = Ranker::new(required, branch.lookup.as_deref(), Some(&branch.path));
        members.into_iter().partition(|m| ranker.supports(m))
    } else {
        (members, Vec::new())
    };
    log::info("CHAT", &format!("Combo \"{name}\" with {} models (strategy: fusion)", panel.len()));
    // Kept per seat, so parallel replies cannot reorder the parent's queue.
    let mut deferred: Vec<Vec<Attempt>> = panel.iter().map(|_| Vec::new()).collect();
    let reply = fusion(ctx, body, &panel, own, &branch, later.is_some(), &mut deferred).await;
    if let Some(parent) = later {
        parent.extend(deferred.into_iter().flatten());
        if !remaining.is_empty() {
            let mut outer = branch;
            outer.path.remove(name);
            parent.push(Attempt {
                model: name.to_string(),
                branch: outer,
                trim: false,
                seats: Some(remaining),
                sticky: None,
                nested: false,
                last_resort: true,
            });
        }
    }
    reply
}

/// `handleFusionChat`: asks the panel in parallel, then a judge writes one answer.
async fn fusion(
    ctx: &Arc<Ctx>, body: Value, panel: &[String], own: &Value, branch: &Branch, defer: bool,
    deferred: &mut [Vec<Attempt>],
) -> Reply {
    if panel.is_empty() {
        return plain_error(400, "Fusion combo has no models");
    }
    let judge = Some(jsval::trim(own.at("judgeModel").text())).filter(|j| !j.is_empty() && !leftover::out_of_reach(j));
    let judge = judge.unwrap_or(&panel[0]);
    let (mut final_body, mut final_model) = (body, panel[0].as_str());
    if panel.len() > 1 {
        let tuning = |key: &str, default: f64| own.at("fusionTuning").at(key).as_f64().unwrap_or(default);
        let quorum = (tuning("minPanel", 2.0).max(2.0) as usize).min(panel.len());
        let grace = Duration::from_millis(tuning("stragglerGraceMs", 8_000.0) as u64);
        let limit = Duration::from_millis(tuning("panelHardTimeoutMs", 90_000.0) as u64);
        let question = Arc::new(combo::panel_body(&final_body));
        let (tx, mut rx) = mpsc::unbounded_channel();
        for (seat, model) in panel.iter().cloned().enumerate() {
            let (ctx, question, branch, tx) = (ctx.clone(), question.clone(), branch.clone(), tx.clone());
            // Stragglers keep running, so their usage is still recorded.
            tokio::spawn(async move {
                let mut handed_back = Vec::new();
                let reply = single(&ctx, (*question).clone(), &model, branch, None, defer.then_some(&mut handed_back)).await;
                let _ = tx.send((seat, buffered(reply).await, handed_back));
            });
        }
        drop(tx);
        let mut replies: Vec<Option<Reply>> = panel.iter().map(|_| None).collect();
        let mut deadline = Instant::now() + limit;
        let mut good = 0;
        while let Ok(Some((seat, reply, handed_back))) = timeout_at(deadline, rx.recv()).await {
            deferred[seat] = handed_back;
            good += usize::from(reply.ok());
            if reply.ok() && good == quorum {
                deadline = deadline.min(Instant::now() + grace);
            }
            replies[seat] = Some(reply);
        }
        let answers: Vec<(&str, String)> = replies
            .iter()
            .zip(panel)
            .filter_map(|(r, m)| {
                let text = combo::panel_text(&r.as_ref().filter(|r| r.ok())?.json_body()?);
                (!text.is_empty()).then_some((m.as_str(), text))
            })
            .collect();
        log::info("FUSION", &format!("{}/{} panel answers", answers.len(), panel.len()));
        match answers.as_slice() {
            [] => return plain_error(503, "All fusion panel models failed"),
            [(model, _)] => final_model = model,
            _ => {
                let texts: Vec<String> = answers.into_iter().map(|(_, t)| t).collect();
                // The judge prompt is synthetic. Strip unsupported media
                // before adding it so the user's current turn is still
                // identified as current, like the original panel request.
                if let Ok(info) = super::resolve::model_info(judge)
                    && let Some(provider) = info.provider.as_deref()
                    && !super::client::is_native_passthrough(super::client::detect_tool(&ctx.headers, &final_body), provider)
                {
                    let source = rorchestrator_providers::formats::detect_by_endpoint(&ctx.endpoint, &final_body)
                        .unwrap_or_else(|| rorchestrator_providers::provider::detect_format(&final_body));
                    let caps = rorchestrator_providers::capabilities::capabilities_for(Some(provider), &info.model);
                    // Claude content blocks are copied by the reference panel.
                    // Its judge applies modality filtering after appending the prompt.
                    if matches!(source, rorchestrator_providers::formats::OPENAI | rorchestrator_providers::formats::OPENAI_RESPONSES | rorchestrator_providers::formats::OPENAI_RESPONSE) {
                        rorchestrator_translator::concerns::modality::strip_unsupported_modalities(&mut final_body, source, &caps);
                    }
                }
                final_body = combo::judge_body(&final_body, &texts);
                final_model = judge;
            }
        }
    }
    let mut handed_back = Vec::new();
    let seat = panel.iter().position(|m| m == final_model).filter(|_| defer);
    let reply = single(ctx, final_body, final_model, branch.clone(), None, seat.map(|_| &mut handed_back)).await;
    if let Some(seat) = seat.filter(|_| !handed_back.is_empty()) {
        deferred[seat] = handed_back;
    }
    reply
}
