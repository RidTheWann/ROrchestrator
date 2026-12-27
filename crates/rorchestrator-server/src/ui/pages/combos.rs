//! Model combos and their strategies (`dashboard/combos/page.js`).
use super::kit::{badge, card, dialog, post, submit as send, symbol};
use super::*;
use crate::chat::capacity::Ranker;

/// The strategy, its name and what it does with a request.
const STRATEGIES: [(&str, &str, &str); 5] = [
    ("fallback", "Fallback", "Uses the first model. Moves to the next one when it fails."),
    ("round-robin", "Round robin", "Takes turns, one model per request."),
    ("smart", "Smart", "Picks a model that suits the request."),
    ("fusion", "Fusion", "Asks every model. A judge merges the answers into one."),
    ("orchestrator", "Orchestrator", "A lead model splits the work, the others do the parts, the lead writes the answer. In Agent Chat it does so at any step, and the others can read the project."),
];

fn strategy_of(settings: &Value, name: &str) -> &'static (&'static str, &'static str, &'static str) {
    let chosen = settings.at("comboStrategies").at(name).at("fallbackStrategy").text();
    STRATEGIES.iter().find(|s| s.0 == chosen).unwrap_or(&STRATEGIES[0])
}

fn combo_form(combo: &Value, settings: &Value) -> String {
    let name = combo.at("name").text();
    let saved = settings.at("comboStrategies").at(name);
    let chosen = strategy_of(settings, name).0;
    let models = combo.at("models").items().iter().map(Value::text).collect::<Vec<_>>().join("\n");
    let options: String = STRATEGIES
        .iter()
        .map(|(key, label, _)| {
            let selected = if *key == chosen { " selected" } else { "" };
            format!(r#"<option value="{key}"{selected}>{label}</option>"#)
        })
        .collect();
    let hints: String = STRATEGIES.iter().map(|(key, _, hint)| format!(r#"<p class="for-{key}">{hint}</p>"#)).collect();
    let fields = [
        input("name", "Name", "text", name).replace("<input ", "<input required "),
        model_list("models", "Models, in order", &models),
        format!(r#"<label>Strategy<select class="lg-inset" name="strategy">{options}</select></label>{hints}"#),
        format!(r#"<div class="for-orchestrator">{}</div>"#, model_input("lead", "Lead model", saved.at("leadModel").text())),
        format!(r#"<div class="for-fusion">{}</div>"#, model_input("judge", "Judge model", saved.at("judgeModel").text())),
        hidden("kind", combo.at("kind").text()),
    ]
    .concat();
    let html = if name.is_empty() {
        form("combo", "", &fields, "Create Combo")
    } else {
        form("edit-combo", combo.at("id").text(), &fields, "Save")
    };
    format!(r#"<div class="combo-form">{html}</div>"#)
}

/// How sure the smart router has to be before it changes the model of a conversation.
const POLICIES: [(&str, &str, &str); 4] = [
    ("smart", "Smart (≥80%)", "Preserves warm prompt cache across turns. Seamlessly switches models if the conversation topic shifts with high confidence (≥80%)."),
    ("strict", "Strict Lock", "Evaluates System One on turn 1, then locks that model for the entire session. Adds +0ms latency and zero extra router calls (100% prompt cache reuse)."),
    ("per-turn", "Per-Turn", "Evaluates System One independently on every prompt without session stickiness."),
    ("custom", "Custom", "Configure your own confidence threshold required to trigger a model switch."),
];
const ROUTER: &str = "oc/jev-1.13-free";

/// The policy and its threshold in percent.
fn policy_of(strategy: &Value) -> (&str, u64) {
    let old = if strategy.at("sessionSticky") == &Value::Bool(false) { "per-turn" } else { "smart" };
    let raw = strategy.at("confidenceThreshold").as_f64().filter(|n| *n > 0.0).unwrap_or(0.8);
    let percent = if raw <= 1.0 { raw * 100.0 } else { raw };
    (strategy.at("smartPolicy").non_empty().unwrap_or(old), percent.round() as u64)
}

fn router(name: &str, strategy: &Value) -> String {
    let (policy, percent) = policy_of(strategy);
    let label = match policy {
        "custom" => format!("Custom (≥{percent}%)"),
        _ => POLICIES.iter().find(|p| p.0 == policy).map_or("Smart (≥80%)", |p| p.1).to_owned(),
    };
    let choices: String = POLICIES
        .iter()
        .map(|(key, title, text)| {
            let checked = if *key == policy { " checked" } else { "" };
            format!(r#"<label class="sso-choice text-left rounded-lg border border-border bg-bg p-3 cursor-pointer"><input type="radio" name="policy" value="{key}"{checked}><span class="font-medium text-sm">{title}</span><span class="block text-xs text-text-muted mt-1">{text}</span></label>"#)
        })
        .collect();
    let own = strategy.at("routerModel").text();
    let router = if own.is_empty() { format!("Auto — {ROUTER}") } else { own.to_owned() };
    let body = post("combo-router", "", "flex flex-col gap-3", &format!(
        r#"{}{}<fieldset class="flex flex-col gap-2"><legend class="text-sm font-medium mb-2">Routing policy</legend>{choices}</fieldset><label class="flex flex-col gap-1 text-sm font-medium"><span>Switch confidence threshold (%), for Custom</span><input class="lg-inset rounded-[14px] py-2 px-3 text-sm" type="number" name="threshold" min="1" max="100" value="{percent}"></label>{}"#,
        hidden("name", name),
        model_input("router", "Router model (empty: automatic)", own).replacen(r#"list="models""#, r#"list="models-router""#, 1),
        send("primary", "md", "", "Save", "")
    ));
    format!(
        r#"<div class="mt-2 flex min-w-0 flex-wrap items-center gap-1.5"><span class="text-[11px] font-medium text-text-muted">Router</span><code class="text-[11px]">{}</code>{}{}</div>"#,
        esc(&router),
        badge("default", &lit(&label), false),
        dialog("ghost", "sm", "tune", "Policy", "Smart router", &body)
    )
}

/// Limits of a combo: the smallest context and the largest answer of its models.
fn limits(models: &[Value], all: &Value) -> String {
    let lookup: Value = all.at("combos").items().iter().fold(json!({}), |mut map, c| {
        map[c.at("name").text()] = c.at("models").clone();
        map
    });
    let short = |n: u64| match n {
        0 => "?".to_owned(),
        1_000_000.. if n.is_multiple_of(1_000_000) => format!("{}M", n / 1_000_000),
        1_000_000.. => format!("{:.1}M", n as f64 / 1e6),
        _ => format!("{}k", (n + 500) / 1000),
    };
    let Some(caps) = capabilities(models, &lookup) else { return String::new() };
    let number = |key: &str| caps.at(key).as_u64().unwrap_or(0);
    let marks: String = [("vision", "visibility", "Vision"), ("audioInput", "mic", "Audio input"), ("reasoning", "psychology", "Reasoning")]
        .iter()
        .filter(|(key, ..)| caps.at(key).truthy())
        .map(|(_, icon, title)| format!(r#"<span title="{title}">{}</span>"#, symbol(icon, "text-[12px]")))
        .collect();
    format!(r#"<div class="mt-1 flex items-center gap-2 text-[10px] text-text-muted"><span>ctx {}</span><span class="opacity-40">·</span><span>max {}</span>{marks}</div>"#, short(number("contextWindow")), short(number("maxOutput")))
}

/// `aggregateComboCapabilities`
fn capabilities(models: &[Value], lookup: &Value) -> Option<Value> {
    let names = |list: &Value| list.items().iter().map(|m| m.text().to_owned()).collect::<Vec<_>>();
    let nested = |name: &str| lookup.get(name).map(names);
    rorchestrator_providers::capabilities::aggregate_combo(&names(&Value::Array(models.to_vec())), &nested, &|_| None)
}

fn combo_card(item: &Value, all: &Value, settings: &Value) -> String {
    let (key, name) = (item.at("id").text(), item.at("name").text());
    let models = item.at("models").items();
    let saved = settings.at("comboStrategies").at(name);
    let current = strategy_of(settings, name);
    let shown: String = models.iter().take(3).map(|m| format!(r#"<code class="rounded bg-black/5 px-1.5 py-0.5 font-mono text-xs text-text-muted dark:bg-white/5">{}</code>"#, esc(m.text()))).collect();
    let more = match models.len() {
        0 => r#"<span class="text-xs text-text-muted italic">No models</span>"#.to_owned(),
        1..=3 => String::new(),
        n => format!(r#"<span class="text-[10px] text-text-muted">+{} more</span>"#, n - 3),
    };
    let first = models.first().map_or("", Value::text);
    let extra = match current.0 {
        "smart" => router(name, saved),
        "fusion" | "orchestrator" => {
            let (label, own) = if current.0 == "fusion" { ("Judge", saved.at("judgeModel")) } else { ("Lead", saved.at("leadModel")) };
            let own = own.non_empty().map_or(format!("Auto — {first}"), str::to_owned);
            format!(r#"<div class="mt-2 flex items-center gap-1.5"><span class="text-[11px] font-medium text-text-muted">{label}</span><code class="text-[11px]">{}</code></div>"#, esc(&own))
        }
        _ => String::new(),
    };
    let options: String = STRATEGIES
        .iter()
        .map(|(id, label, _)| format!(r#"<option value="{id}"{}>{label}</option>"#, if *id == current.0 { " selected" } else { "" }))
        .collect();
    let strategy = format!(
        r#"<form method="post" class="w-full sm:w-[180px]">{}{}<select name="strategy" class="lg-inset w-full rounded-[14px] py-1.5 px-3 text-xs" aria-label="{}" title="{}" data-autosubmit>{options}</select></form>"#,
        hidden("action", "combo-strategy"),
        hidden("names", name),
        lit("Strategy"),
        lit(current.2)
    );
    card(&format!(
        r#"<div class="flex min-w-0 flex-col gap-3 sm:flex-row sm:items-center sm:justify-between"><div class="flex min-w-0 flex-1 items-center gap-3"><input type="checkbox" class="h-4 w-4 shrink-0" data-select value="{}" data-id="{}" aria-label="Select {}"><div class="size-8 rounded-lg bg-primary/10 flex items-center justify-center shrink-0">{}</div><div class="min-w-0 flex-1"><code class="block truncate font-mono text-sm font-medium">{}</code><div class="mt-1 flex min-w-0 flex-wrap items-center gap-1">{shown}{more}</div>{}{extra}</div></div><div class="flex w-full items-center gap-2 sm:w-auto sm:shrink-0">{strategy}{}{}{}</div></div>"#,
        esc(name),
        esc(key),
        esc(name),
        symbol("layers", "text-primary text-[18px]"),
        esc(name),
        limits(models, all),
        copy(name, "Copy name"),
        modal(&symbol("edit", "text-[18px]"), TOOL, "Edit", &format!("{}{}", subject(name), combo_form(item, settings))),
        modal(&symbol("delete", "text-[18px]"), &format!("{TOOL} warn text-red-500"), "Delete", &format!("<p>This cannot be undone.</p>{}", form("delete-combo", key, &(hidden("confirmed", "yes") + &subject(name)), "Delete"))),
    ))
    .replacen("p-6", "p-4", 1)
    .replacen("<div ", r#"<div data-combo "#, 1)
}

/// A small button with only a picture.
const TOOL: &str = "tool-button flex items-center rounded-full p-1.5 text-text-muted hover:text-text-main cursor-pointer";

const GUIDE: &str = r#"<details class="relative mt-2 guide"><summary class="inline-flex cursor-pointer items-center gap-1 rounded-full px-2 py-1 text-xs text-text-muted hover:text-text-main"><span class="material-symbols-outlined text-[14px]" aria-hidden="true">info</span>Strategy guide</summary><dl class="absolute left-0 top-full z-50 mt-2 w-[min(22rem,calc(100vw-2rem))] rounded-[14px] border border-border bg-surface p-3 text-xs leading-relaxed flex flex-col gap-2 text-text-muted">"#;

/// What the pickers offer: every model, the decision models for the smart router, and for each
/// adapter the models that can read such input.
async fn pickers() -> String {
    let models = crate::api::models::build_models_list(&["llm"], true).await.unwrap_or_default();
    let names = || models.iter().filter_map(|m| m.at("id").non_empty()).filter(|name| !crate::chat::leftover::out_of_reach(name));
    let list = |id: &str, names: &mut dyn Iterator<Item = &str>| {
        let options: String = names.map(|name| format!(r#"<option value="{}"></option>"#, esc(name))).collect();
        format!(r#"<datalist id="models{id}">{options}</datalist>"#)
    };
    let mut html = list("", &mut names());
    for (key, ..) in CAPACITY {
        let need = [key];
        let mut able = Ranker::new(&need, None, None);
        html += &list(&format!("-{key}"), &mut names().filter(|name| able.supports(name)));
    }
    html + &model_options(&["systemone"]).await.replacen(r#"id="models""#, r#"id="models-router""#, 1)
}

pub(in crate::ui) async fn combos(c: &Context, only: Option<&str>) -> Result<String> {
    let settings = c.get("/api/settings").await?;
    let all = c.get("/api/combos").await?;
    let create = || dialog("primary", "md", "add", "Create Combo", "Create Combo", &combo_form(&Value::Null, &settings));
    let cards: Vec<String> = all
        .at("combos")
        .items()
        .iter()
        // Those of search and fetch services have a page of their own.
        .filter(|item| only.map_or_else(|| media::web_kind(item).is_none(), |id| item.at("id").eq_str(id)))
        .map(|item| combo_card(item, &all, &settings))
        .collect();
    let options = pickers().await;
    let adapter = if only.is_none() { ready::section(&all).await? + &capacity(&settings) } else { String::new() };
    if cards.is_empty() {
        // The ready-made ones come first: they need no knowledge of models.
        let hint = "Or put your own together: choose the models and what happens when one fails.";
        let create = expandable("+ Create Combo", &combo_form(&Value::Null, &settings));
        let own = panel(&empty("layers", "Your own combo", hint, &format!(r#"<div class="bar">{}</div>"#, create.replacen("action primary", "action", 1) + &presets())));
        return Ok(options + &ready::section(&all).await? + &own + &capacity(&settings));
    }
    if only.is_some() {
        return Ok(options + &format!(r#"<div class="ref">{}</div>"#, cards.concat()));
    }
    let guide: String = STRATEGIES.iter().map(|(_, label, text)| format!(r#"<div><dt class="font-semibold text-text-main">{label}</dt><dd>{text}</dd></div>"#)).collect();
    let strategies: String = STRATEGIES.iter().map(|(id, label, _)| format!(r#"<option value="{id}">{label}</option>"#)).collect();
    let bulk = format!(
        r#"<div class="combo-bulk flex min-w-0 flex-wrap items-center justify-between gap-2 rounded-lg border border-border px-3 py-2"><label class="flex cursor-pointer items-center gap-2 text-xs text-text-muted"><input type="checkbox" class="h-3.5 w-3.5" data-select-all><span data-count data-label="Select all">Select all ({})</span></label><div class="flex flex-wrap items-center gap-2" data-chosen hidden><form method="post">{}<input type="hidden" name="names" data-names><select name="strategy" class="lg-inset rounded-[14px] py-1.5 px-3 text-xs" aria-label="Set strategy" data-autosubmit><option value="">Set strategy…</option>{strategies}</select></form>{}</div></div>"#,
        cards.len(),
        hidden("action", "combo-strategy"),
        dialog("danger", "sm", "delete", "Delete", "Delete combos", &post("combo-delete", "", "flex flex-col gap-4",
            &(hidden("confirmed", "yes") + r#"<input type="hidden" name="ids" data-ids><p class="text-sm">The selected combos are deleted. This cannot be undone.</p>"# + &send("danger", "md", "delete", "Delete", ""))))
    );
    Ok(options + &format!(
        r#"<div class="ref flex min-w-0 flex-col gap-6"><div class="flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between"><div class="min-w-0"><p class="text-sm text-text-muted">Group models under one name, then pick a strategy per combo.</p>{GUIDE}{guide}</dl></details></div><div class="flex flex-wrap items-center gap-2"><input class="lg-inset h-9 rounded-full px-4 text-sm sm:w-64" type="search" placeholder="Search combos…" aria-label="Search combos" data-filter="[data-combo]">{}</div></div><div class="flex flex-col gap-3">{bulk}{}</div></div>"#,
        create(),
        cards.concat()
    ) + &adapter + &format!(r#"<div class="bar"><p>Combos named like the models of a tool, to add fallbacks behind them.</p>{}</div>"#, presets()))
}

/// Models that step in when no model of a request can read its images or audio.
const CAPACITY: [(&str, &str, &str); 2] =
    [("vision", "Vision", "images (png, jpg, webp, …)"), ("audioInput", "Audio", "audio input")];

fn capacity(settings: &Value) -> String {
    let mut rows = String::new();
    for (key, label, what) in CAPACITY {
        let entry = settings.at("capacityAdapter").at(key);
        let enabled = entry.at("enabled") != &Value::Bool(false);
        // An older version kept a plain list.
        let list = if entry.is_array() { entry } else { entry.at("models") };
        let models: Vec<&str> = list.items().iter().map(|m| m.at("model").non_empty().unwrap_or(m.text())).collect();
        let check = |name: &str, label: &str, on: bool| {
            format!(r#"<label class="check"><input type="checkbox" name="{name}"{}> {label}</label>"#, if on { " checked" } else { "" })
        };
        let fields = check("enabled", "Use it", enabled)
            + &check("roundRobin", "Take turns instead of starting with the first", entry.at("roundRobin").truthy())
            + &model_list("models", "Models, in order", &models.join("\n")).replacen("data-models", &format!(r#"data-models="models-{key}""#), 1);
        let chain: String = models.iter().map(|m| format!("<code>{}</code>", esc(m))).collect();
        let _ = write!(
            rows,
            r#"<div class="line combo-row"><div><strong>{label}</strong> <span class="tag{}">{}</span><p>{what}</p><p class="chain">{chain}</p></div>{}</div>"#,
            if enabled { " on" } else { "" },
            if enabled { "On" } else { "Off" },
            modal("Edit", "action", label, &form("capacity", key, &fields, "Save"))
        );
    }
    section("visibility", "Vision and audio adapter", &format!(
        "<p>When no model of a request can read an image or audio, it goes to one of these.</p>{rows}"
    ))
}

fn presets() -> String {
    let button = |source: &str, label: &str| {
        let text = "<p>Creates a combo for each model name of the tool, so that you can add fallbacks. Names that exist are skipped.</p>";
        modal(label, "action", label, &(text.to_owned() + &form("combo-presets", source, "", "Generate")))
    };
    button("cursor", "Cursor presets") + &button("claude", "Claude presets")
}

/// Page specific form actions. `None` hands the action to `ui::actions`.
pub(in crate::ui) async fn submit(c: &Context, action: &str, fields: &Form) -> Result<Option<Response>> {
    let f = |key: &str| fields.get(key).map(|v| v.trim()).unwrap_or_default();
    match action {
        "combo-strategy" if STRATEGIES.iter().any(|s| s.0 == f("strategy")) => {
            let mut all = c.get("/api/settings").await?.at("comboStrategies").clone();
            if !all.is_object() {
                all = json!({});
            }
            for name in f("names").lines().filter(|n| !n.is_empty()) {
                let mut own = Some(all.at(name).clone()).filter(Value::is_object).unwrap_or(json!({}));
                own.set("fallbackStrategy", f("strategy"));
                all.set(name, own);
            }
            c.json("PATCH", "/api/settings", json!({"comboStrategies": all})).await?;
        }
        "combo-router" if POLICIES.iter().any(|p| p.0 == f("policy")) => {
            let mut all = c.get("/api/settings").await?.at("comboStrategies").clone();
            let Some(own) = all.get_mut(f("name")).filter(|own| own.is_object()) else { return Err("Unknown combo".into()) };
            let percent = f("threshold").parse::<u64>().ok().filter(|n| (1..=100).contains(n)).ok_or("Enter a threshold from 1 to 100")?;
            own.set("smartPolicy", f("policy"));
            own.set("sessionSticky", f("policy") != "per-turn");
            own.set("confidenceThreshold", match f("policy") {
                "custom" => json!(percent as f64 / 100.0),
                "smart" => json!(0.8),
                _ => json!(0),
            });
            own.set("routerModel", f("router"));
            c.json("PATCH", "/api/settings", json!({"comboStrategies": all})).await?;
        }
        "combo-delete" => {
            if f("confirmed") != "yes" {
                return Err("Confirmation required".into());
            }
            for id in f("ids").lines().filter(|id| !id.is_empty()) {
                c.json("DELETE", &format!("/api/combos/{}", jsval::text::encode_uri_component(id)), Value::Null).await?;
            }
        }
        "combo-ready" => ready::make(c, f("id")).await?,
        "combo-presets" => {
            c.json("POST", "/api/combos/presets", json!({"source": f("id")})).await?;
        }
        "capacity" if CAPACITY.iter().any(|(key, ..)| *key == f("id")) => {
            let mut adapter = c.get("/api/settings").await?.at("capacityAdapter").clone();
            if !adapter.is_object() {
                adapter = json!({});
            }
            let models: Vec<Value> = f("models").lines().map(str::trim).filter(|m| !m.is_empty()).map(Value::from).collect();
            adapter.set(f("id"), json!({"enabled": f("enabled") == "on", "roundRobin": f("roundRobin") == "on", "models": models}));
            c.json("PATCH", "/api/settings", json!({"capacityAdapter": adapter})).await?;
        }
        _ => return Ok(None),
    }
    Ok(Some(Redirect::to(&c.path).into_response()))
}
