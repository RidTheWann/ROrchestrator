//! Request accounting: usage rows, daily totals, requests in flight and the
//! dashboard's statistics (`repos/usageRepo.js`).

use crate::driver::{Db, Result, err, p, parse_json, with, write};
use crate::local::{self, Local};
use crate::request_details::conditions;
use crate::settings::assign;
use crate::transfer::{or_now, or_null};
use crate::{api_keys, connections, nodes, pricing};
use jsval::{Js, JsMut, Value, date, env, js_string, json, num, re, slice16, stringify, to_number, trim};
use std::collections::HashSet;
use std::sync::{LazyLock, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::broadcast;

const PENDING_IDLE_TIMEOUT_MS: i64 = 15 * 60 * 1000;
const ERROR_HIGHLIGHT_MS: i64 = 10 * 1000;
const CONN_CACHE_TTL_MS: i64 = 30 * 1000;
const DAY_MS: i64 = 86_400_000;

/// `setTimeout(f, ms)` on the current Tokio runtime; `false` without one.
pub(crate) fn after(ms: u64, f: impl FnOnce() + Send + 'static) -> bool {
    let Ok(rt) = tokio::runtime::Handle::try_current() else { return false };
    rt.spawn(async move {
        tokio::time::sleep(Duration::from_millis(ms)).await;
        f();
    });
    true
}

// ---------------------------------------------------------------- in flight

/// What the dashboard's event stream is told about.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum StatsEvent {
    /// The number of requests in flight changed.
    Pending,
    /// A request was recorded.
    Update,
    /// A provider became busy or idle.
    Activity,
}

static EVENTS: LazyLock<broadcast::Sender<StatsEvent>> = LazyLock::new(|| broadcast::channel(64).0);

/// `statsEmitter.on(...)`
pub fn subscribe() -> broadcast::Receiver<StatsEvent> {
    EVENTS.subscribe()
}

fn emit(e: StatsEvent) {
    // Fails only when nobody listens.
    let _ = EVENTS.send(e);
}

/// Requests of one account, model and provider.
struct Group {
    key: Value,
    provider: String,
    /// Request id and when it last showed activity.
    requests: Vec<(u64, i64)>,
}

struct State {
    next_id: u64,
    groups: Vec<Group>,
    /// `{byModel: {"model (provider)": n}, byAccount: {connection: {...}}}`
    counts: Value,
    error_provider: String,
    error_at: i64,
    pending_scheduled: bool,
    update_scheduled: bool,
    connection_names: Value,
    connection_names_at: i64,
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(|| {
    Mutex::new(State {
        next_id: 0,
        groups: vec![],
        counts: json!({"byModel": {}, "byAccount": {}}),
        error_provider: String::new(),
        error_at: 0,
        pending_scheduled: false,
        update_scheduled: false,
        connection_names: json!({}),
        connection_names_at: 0,
    })
});

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Emits `e` after `ms`, once for all calls in between.
fn schedule(st: &mut State, e: StatsEvent, ms: u64) {
    let flag = if e == StatsEvent::Update { &mut st.update_scheduled } else { &mut st.pending_scheduled };
    if *flag {
        return;
    }
    *flag = after(ms, move || {
        let mut st = state();
        if e == StatsEvent::Update { st.update_scheduled = false } else { st.pending_scheduled = false }
        drop(st);
        emit(e);
    });
}

fn adjust(counts: &mut Value, key: &str, delta: i64) {
    let n = counts.at(key).as_i64().unwrap_or(0) + delta;
    if n > 0 {
        counts.set(key, n);
    } else {
        counts.del(key);
    }
}

/// `model (provider)`
fn label(model: &str, provider: &str) -> String {
    if provider.is_empty() { model.to_string() } else { format!("{model} ({provider})") }
}

/// A request in flight; counts until it is finished or dropped.
pub struct Pending(u64);

impl Pending {
    /// Restarts the idle timeout.
    pub fn touch(&self) {
        let now = env::now_ms();
        for g in &mut state().groups {
            g.requests.iter_mut().filter(|r| r.0 == self.0).for_each(|r| r.1 = now);
        }
    }

    pub fn finish(&self, failed: bool) {
        finish(self.0, failed);
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        finish(self.0, false);
    }
}

/// `trackPendingRequest(model, provider, connectionId, true)`
pub fn track_pending_request(model: &str, provider: &str, connection_id: Option<&str>) -> Pending {
    let key = json!([connection_id, model, provider]);
    let mut st = state();
    st.next_id += 1;
    let request = (st.next_id, env::now_ms());
    let first = match st.groups.iter_mut().find(|g| g.key == key) {
        Some(g) => {
            g.requests.push(request);
            false
        }
        None => {
            st.groups.push(Group { key, provider: provider.into(), requests: vec![request] });
            true
        }
    };
    count(&mut st, connection_id, &label(model, provider), 1);
    drop(st);
    if first {
        emit(StatsEvent::Activity);
    }
    expire_when_idle(request.0);
    Pending(request.0)
}

fn count(st: &mut State, connection_id: Option<&str>, key: &str, delta: i64) {
    adjust(st.counts.slot("byModel"), key, delta);
    if let Some(id) = connection_id.filter(|id| !id.is_empty()) {
        let accounts = st.counts.slot("byAccount");
        adjust(accounts.slot(id), key, delta);
        if accounts.at(id).as_object().is_none_or(|m| m.is_empty()) {
            accounts.del(id);
        }
    }
    schedule(st, StatsEvent::Pending, 150);
}

fn finish(id: u64, failed: bool) {
    let mut st = state();
    let Some(i) = st.groups.iter().position(|g| g.requests.iter().any(|r| r.0 == id)) else { return };
    let group = &mut st.groups[i];
    group.requests.retain(|r| r.0 != id);
    let (key, provider, idle) = (group.key.clone(), group.provider.clone(), group.requests.is_empty());
    if idle {
        st.groups.remove(i);
    }
    if failed && !provider.is_empty() {
        st.error_provider = provider.to_lowercase();
        st.error_at = env::now_ms();
        // Tells the dashboard to drop the highlight again.
        after(ERROR_HIGHLIGHT_MS as u64, || schedule(&mut state(), StatsEvent::Pending, 150));
    }
    count(&mut st, key.nth(0).as_str(), &label(key.nth(1).text(), &provider), -1);
    drop(st);
    if idle {
        emit(StatsEvent::Activity);
    }
}

/// Gives up on a request that has been silent for 15 minutes.
fn expire_when_idle(id: u64) {
    let last = state().groups.iter().flat_map(|g| &g.requests).find(|r| r.0 == id).map(|r| r.1);
    let Some(last) = last else { return };
    match u64::try_from(last + PENDING_IDLE_TIMEOUT_MS - env::now_ms()) {
        Ok(left) if left > 0 => {
            after(left, move || expire_when_idle(id));
        }
        _ => finish(id, false),
    }
}

/// Providers with requests in flight.
pub fn get_active_providers() -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for g in &state().groups {
        if !g.provider.is_empty() && !out.contains(&g.provider) {
            out.push(g.provider.clone());
        }
    }
    out
}

fn error_provider() -> String {
    let st = state();
    if env::now_ms() - st.error_at < ERROR_HIGHLIGHT_MS { st.error_provider.clone() } else { String::new() }
}

/// `{connectionId: name || email || fallback}`
fn connection_names(fallback: fn(&Value) -> Value) -> Result<Value> {
    let mut map = json!({});
    for c in connections::get_provider_connections(None, None)? {
        let name = [c.at("name"), c.at("email")].into_iter().find(|v| v.truthy()).cloned();
        map.set(c.at("id").text(), name.unwrap_or_else(|| fallback(&c)));
    }
    Ok(map)
}

fn name_or_id() -> Result<Value> {
    connection_names(|c| c.at("id").clone())
}

fn account_name(names: &Value, id: &str) -> Value {
    jsval::or_else(names.at(id).clone(), || format!("Account {}...", slice16(id, 0, Some(8))).into())
}

fn active_requests(by_account: &Value, names: &Value) -> Vec<Value> {
    let mut out = vec![];
    for (id, models) in by_account.as_object().into_iter().flatten() {
        for (key, count) in models.as_object().into_iter().flatten() {
            let (model, provider) = match re!(r"^(.*) \((.*)\)$").exec(key) {
                Some(c) => (c.s(1), c.s(2)),
                None => (key.as_str(), "unknown"),
            };
            out.push(json!({
                "model": model, "provider": provider, "account": account_name(names, id), "count": count,
            }));
        }
    }
    out
}

/// `{activeRequests, recentRequests, errorProvider}` for the live view.
pub fn get_active_requests() -> Result<Value> {
    let (names, at) = {
        let st = state();
        (st.connection_names.clone(), st.connection_names_at)
    };
    let names = if env::now_ms() - at < CONN_CACHE_TTL_MS {
        names
    } else {
        let fresh = name_or_id().unwrap_or(names);
        let mut st = state();
        st.connection_names = fresh.clone();
        st.connection_names_at = env::now_ms();
        fresh
    };
    let active = active_requests(state().counts.at("byAccount"), &names);
    // Read from the table, not from memory: the Node app records requests too.
    let mut rows = with(|db| {
        db.all(
            "SELECT timestamp, provider, model, endpoint, tokens, status FROM usageHistory ORDER BY id DESC LIMIT 50",
            &[],
        )
    })
    .unwrap_or_default();
    rows.reverse();
    rows.sort_by_key(|r| std::cmp::Reverse(local::parse(r.at("timestamp"))));
    Ok(json!({
        "activeRequests": active,
        "recentRequests": recent_requests(&rows),
        "errorProvider": error_provider(),
    }))
}

// ------------------------------------------------------------------ recording

/// First truthy member as a number, else 0.
fn first(v: &Value, keys: &[&str]) -> f64 {
    keys.iter().map(|k| v.at(k)).find(|x| x.truthy()).map(to_number).filter(|n| !n.is_nan()).unwrap_or(0.0)
}
fn prompt_tokens(t: &Value) -> f64 {
    first(t, &["prompt_tokens", "input_tokens"])
}
fn completion_tokens(t: &Value) -> f64 {
    first(t, &["completion_tokens", "output_tokens"])
}
fn cached_tokens(t: &Value) -> f64 {
    first(t, &["cached_tokens", "cache_read_input_tokens"])
}

fn is_image_endpoint(endpoint: &Value) -> bool {
    re!(r"^\/(?:api\/)?v1\/images\/generations\/?$").test(endpoint.text())
}

/// The 20 latest distinct requests of `rows`, newest first.
fn recent_requests(rows: &[Value]) -> Vec<Value> {
    let mut seen = HashSet::new();
    let mut out = vec![];
    for r in rows {
        let tokens = parse_json(r.at("tokens"), json!({}));
        let (prompt, completion) = (prompt_tokens(&tokens), completion_tokens(&tokens));
        let provider = jsval::or_else(r.at("provider").clone(), || "".into());
        // Distinct image requests often have identical or missing token counts.
        if !is_image_endpoint(r.at("endpoint")) {
            if prompt == 0.0 && completion == 0.0 {
                continue;
            }
            let minute = slice16(r.at("timestamp").text(), 0, Some(16));
            if !seen.insert(format!("{}|{provider}|{prompt}|{completion}|{minute}", r.at("model"))) {
                continue;
            }
        }
        out.push(json!({
            "timestamp": r.at("timestamp"),
            "model": r.at("model"),
            "provider": provider,
            "promptTokens": num(prompt),
            "completionTokens": num(completion),
            "cachedTokens": num(cached_tokens(&tokens)),
            "status": jsval::or_else(r.at("status").clone(), || "ok".into()),
        }));
        if out.len() == 20 {
            break;
        }
    }
    out
}

/// One request's figures, or a sum of them.
#[derive(Clone, Copy, Default)]
struct Sums {
    requests: f64,
    prompt: f64,
    completion: f64,
    cached: f64,
    cost: f64,
}

impl Sums {
    /// Reads `{requests, promptTokens, ...}`.
    fn of(v: &Value) -> Self {
        Self {
            requests: first(v, &["requests"]),
            prompt: first(v, &["promptTokens"]),
            completion: first(v, &["completionTokens"]),
            cached: first(v, &["cachedTokens"]),
            cost: first(v, &["cost"]),
        }
    }

    fn add_to(self, v: &mut Value) {
        for (k, n) in [
            ("requests", self.requests),
            ("promptTokens", self.prompt),
            ("completionTokens", self.completion),
            ("cachedTokens", self.cached),
            ("cost", self.cost),
        ] {
            // A counter stored before a member existed becomes NaN, saved as
            // null, on its first update, and counts from 0 after that.
            let old = v.get(k).map_or(f64::NAN, to_number);
            v.set(k, num(old + n));
        }
    }
}

fn zero_counter() -> Value {
    json!({"requests": 0, "promptTokens": 0, "completionTokens": 0, "cachedTokens": 0, "cost": 0})
}

/// `${v}`
fn tpl(v: Option<&Value>) -> String {
    v.map_or_else(|| "undefined".into(), js_string)
}

/// Adds `entry` to the totals of its day.
fn aggregate(day: &mut Value, entry: &Value) {
    let t = entry.at("tokens");
    let sums = Sums {
        requests: 1.0,
        prompt: prompt_tokens(t),
        completion: completion_tokens(t),
        cached: cached_tokens(t),
        cost: first(entry, &["cost"]),
    };
    for k in ["requests", "promptTokens", "completionTokens", "cachedTokens", "cost"] {
        let v = first(day, &[k]);
        day.set(k, num(v));
    }
    sums.add_to(day);
    for k in ["byProvider", "byModel", "byAccount", "byApiKey", "byEndpoint"] {
        if !day.at(k).truthy() {
            day.set(k, json!({}));
        }
    }

    let model = tpl(entry.get("model"));
    let provider = entry.at("provider");
    let provider_or_unknown = if provider.truthy() { js_string(provider) } else { "unknown".into() };
    let meta = [("rawModel", entry.get("model").cloned()), ("provider", entry.get("provider").cloned())];
    let mut add = |group: &str, key: &str, meta: &[(&str, Option<Value>)]| {
        let counters = day.slot(group);
        if !counters.at(key).truthy() {
            counters.set(key, zero_counter());
        }
        let counter = counters.slot(key);
        sums.add_to(counter);
        for (k, v) in meta {
            match v {
                Some(v) => counter.set(k, v.clone()),
                None => drop(counter.del(k)),
            }
        }
    };

    if provider.truthy() {
        add("byProvider", &js_string(provider), &[]);
        add("byModel", &format!("{model}|{provider_or_unknown}"), &meta);
    } else {
        add("byModel", &model, &meta);
    }
    if entry.at("connectionId").truthy() {
        add("byAccount", &js_string(entry.at("connectionId")), &meta);
    }
    let key = entry.at("apiKey").non_empty().unwrap_or("local-no-key");
    let [raw_model, meta_provider] = meta;
    add(
        "byApiKey",
        &format!("{key}|{model}|{provider_or_unknown}"),
        &[raw_model.clone(), meta_provider.clone(), ("apiKey", Some(or_null(entry.at("apiKey"))))],
    );
    let endpoint = jsval::or_else(entry.at("endpoint").clone(), || "Unknown".into());
    add(
        "byEndpoint",
        &format!("{}|{model}|{provider_or_unknown}", js_string(&endpoint)),
        &[("endpoint", Some(endpoint)), raw_model, meta_provider],
    );
}

fn calculate_cost(entry: &Value) -> f64 {
    let (Some(provider), Some(model)) = (entry.at("provider").non_empty(), entry.at("model").non_empty()) else {
        return 0.0;
    };
    match pricing::get_pricing_for_model(Some(provider), model) {
        Ok(Some(price)) => rorchestrator_providers::pricing::cost_from_tokens(entry.at("tokens"), &price),
        Ok(None) => 0.0,
        Err(e) => {
            tracing::error!("Error calculating cost: {e}");
            0.0
        }
    }
}

/// Records a finished request: `{timestamp?, provider, model, connectionId,
/// apiKey, endpoint, tokens, status}`. The same request reported twice counts
/// once. Failures are logged, never returned.
pub fn save_request_usage(entry: Value) {
    save(entry, true);
}

/// Gateway completions have exactly one finalizer per upstream call. Two
/// independent requests can finish within one millisecond with the same
/// token counts. Never merge them, even if all other fields also match.
pub fn save_completion(entry: Value) {
    save(entry, false);
}

fn save(mut entry: Value, deduplicate: bool) {
    let timestamp = or_now(entry.at("timestamp"));
    entry.set("timestamp", timestamp);
    let cost = calculate_cost(&entry);
    entry.set("cost", num(cost));
    match write(|db| record(db, &entry, deduplicate)) {
        Ok(true) => schedule(&mut state(), StatsEvent::Update, 250),
        Ok(false) => {}
        Err(e) => tracing::error!("Failed to save usage stats: {e}"),
    }
}

fn record(db: &Db, entry: &Value, deduplicate: bool) -> Result<bool> {
    let tokens = jsval::or_else(entry.at("tokens").clone(), || json!({}));
    let (prompt, completion) = (num(prompt_tokens(&tokens)), num(completion_tokens(&tokens)));
    let column = |k: &str| or_null(entry.at(k));
    // Two image completions may share a millisecond, and each is reported once.
    if deduplicate && !is_image_endpoint(entry.at("endpoint")) {
        let existing = db.get(
            "SELECT id, endpoint FROM usageHistory
             WHERE timestamp = ?
               AND COALESCE(provider, '') = COALESCE(?, '')
               AND COALESCE(model, '') = COALESCE(?, '')
               AND COALESCE(connectionId, '') = COALESCE(?, '')
               AND COALESCE(apiKey, '') = COALESCE(?, '')
               AND promptTokens = ?
               AND completionTokens = ?
             ORDER BY id DESC LIMIT 1",
            p![
                entry.at("timestamp"), column("provider"), column("model"), column("connectionId"),
                column("apiKey"), prompt, completion
            ],
        )?;
        if let Some(existing) = existing {
            if !existing.at("endpoint").truthy() && entry.at("endpoint").truthy() {
                db.run(
                    "UPDATE usageHistory SET endpoint = ? WHERE id = ?",
                    p![entry.at("endpoint"), existing.at("id")],
                )?;
            }
            return Ok(false);
        }
    }
    db.run(
        "INSERT INTO usageHistory(timestamp, provider, model, connectionId, apiKey, endpoint, promptTokens, completionTokens, cost, status, tokens, meta) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        p![
            entry.at("timestamp"), column("provider"), column("model"), column("connectionId"), column("apiKey"),
            column("endpoint"), prompt, completion, entry.at("cost"),
            jsval::or_else(entry.at("status").clone(), || "ok".into()), stringify(&tokens), "{}"
        ],
    )?;

    let date_key = local::parse(entry.at("timestamp"))
        .map_or_else(|| "NaN-NaN-NaN".into(), |ms| Local::at(ms).date_key());
    let row = db.get("SELECT data FROM usageDaily WHERE dateKey = ?", p![date_key])?;
    let mut day = match row {
        Some(r) => parse_json(r.at("data"), json!({})),
        None => json!({
            "requests": 0, "promptTokens": 0, "completionTokens": 0, "cost": 0,
            "byProvider": {}, "byModel": {}, "byAccount": {}, "byApiKey": {}, "byEndpoint": {},
        }),
    };
    aggregate(&mut day, entry);
    db.run(
        "INSERT INTO usageDaily(dateKey, data) VALUES(?, ?) ON CONFLICT(dateKey) DO UPDATE SET data = excluded.data",
        p![date_key, stringify(&day)],
    )?;

    let total = db.get_meta("totalRequestsLifetime")?.map_or(0.0, |v| jsval::num::parse_int(&v));
    db.set_meta("totalRequestsLifetime", &jsval::fmt_num(total + 1.0))?;
    Ok(true)
}

// -------------------------------------------------------------------- reports

fn mask_api_key(key: &Value) -> Value {
    let Some(key) = key.non_empty().map(trim) else { return Value::Null };
    // Keys of one machine share a prefix, so a longer key also shows its tail.
    if jsval::len16(key) <= 12 {
        return format!("{}***", slice16(key, 0, Some(1))).into();
    }
    format!("{}***{}", slice16(key, 0, Some(8)), slice16(key, -4, None)).into()
}

/// Usage rows, oldest first; `filter` may hold `provider`, `model`,
/// `startDate` and `endDate`.
pub fn get_usage_history(filter: &Value) -> Result<Vec<Value>> {
    let (cond, params) = conditions(filter, &["provider", "model"])?;
    let rows = with(|db| {
        db.all(
            &format!("SELECT timestamp, provider, model, connectionId, apiKey, endpoint, cost, status, tokens FROM usageHistory {cond} ORDER BY id ASC"),
            &params,
        )
    })?;
    Ok(rows
        .iter()
        .map(|r| {
            json!({
                "timestamp": r.at("timestamp"),
                "provider": r.at("provider"),
                "model": r.at("model"),
                "connectionId": r.at("connectionId"),
                "apiKeyMasked": mask_api_key(r.at("apiKey")),
                "endpoint": r.at("endpoint"),
                "cost": r.at("cost"),
                "status": r.at("status"),
                "tokens": parse_json(r.at("tokens"), json!({})),
            })
        })
        .collect())
}

/// The day totals of the last `days` local days, or all of them.
fn load_days(db: &Db, days: Option<i64>) -> Result<Vec<Value>> {
    let Some(days) = days else {
        return db.all("SELECT dateKey, data FROM usageDaily ORDER BY dateKey ASC", &[]);
    };
    let from = Local::now().add_days(1 - days).date_key();
    db.all("SELECT dateKey, data FROM usageDaily WHERE dateKey >= ? ORDER BY dateKey ASC", p![from])
}

fn period_days(period: &str) -> Option<i64> {
    match period {
        "today" => Some(1),
        "7d" => Some(7),
        "30d" => Some(30),
        "60d" => Some(60),
        _ => None,
    }
}

/// First timestamp of a period: local calendar days, or a rolling 24 hours.
fn usage_start(period: &str) -> Result<String> {
    match (period, period_days(period)) {
        ("all", _) => Ok(String::new()),
        ("24h", _) => Ok(date::iso(env::now_ms() - DAY_MS)),
        (_, Some(days)) => {
            let t = Local::now();
            Ok(date::iso(t.midnight(0, i64::from(t.day) - days + 1)))
        }
        _ => err("Invalid time value"),
    }
}

/// Totals per API key, unused keys included.
pub fn get_key_usage(period: &str, key_id: Option<&str>) -> Result<Vec<Value>> {
    let mut params = vec![Value::from(usage_start(period)?)];
    params.extend(key_id.map(Value::from));
    let only = if key_id.is_some() { "WHERE k.id = ?" } else { "" };
    // The time is part of the join so inactive keys still have a row.
    with(|db| {
        db.all(
            &format!(
                "SELECT k.id AS keyId, k.name AS keyName, COUNT(h.id) AS requests,
                        COALESCE(SUM(h.promptTokens), 0) AS promptTokens,
                        COALESCE(SUM(h.completionTokens), 0) AS completionTokens,
                        COALESCE(SUM(h.cost), 0) AS cost, MAX(h.timestamp) AS lastUsed
                 FROM apiKeys k
                 LEFT JOIN usageHistory h ON h.apiKey = k.key AND h.timestamp >= ?
                 {only}
                 GROUP BY k.id, k.name ORDER BY k.createdAt, k.id"
            ),
            &params,
        )
    })
}

/// `a > b` for two dates; false when either is invalid.
fn later(a: &Value, b: &Value) -> bool {
    matches!((local::parse(a), local::parse(b)), (Some(a), Some(b)) if a > b)
}

/// The report under construction plus the names it shows.
struct Report {
    stats: Value,
    accounts: Value,
    node_names: Value,
    /// `{key: name}`
    key_names: Value,
    /// Built from day totals, which come in ascending order.
    daily: bool,
}

impl Report {
    fn provider_name(&self, provider: &Value) -> Value {
        jsval::or_else(self.node_names.at(&js_string(provider)).clone(), || provider.clone())
    }

    /// Adds to `stats[group][key]`, creating it with `extra` and `last_used`.
    fn add(&mut self, group: &str, key: &str, sums: Sums, extra: Value, last_used: &Value) {
        let g = self.stats.slot(group);
        if !g.has(key) {
            let mut c = zero_counter();
            assign(&mut c, &extra);
            c.set("lastUsed", last_used.clone());
            g.set(key, c);
        }
        let c = g.slot(key);
        sums.add_to(c);
        if self.daily || later(last_used, c.at("lastUsed")) {
            c.set("lastUsed", last_used.clone());
        }
    }

    fn add_provider(&mut self, provider: &str, sums: Sums) {
        let g = self.stats.slot("byProvider");
        if !g.has(provider) {
            g.set(provider, zero_counter());
        }
        sums.add_to(g.slot(provider));
    }

    fn add_total(&mut self, sums: Sums) {
        for (k, n) in [
            ("totalPromptTokens", sums.prompt),
            ("totalCompletionTokens", sums.completion),
            ("totalCachedTokens", sums.cached),
            ("totalCost", sums.cost),
        ] {
            let old = to_number(self.stats.at(k));
            self.stats.set(k, num(old + n));
        }
    }

    fn touch(&mut self, group: &str, key: &str, at: &Value) {
        let g = self.stats.slot(group);
        if g.has(key) && later(at, g.at(key).at("lastUsed")) {
            g.slot(key).set("lastUsed", at.clone());
        }
    }

    /// Adds one stored day.
    fn add_day(&mut self, date_key: &Value, day: &Value) {
        self.add_total(Sums::of(day));
        let entries = |k: &str| day.at(k).as_object().into_iter().flatten();
        let or_blank = |v: &Value| jsval::or_else(v.clone(), || "".into());
        for (provider, p) in entries("byProvider") {
            self.add_provider(provider, Sums::of(p));
        }
        for (key, m) in entries("byModel") {
            let mut parts = key.split('|');
            let from_key = [parts.next(), parts.next()].map(|p| Value::from(p.unwrap_or("")));
            let model = jsval::or(m.at("rawModel"), &from_key[0]).clone();
            let provider = jsval::or(m.at("provider"), &from_key[1]).clone();
            let extra = json!({"rawModel": model, "provider": self.provider_name(&provider)});
            self.add("byModel", &label(&js_string(&model), &js_string(&provider)), Sums::of(m), extra, date_key);
        }
        for (id, a) in entries("byAccount") {
            let account = account_name(&self.accounts, id);
            let (model, provider) = (or_blank(a.at("rawModel")), or_blank(a.at("provider")));
            let key = format!("{} ({} - {})", js_string(&model), js_string(&provider), js_string(&account));
            let extra = json!({
                "rawModel": model, "provider": self.provider_name(&provider), "connectionId": id, "accountName": account,
            });
            self.add("byAccount", &key, Sums::of(a), extra, date_key);
        }
        for (key, k) in entries("byApiKey") {
            let extra = self.key_fields(k.at("apiKey"), &or_blank(k.at("rawModel")), &or_blank(k.at("provider")));
            self.add("byApiKey", key, Sums::of(k), extra, date_key);
        }
        for (key, e) in entries("byEndpoint") {
            let from_key = Value::from(key.split('|').next().filter(|s| !s.is_empty()).unwrap_or("Unknown"));
            let extra = json!({
                "endpoint": jsval::or(e.at("endpoint"), &from_key),
                "rawModel": or_blank(e.at("rawModel")),
                "provider": self.provider_name(&or_blank(e.at("provider"))),
            });
            self.add("byEndpoint", key, Sums::of(e), extra, date_key);
        }
    }

    /// The members of a `byApiKey` entry; the key itself is only shown masked.
    fn key_fields(&self, key: &Value, model: &Value, provider: &Value) -> Value {
        let masked = mask_api_key(key);
        let name = match key.non_empty() {
            Some(k) => jsval::or(self.key_names.at(trim(k)), &masked).clone(),
            None => "Local (No API Key)".into(),
        };
        json!({
            "rawModel": model,
            "provider": self.provider_name(provider),
            "apiKeyMasked": masked,
            "keyName": name,
            "apiKeyKey": jsval::or_else(masked.clone(), || "local-no-key".into()),
        })
    }

    /// Adds one usage row. `key_id` replaces the key in a single-key report.
    fn add_row(&mut self, r: &Value, key_id: Option<&str>) {
        let t = parse_json(r.at("tokens"), json!({}));
        let or = |n: f64, k: &str| if n != 0.0 { n } else { first(r, &[k]) };
        let sums = Sums {
            requests: 1.0,
            prompt: or(prompt_tokens(&t), "promptTokens"),
            completion: or(completion_tokens(&t), "completionTokens"),
            cached: cached_tokens(&t),
            cost: first(r, &["cost"]),
        };
        self.add_total(sums);
        let at = r.at("timestamp");
        let (model, provider) = (r.at("model"), r.at("provider"));
        let (model_text, provider_text) = (js_string(model), js_string(provider));
        self.add_provider(&provider_text, sums);
        let shown = self.provider_name(provider);
        let key = if provider.truthy() { label(&model_text, &provider_text) } else { model_text.clone() };
        self.add("byModel", &key, sums, json!({"rawModel": model, "provider": shown}), at);
        if let Some(id) = r.at("connectionId").non_empty() {
            let account = account_name(&self.accounts, id);
            let key = format!("{model_text} ({provider_text} - {})", js_string(&account));
            let extra = json!({
                "rawModel": model, "provider": shown, "connectionId": id, "accountName": account,
            });
            self.add("byAccount", &key, sums, extra, at);
        }
        let provider_or_unknown = if provider.truthy() { provider_text.as_str() } else { "unknown" };
        let key = match r.at("apiKey").non_empty() {
            Some(k) => format!("{}|{model_text}|{provider_or_unknown}", key_id.unwrap_or(k)),
            None => "local-no-key".into(),
        };
        let extra = self.key_fields(r.at("apiKey"), model, provider);
        self.add("byApiKey", &key, sums, extra, at);
        let endpoint = jsval::or_else(r.at("endpoint").clone(), || "Unknown".into());
        let key = format!("{}|{model_text}|{provider_or_unknown}", js_string(&endpoint));
        self.add("byEndpoint", &key, sums, json!({"endpoint": endpoint, "rawModel": model, "provider": shown}), at);
    }

    /// Day totals only know the day; recent rows give the exact last use.
    fn refine_last_used(&mut self, r: &Value) {
        let at = r.at("timestamp");
        let (model, provider) = (js_string(r.at("model")), js_string(r.at("provider")));
        let has_provider = r.at("provider").truthy();
        let key = if has_provider { label(&model, &provider) } else { model.clone() };
        self.touch("byModel", &key, at);
        if let Some(id) = r.at("connectionId").non_empty() {
            let account = js_string(&account_name(&self.accounts, id));
            self.touch("byAccount", &format!("{model} ({provider} - {account})"), at);
        }
        let provider = if has_provider { provider.as_str() } else { "unknown" };
        if let Some(k) = r.at("apiKey").non_empty() {
            self.touch("byApiKey", &format!("{k}|{model}|{provider}"), at);
        }
        let endpoint = r.at("endpoint").non_empty().unwrap_or("Unknown");
        self.touch("byEndpoint", &format!("{endpoint}|{model}|{provider}"), at);
    }
}

/// The usage page: totals and breakdowns for `period` (`today`, `24h`, `7d`,
/// `30d`, `60d`, `all`), of one API key when `key_id` is given. `None` for an
/// unknown key.
pub fn get_usage_stats(period: &str, key_id: Option<&str>) -> Result<Option<Value>> {
    let accounts = name_or_id().unwrap_or_else(|_| json!({}));
    let mut node_names = json!({});
    for n in nodes::get_provider_nodes(None).unwrap_or_default() {
        if n.at("id").truthy() && n.at("name").truthy() {
            node_names.set(n.at("id").text(), n.at("name").clone());
        }
    }
    let all_keys = match api_keys::get_api_keys() {
        Err(e) if key_id.is_some() => return Err(e),
        r => r.unwrap_or_default(),
    };
    let mut key_names = json!({});
    for k in all_keys.iter().filter(|k| k.at("key").truthy()) {
        key_names.set(trim(k.at("key").text()), k.at("name").clone());
    }
    let selected = match key_id {
        None => None,
        Some(id) => match all_keys.iter().find(|k| k.at("id").eq_str(id)).and_then(|k| k.at("key").non_empty()) {
            Some(key) => Some((id, key)),
            None => return Ok(None),
        },
    };
    // Requests in flight and errors cannot be attributed to one key.
    let pending = if selected.is_some() {
        json!({"byAccount": {}, "byModel": {}})
    } else {
        state().counts.clone()
    };
    let key_param: Vec<Value> = selected.iter().map(|(_, k)| Value::from(*k)).collect();
    let (only, and) = if selected.is_some() { ("WHERE apiKey = ?", "AND apiKey = ?") } else { ("", "") };

    let now = env::now_ms();
    let this_minute = now.div_euclid(60_000);
    let daily = selected.is_none() && period != "24h" && period != "today";
    let start = if daily { String::new() } else { usage_start(period)? };
    let (recent, last10, days, rows) = with(|db| {
        let recent = db.all(
            &format!("SELECT timestamp, provider, model, endpoint, tokens, status FROM usageHistory {only} ORDER BY id DESC LIMIT 100"),
            &key_param,
        )?;
        let with_key = |mut v: Vec<Value>| {
            v.extend(key_param.iter().cloned());
            v
        };
        let last10 = db.all(
            &format!("SELECT timestamp, promptTokens, completionTokens, cost FROM usageHistory WHERE timestamp >= ? AND timestamp <= ? {and}"),
            &with_key(vec![date::iso((this_minute - 9) * 60_000).into(), date::iso(now).into()]),
        )?;
        let (days, from) = if daily {
            // The last two days are enough to refine `lastUsed`.
            (load_days(db, period_days(period))?, date::iso(now - 2 * DAY_MS))
        } else {
            (vec![], start)
        };
        let rows = db.all(
            &format!("SELECT timestamp, provider, model, connectionId, apiKey, endpoint, promptTokens, completionTokens, cost, tokens FROM usageHistory WHERE timestamp >= ? {and}"),
            &with_key(vec![from.into()]),
        )?;
        Ok((recent, last10, days, rows))
    })?;

    let active = active_requests(pending.at("byAccount"), &accounts);
    let mut buckets = vec![json!({"requests": 0, "promptTokens": 0, "completionTokens": 0, "cost": 0}); 10];
    for r in &last10 {
        let minute = local::parse(r.at("timestamp")).map(|t| t.div_euclid(60_000) - (this_minute - 9));
        let bucket = minute.and_then(|m| usize::try_from(m).ok()).and_then(|m| buckets.get_mut(m));
        if let Some(b) = bucket {
            for (k, n) in [
                ("requests", 1.0),
                ("promptTokens", first(r, &["promptTokens"])),
                ("completionTokens", first(r, &["completionTokens"])),
                ("cost", first(r, &["cost"])),
            ] {
                let old = to_number(b.at(k));
                b.set(k, num(old + n));
            }
        }
    }
    let stats = json!({
        "totalRequests": 0,
        "totalPromptTokens": 0, "totalCompletionTokens": 0, "totalCachedTokens": 0, "totalCost": 0,
        "byProvider": {}, "byModel": {}, "byAccount": {}, "byApiKey": {}, "byEndpoint": {},
        "last10Minutes": buckets,
        "pending": pending,
        "activeRequests": active,
        "recentRequests": recent_requests(&recent),
        "errorProvider": if selected.is_some() { String::new() } else { error_provider() },
    });
    let mut report = Report { stats, accounts, node_names, key_names, daily };
    if daily {
        for d in &days {
            report.add_day(d.at("dateKey"), &parse_json(d.at("data"), json!({})));
        }
        rows.iter().for_each(|r| report.refine_last_used(r));
    } else {
        rows.iter().for_each(|r| report.add_row(r, selected.map(|(id, _)| id)));
    }
    let providers = report.stats.at("byProvider").as_object().into_iter().flatten();
    let total: f64 = providers.map(|(_, p)| first(p, &["requests"])).sum();
    report.stats.set("totalRequests", num(total));
    Ok(Some(report.stats))
}

/// `{label, tokens, cost, requests}` per hour (`today`, `24h`) or per day.
pub fn get_chart_data(period: &str) -> Result<Vec<Value>> {
    if period == "today" || period == "24h" {
        return hourly_chart(period == "today");
    }
    let days = if period == "all" { None } else { Some(period_days(period).filter(|d| *d > 1).unwrap_or(60)) };
    let rows = with(|db| load_days(db, days))?;
    let today = Local::now();
    let count = match (days, rows.first()) {
        (Some(n), _) => n,
        (None, None) => return Ok(vec![]),
        (None, Some(first_row)) => {
            let first_day = format!("{}T00:00:00", first_row.at("dateKey").text());
            let Some(first_day) = local::parse(&first_day.into()) else { return Ok(vec![]) };
            let span = today.midnight(0, i64::from(today.day)) - first_day;
            (jsval::num::round(span as f64 / DAY_MS as f64) as i64 + 1).max(1)
        }
    };
    let mut by_day = json!({});
    for r in &rows {
        by_day.set(r.at("dateKey").text(), parse_json(r.at("data"), json!({})));
    }
    // "all" starts at its first day, which may lie in the future.
    let start = match (days, rows.first().and_then(|r| local::parse(&format!("{}T00:00:00", r.at("dateKey").text()).into()))) {
        (None, Some(ms)) => Local::at(ms),
        _ => today.add_days(1 - count),
    };
    Ok((0..count)
        .map(|i| {
            let d = start.add_days(i);
            let day = Sums::of(by_day.at(&d.date_key()));
            json!({
                "label": d.month_day(),
                "tokens": num(day.prompt + day.completion),
                "cost": num(day.cost),
                "requests": num(day.requests),
            })
        })
        .collect())
}

fn hourly_chart(today: bool) -> Result<Vec<Value>> {
    const HOUR_MS: i64 = 3_600_000;
    let now = env::now_ms();
    let t = Local::at(now);
    let start = if today { t.midnight(0, i64::from(t.day)) } else { now - 24 * HOUR_MS };
    let mut sums = [Sums::default(); 24];
    let rows = with(|db| {
        db.all(
            "SELECT timestamp, promptTokens, completionTokens, cost FROM usageHistory WHERE timestamp >= ?",
            p![date::iso(start)],
        )
    })?;
    for r in &rows {
        let Some(at) = local::parse(r.at("timestamp")).filter(|at| *at >= start) else { continue };
        let hour = (at - start) / HOUR_MS;
        // The rolling window ends exactly now; its last bucket includes that instant.
        let hour = if !today && at <= now { hour.min(23) } else if today { hour } else { continue };
        if let Some(s) = sums.get_mut(hour as usize) {
            s.prompt += first(r, &["promptTokens"]) + first(r, &["completionTokens"]);
            s.cost += first(r, &["cost"]);
            s.requests += 1.0;
        }
    }
    Ok((0i64..)
        .zip(sums)
        .map(|(i, s)| {
            let t = Local::at(start + i * HOUR_MS);
            json!({
                "label": format!("{:02}:{:02}", t.hour, t.minute),
                "tokens": num(s.prompt),
                "cost": num(s.cost),
                "requests": num(s.requests),
            })
        })
        .collect())
}

/// The latest requests as text lines for the console page.
pub fn get_recent_logs(limit: i64) -> Vec<String> {
    let rows = with(|db| {
        db.all(
            "SELECT timestamp, provider, model, connectionId, promptTokens, completionTokens, status, tokens FROM usageHistory ORDER BY id DESC LIMIT ?",
            p![limit],
        )
    });
    let rows = match rows {
        Ok(rows) => rows,
        Err(e) => {
            tracing::error!("[usageRepo] getRecentLogs failed: {e}");
            return vec![];
        }
    };
    let names = connection_names(|_| "".into()).unwrap_or_else(|_| json!({}));
    let or_dash = |v: &Value| if v.truthy() { js_string(v) } else { "-".into() };
    rows.iter()
        .map(|r| {
            let at = local::parse(r.at("timestamp")).map(Local::at).map_or_else(
                || "NaN-NaN-NaN NaN:NaN:NaN".into(),
                |t| {
                    format!("{:02}-{:02}-{} {:02}:{:02}:{:02}", t.day, t.month, t.year, t.hour, t.minute, t.second)
                },
            );
            let id = r.at("connectionId").text();
            let account = match names.at(id).non_empty() {
                Some(n) => n.to_string(),
                None if id.is_empty() => "-".into(),
                None => slice16(id, 0, Some(8)),
            };
            let tokens = parse_json(r.at("tokens"), json!({}));
            let count = |column: &str, member: &str| {
                let v = if r.at(column).is_null() { tokens.at(member) } else { r.at(column) };
                if v.is_null() { "-".into() } else { js_string(v) }
            };
            format!(
                "{at} | {} | {} | {account} | {} | {} | {}",
                or_dash(r.at("model")),
                or_dash(r.at("provider")).to_uppercase(),
                count("promptTokens", "prompt_tokens"),
                count("completionTokens", "completion_tokens"),
                or_dash(r.at("status")),
            )
        })
        .collect()
}
