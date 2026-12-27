//! The `orchestrator` combo strategy, which the JS app does not have: a lead
//! model splits the request into subtasks, the other models work on them in
//! parallel, and the lead writes the answer from their results.

use super::handler::{Ctx, single};
use super::run::{Branch, buffered};
use super::{combo, log, window};
use futures_util::FutureExt;
use futures_util::future::{BoxFuture, Shared, join_all};
use jsval::{Js, JsMut, Value, json};
use rorchestrator_providers::capabilities::capabilities_for;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::{Instant, timeout, timeout_at};

/// The lead chooses how many calls a request costs, up to this many.
pub const MAX_TASKS: usize = 8;
/// Characters of a result.
pub const MAX_RESULT: usize = 24_000;
const PLAN_LIMIT: Duration = Duration::from_secs(60);
const WORK_LIMIT: Duration = Duration::from_secs(180);
/// For all subtasks together: the client hears nothing until then.
const TEAM_LIMIT: Duration = Duration::from_secs(300);

// Bound the extra context passed to each worker and the final lead.
pub fn excerpt(text: &str, bytes: usize) -> String {
    if text.len() <= bytes {
        return text.to_owned();
    }
    format!("{}\n[truncated]", &text[..text.floor_char_boundary(bytes)])
}

struct Task {
    worker: usize,
    text: String,
    /// Earlier subtasks whose results it needs.
    after: Vec<usize>,
}

/// The number of a member in a plan, which counts from 1. Whoever does not exist is replaced.
pub fn worker(task: &Value, i: usize, workers: usize) -> usize {
    task.at("worker").as_u64().map(|w| w as usize).filter(|w| (1..=workers).contains(w)).map_or(i % workers, |w| w - 1)
}

/// The parts before part `i` that it builds on. Only earlier ones, so that nobody waits for ever.
pub fn after(task: &Value, i: usize) -> Vec<usize> {
    let mut all: Vec<usize> = task.at("after").items().iter().filter_map(Value::as_u64).map(|n| n as usize).filter(|n| (1..=i).contains(n)).map(|n| n - 1).collect();
    all.sort_unstable();
    all.dedup();
    all
}

/// Works on all parts at the same time, but on one that builds on others only when those have
/// ended. `work` gets the number of the part and the results that it needs.
pub async fn together<T, F, W>(after: &[Vec<usize>], work: W) -> Vec<T>
where
    T: Clone + Send + Sync,
    F: Future<Output = T> + Send,
    W: Fn(usize, Vec<(usize, T)>) -> F + Sync,
{
    let work = &work;
    let mut parts: Vec<Shared<BoxFuture<T>>> = Vec::with_capacity(after.len());
    for (i, needed) in after.iter().enumerate() {
        let needed: Vec<_> = needed.iter().filter(|n| **n < i).map(|n| (*n, parts[*n].clone())).collect();
        let part = async move {
            let results = join_all(needed.into_iter().map(|(n, part)| async move { (n, part.await) })).await;
            work(i, results).await
        };
        parts.push(part.boxed().shared());
    }
    join_all(parts).await
}

/// What the lead has to know about a member to give it the right work.
fn about(name: &str) -> String {
    let models = window::models(name);
    let first = models.first().map_or(name, String::as_str);
    let info = super::resolve::model_info(first).ok();
    let caps = capabilities_for(info.as_ref().and_then(|i| i.provider.as_deref()), info.as_ref().map_or(first, |i| &i.model));
    let mut out = format!("{name}: holds {:.0}k tokens", window::largest(name).input / 1000.0);
    if models.len() > 1 {
        out += &format!(", a combo of {} models", models.len());
    }
    for (key, words) in [("vision", "reads pictures"), ("reasoning", "can think before it answers")] {
        if caps.at(key).truthy() {
            out += &format!(", {words}");
        }
    }
    let places: Vec<String> = crate::ui::pages::ready::places(first).iter().map(|(kind, n)| format!("{kind} {n}")).collect();
    if !places.is_empty() {
        out += &format!("; places in public benchmarks: {}", places.join(", "));
    }
    out
}

/// The members with their numbers, for a prompt.
pub fn list(workers: &[String]) -> String {
    workers.iter().enumerate().map(|(i, w)| format!("{}. {}", i + 1, about(w))).collect::<Vec<_>>().join("\n")
}

/// Puts the configured lead first; without one the first member leads.
pub fn lead_first(mut members: Vec<String>, lead: Option<&str>) -> Vec<String> {
    if let Some(lead) = lead {
        members.retain(|m| m != lead);
        members.insert(0, lead.to_string());
    }
    members
}

/// The request with the workers' results added for the lead, or as it was when
/// there is nothing to split or nobody delivered.
pub async fn with_results(ctx: &Arc<Ctx>, body: Value, models: &[String], branch: &Branch) -> Value {
    let Some((lead, workers)) = models.split_first().filter(|(_, w)| !w.is_empty() && asks_something_new(&body)) else {
        return body;
    };
    let question = side_request(&body);
    let plan = combo::add_user_turn(question.clone(), &plan_prompt(workers));
    let plan = timeout(PLAN_LIMIT, ask(ctx, plan, lead, branch)).await.ok().flatten();
    let tasks = plan.map(|p| read_plan(&p, workers.len())).unwrap_or_default();
    if tasks.len() < 2 {
        log::info("ORCHESTRATOR", &format!("{lead} answers alone"));
        return body;
    }
    log::info("ORCHESTRATOR", &format!("{lead} planned {} subtasks for {}", tasks.len(), workers.join(", ")));
    // All results have to fit beside the conversation.
    let room = (window::largest(lead).room() - branch.need.unwrap_or(0.0)) * 2.0 / tasks.len() as f64;
    let most = (room as usize).clamp(2048, MAX_RESULT);
    let end = Instant::now() + TEAM_LIMIT;
    let after: Vec<Vec<usize>> = tasks.iter().map(|t| t.after.clone()).collect();
    let (tasks_, question) = (&tasks, &question);
    let results: Vec<Option<String>> = together(&after, |i, needed: Vec<(usize, Option<String>)>| async move {
        let needed: String = needed.iter().map(|(n, r)| shown(&tasks_[*n], *n, r)).collect::<Vec<_>>().join("\n\n");
        let work = timeout(WORK_LIMIT, run_task(ctx, question, &tasks_[i], &needed, most, workers, branch));
        timeout_at(end, work).await.ok().and_then(Result::ok).flatten()
    })
    .await;
    let done = results.iter().flatten().count();
    log::info("ORCHESTRATOR", &format!("{done}/{} subtasks done", tasks.len()));
    if done == 0 {
        return body;
    }
    let mut out = body;
    list_input(&mut out);
    combo::add_user_turn(out, &answer_prompt(&tasks, &results))
}

/// Turns that only bring tool results back go straight to the lead: it is in
/// the middle of its own work.
fn asks_something_new(body: &Value) -> bool {
    let turns = jsval::or(body.at("messages"), body.at("input"));
    turns.is_string()
        || turns.last().at("role").eq_str("user")
            && !turns.last().at("content").items().iter().any(|b| b.at("type").eq_str("tool_result"))
}

/// The conversation for planning and work: no tools, no stream, and none of
/// the limits the client set for the form of its answer.
fn side_request(body: &Value) -> Value {
    let mut out = combo::panel_body(body);
    for k in ["response_format", "text", "output_format", "stop", "stop_sequences"] {
        out.del(k);
    }
    if out.at("output_config").has("format") {
        out.slot("output_config").del("format");
    }
    list_input(&mut out);
    out
}

/// A Responses `input` given as text, as the list it stands for.
fn list_input(body: &mut Value) {
    if let Value::String(text) = body.at("input") {
        let turn = json!([{"role": "user", "content": text}]);
        body.set("input", turn);
    }
}

/// The text of one model's answer.
async fn ask(ctx: &Arc<Ctx>, body: Value, model: &str, branch: &Branch) -> Option<String> {
    let reply = buffered(single(ctx, body, model, branch.clone(), None, None).await).await;
    if !reply.ok() {
        log::warn("ORCHESTRATOR", &format!("{model} failed ({})", reply.status));
        return None;
    }
    Some(combo::panel_text(&reply.json_body()?)).filter(|t| !t.is_empty())
}

/// The worker the lead chose, then the others until one delivers.
async fn run_task(ctx: &Arc<Ctx>, question: &Value, task: &Task, needed: &str, most: usize, workers: &[String], branch: &Branch) -> Option<String> {
    let body = combo::add_user_turn(question.clone(), &task_prompt(&task.text, needed));
    for model in workers.iter().cycle().skip(task.worker).take(workers.len().min(MAX_TASKS)) {
        if let Some(text) = ask(ctx, body.clone(), model, branch).await {
            return Some(excerpt(&text, most));
        }
    }
    None
}

/// Reads `{"tasks": [{"worker": 1, "task": "...", "after": []}]}` out of the lead's reply.
fn read_plan(text: &str, workers: usize) -> Vec<Task> {
    let plan = text.find('{').zip(text.rfind('}')).and_then(|(a, b)| jsval::parse(text.get(a..=b)?)).unwrap_or_default();
    let tasks = plan.at("tasks").items().iter().filter(|t| t.at("task").non_empty().is_some());
    tasks
        .take(MAX_TASKS)
        .enumerate()
        .map(|(i, t)| Task { worker: worker(t, i, workers), text: excerpt(t.at("task").text(), 8192), after: after(t, i) })
        .collect()
}

fn plan_prompt(workers: &[String]) -> String {
    format!(
        "You are the ORCHESTRATOR of a team of AI models. Do not answer the user's most recent request yet: \
split it into subtasks for your team. Subtasks run at the same time, unless one needs the result of another.

Workers:
{}

Reply with JSON only, in this form:
{{\"tasks\": [{{\"worker\": 1, \"task\": \"what to do\", \"after\": []}}]}}

Rules:
- At most {MAX_TASKS} subtasks. Give each to the worker that suits it best; a worker may get several.
- `after` lists the numbers of earlier subtasks whose results this one needs, counted from 1. Leave it empty whenever you can: waiting takes time.
- Workers see the conversation and the results named in `after`, but not the other subtasks. Make each subtask complete in itself.
- Workers cannot use tools, read files or run anything.
- If the request is simple, or gains nothing from being split, reply {{\"tasks\": []}} and you will answer it yourself.",
        list(workers)
    )
}

fn task_prompt(task: &str, needed: &str) -> String {
    let needed = if needed.is_empty() { String::new() } else { format!("Your subtask builds on these results of others. They can be wrong.\n\n{needed}\n\n") };
    format!(
        "You are a WORKER in a team of AI models. An orchestrator split the user's most recent request into subtasks. \
Do only the one below, thoroughly, and reply with its result only.

{needed}Your subtask:

{task}"
    )
}

fn shown(task: &Task, i: usize, result: &Option<String>) -> String {
    let result = result.as_deref().unwrap_or("(no result: do this part yourself)");
    format!("[Subtask {}]\n{}\n[Result {}]\n{result}", i + 1, task.text, i + 1)
}

fn answer_prompt(tasks: &[Task], results: &[Option<String>]) -> String {
    let results: Vec<String> = tasks.iter().zip(results).enumerate().map(|(i, (t, r))| shown(t, i, r)).collect();
    format!(
        "You are the ORCHESTRATOR. You split the user's most recent request into subtasks, and other models worked on \
them. Their results are below. They can be wrong: check them, and settle contradictions yourself.

=== RESULTS ===
{}
=== END RESULTS ===

Now respond to the user's most recent request in full, addressed to the user, in the form they asked for. Do not mention \
subtasks, workers or other models.",
        results.join("\n\n")
    )
}
