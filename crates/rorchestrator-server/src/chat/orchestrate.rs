//! The `orchestrator` combo strategy, which the JS app does not have: a lead
//! model splits the request into subtasks, the other models work on them in
//! parallel, and the lead writes the answer from their results.

use super::handler::{Ctx, single};
use super::run::{Branch, buffered};
use super::{combo, log};
use futures_util::future::join_all;
use jsval::{Js, JsMut, Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::timeout;

/// The lead chooses how many calls a request costs, up to this many.
const MAX_TASKS: usize = 8;
const PLAN_LIMIT: Duration = Duration::from_secs(60);
const WORK_LIMIT: Duration = Duration::from_secs(180);

// Bound the extra context passed to each worker and the final lead.
fn excerpt(text: &str, bytes: usize) -> String {
    if text.len() <= bytes {
        return text.to_owned();
    }
    format!("{}\n[truncated]", &text[..text.floor_char_boundary(bytes)])
}

struct Task {
    worker: usize,
    text: String,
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
    let work = tasks.iter().map(|t| timeout(WORK_LIMIT, run_task(ctx, &question, t, workers, branch)));
    let results: Vec<Option<String>> = join_all(work).await.into_iter().map(|r| r.ok().flatten()).collect();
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
async fn run_task(ctx: &Arc<Ctx>, question: &Value, task: &Task, workers: &[String], branch: &Branch) -> Option<String> {
    let body = combo::add_user_turn(question.clone(), &task_prompt(&task.text));
    for model in workers.iter().cycle().skip(task.worker).take(workers.len().min(MAX_TASKS)) {
        if let Some(text) = ask(ctx, body.clone(), model, branch).await {
            return Some(excerpt(&text, 8192));
        }
    }
    None
}

/// Reads `{"tasks": [{"worker": 1, "task": "..."}]}` out of the lead's reply.
fn read_plan(text: &str, workers: usize) -> Vec<Task> {
    let plan = text.find('{').zip(text.rfind('}')).and_then(|(a, b)| jsval::parse(text.get(a..=b)?)).unwrap_or_default();
    let tasks = plan.at("tasks").items().iter().filter_map(|t| Some((t.at("worker").as_u64(), t.at("task").non_empty()?)));
    tasks
        .take(MAX_TASKS)
        .enumerate()
        .map(|(i, (worker, text))| Task {
            worker: worker.map(|w| w as usize).filter(|w| (1..=workers).contains(w)).map_or(i % workers, |w| w - 1),
            text: excerpt(text, 2048),
        })
        .collect()
}

fn plan_prompt(workers: &[String]) -> String {
    let list: Vec<String> = workers.iter().enumerate().map(|(i, w)| format!("{}. {w}", i + 1)).collect();
    format!(
        "You are the ORCHESTRATOR of a team of AI models. Do not answer the user's most recent request yet: \
split it into subtasks that can be done independently and at the same time.

Workers:
{}

Reply with JSON only, in this form:
{{\"tasks\": [{{\"worker\": 1, \"task\": \"what to do\"}}]}}

Rules:
- At most {MAX_TASKS} subtasks. Give each to the worker that suits it best; a worker may get several.
- Workers see the conversation, but not the other subtasks or their results. Make each subtask complete in itself.
- Workers cannot use tools, read files or run anything.
- If the request is simple, or its parts depend on each other, reply {{\"tasks\": []}} and you will answer it yourself.",
        list.join("\n")
    )
}

fn task_prompt(task: &str) -> String {
    format!(
        "You are a WORKER in a team of AI models. An orchestrator split the user's most recent request into subtasks. \
Do only this one, thoroughly, and reply with its result only:

{task}"
    )
}

fn answer_prompt(tasks: &[Task], results: &[Option<String>]) -> String {
    let results: Vec<String> = tasks
        .iter()
        .zip(results)
        .enumerate()
        .map(|(i, (t, r))| {
            let result = r.as_deref().unwrap_or("(no result: do this part yourself)");
            format!("[Subtask {}]\n{}\n[Result {}]\n{result}", i + 1, t.text, i + 1)
        })
        .collect();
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
