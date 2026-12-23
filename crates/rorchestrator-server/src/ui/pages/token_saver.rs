//! Token saver (`dashboard/token-saver/TokenSaverClient.js`). `ui/js/saver.js` asks Headroom how
//! it is and edits the example conversations.
use super::kit::{Field, button, card, dialog, dialog_buttons, post, submit as send, switch, symbol};
use super::*;

/// `(id, label, description)`; the last three are for readers of Chinese.
const CAVEMAN: [(&str, &str, &str); 6] = [
    ("lite", "Lite", "Drop filler, keep grammar"),
    ("full", "Full", "Drop articles, fragments OK"),
    ("ultra", "Ultra", "Telegraphic, max compression"),
    ("wenyan-lite", "文 Lite", "Classical Chinese, light compression"),
    ("wenyan", "文 Full", "Maximum 文言文 compression"),
    ("wenyan-ultra", "文 Ultra", "Extreme classical compression"),
];
const PONYTAIL: [(&str, &str, &str); 3] = [
    ("lite", "Lite", "Build asked, name lazier option"),
    ("full", "Full", "Stdlib and native first"),
    ("ultra", "Ultra", "YAGNI extremist, deletion first"),
];

fn on_off(name: &str, title: &str, on: bool) -> String {
    let fields = hidden("action", "settings") + &hidden("name", name) + &hidden("value", if on { "false" } else { "true" });
    switch(title, on, false, &fields)
}

/// One saver: its name with a link to the project, what it does, and its controls.
fn row(title: &str, link: (&str, &str), text: &str, more: &str, controls: &str) -> String {
    let (url, name) = link;
    let link = if url.is_empty() {
        String::new()
    } else {
        format!(r#" <a href="{url}" target="_blank" rel="noopener noreferrer" class="text-xs font-normal text-primary underline hover:opacity-80">({name})</a>"#)
    };
    format!(
        r#"<div class="saver flex items-center justify-between gap-4 flex-wrap"><div class="min-w-0 flex-1"><p class="font-medium">{}{link}{more}</p><p class="text-sm text-text-muted">{}</p></div><div class="flex items-center gap-3 shrink-0 flex-wrap justify-end">{controls}</div></div>"#,
        lit(title),
        lit(text)
    )
}

fn levels(name: &str, title: &str, list: &[(&str, &str, &str)], selected: &str) -> String {
    let mut options = String::new();
    for (id, label, text) in list {
        let checked = if *id == selected { " checked" } else { "" };
        let _ = write!(options, r#"<label class="level" title="{}"><input type="radio" name="value" value="{id}"{checked} data-autosubmit>{label}</label>"#, lit(text));
    }
    let now = list.iter().find(|l| l.0 == selected).map_or("", |l| l.2);
    format!(
        r#"<form method="post" class="flex flex-col items-end gap-1">{}{}<div role="radiogroup" aria-label="{}" class="flex items-center gap-1.5 flex-wrap justify-end">{options}</div><p class="text-xs text-primary">{}</p></form>"#,
        hidden("action", "saver-level"),
        hidden("name", name),
        lit(title),
        lit(now)
    )
}

fn preset_form(preset: &Value) -> String {
    let name = preset.at("name").text();
    let pairs = preset.get("pairs").map_or("[]".into(), jsval::stringify);
    let end = if name.is_empty() { "Save and activate" } else { "Save" };
    post("preset-save", "", "flex flex-col gap-3", &format!(
        r#"{}{}{}<div class="flex flex-col gap-3" data-pairs><input type="hidden" name="pairs" value="{}"></div><p class="text-xs text-text-muted">The active preset is sent to AI providers. Do not include secrets.</p>{}"#,
        hidden("was", name),
        Field { name: "name", label: "Preset name", value: name, attrs: "required", ..Default::default() }.html(),
        Field { name: "system", label: "System prompt (optional)", kind: "textarea", value: preset.at("system").text(), placeholder: "e.g. Prefer editing existing files over creating new ones.", attrs: r#"rows="3""#, ..Default::default() }.html(),
        esc(&pairs),
        dialog_buttons("", end)
    ))
}

fn presets(s: &Value) -> String {
    let on = s.at("customPromptEnabled").truthy();
    let mut html = row(
        "Custom prompt presets",
        ("", ""),
        "Add a system prompt and example conversations before the original messages.",
        "",
        &on_off("customPromptEnabled", "Custom prompt presets", on),
    );
    if !on {
        return html;
    }
    let config = s.at("customPromptConfig");
    let active = config.at("active").text();
    let current = config.at("presets").items().iter().find(|p| p.at("name").eq_str(active));
    let chosen = match current {
        None => r#"<span class="text-sm text-text-muted flex-1">No presets yet</span>"#.to_owned(),
        Some(preset) => {
            let options: String = config.at("presets").items().iter().map(|p| {
                let name = p.at("name").text();
                format!(r#"<option value="{0}"{1}>{0}</option>"#, esc(name), if name == active { " selected" } else { "" })
            }).collect();
            let field = hidden("name", active);
            format!(
                r#"<form method="post" class="flex min-w-0 flex-1 items-center gap-3">{}<label class="flex min-w-0 flex-1 items-center gap-3 text-sm text-text-muted"><span class="shrink-0">Active preset</span><select name="name" class="lg-inset min-w-0 flex-1 rounded-[14px] py-2 px-3 text-sm truncate" data-autosubmit>{options}</select></label></form>{}{}{}"#,
                hidden("action", "preset-use"),
                dialog("secondary", "sm", "edit", "Edit", "Edit preset", &preset_form(preset)),
                post("preset-copy", "", "inline-flex", &(field.clone() + &send("ghost", "sm", "content_copy", "Duplicate", ""))),
                dialog("ghost", "sm", "delete", "Delete", "Delete preset", &post("preset-delete", "", "flex flex-col gap-4",
                    &(field + &hidden("confirmed", "yes") + &subject(active) + "<p class=\"text-sm\">Delete this preset and all its message pairs? The first remaining preset will become active.</p>" + &dialog_buttons("delete", "Delete"))))
            )
        }
    };
    html += &format!(r#"<div class="flex flex-wrap items-center gap-2">{chosen}{}</div>"#, dialog("primary", "sm", "add", "New preset", "New preset", &preset_form(&Value::Null)));
    html
}

fn headroom(s: &Value) -> String {
    let install = r#"pip install "headroom-ai[proxy]""#;
    let service = |command: &str, label: &str, variant: &str| {
        post("headroom", command, "", &send(variant, "md", "", label, "")).replacen("<form ", &format!("<form data-when=\"{command}\" hidden "), 1)
    };
    let body = format!(
        r#"<div class="flex flex-col gap-4"><p class="text-sm text-text-muted">Headroom compresses prompts on a local service before they go to the model. If it does not answer, requests are sent as they are.</p>
<div class="flex items-center justify-between text-sm"><span>Status</span><span data-headroom-state>Checking…</span></div>{}
<p class="text-sm text-text-muted" data-when="external" hidden>Start Headroom separately at the configured URL, then recheck.</p>
<p class="text-sm" data-when="python" hidden>Python ≥ 3.10 required for local managed mode. Install Python first, or use an external proxy URL.</p>
<div data-when="install" hidden class="flex flex-col gap-1"><p class="text-sm font-medium">Install then click Start:</p><div class="flex items-center gap-2"><code class="flex-1 rounded lg-inset p-2 text-xs overflow-x-auto">{}</code>{}</div><p class="text-xs text-text-muted">If pip reports an externally managed Python environment, install with pipx.</p></div>
{}{}<div class="grid grid-cols-2 gap-2">{}{}</div></div>"#,
        post("saver-headroom", "", "flex flex-col gap-4", &format!(
            "{}{}{}",
            Field { name: "headroomUrl", label: "Proxy URL", value: s.at("headroomUrl").text(), placeholder: "http://localhost:8787", hint: "Use a local proxy for Start/Stop, or an external Docker sidecar like http://headroom:8787.", ..Default::default() }.html(),
            Field { name: "headroomTimeoutMs", label: "Timeout (ms)", kind: "number", value: &s.at("headroomTimeoutMs").as_u64().unwrap_or(3000).to_string(), hint: "Request timeout in milliseconds. Defaults to 3000 ms.", attrs: r#"min="1""#, ..Default::default() }.html(),
            send("primary", "md", "", "Save", "")
        )),
        esc(install),
        copy(install, "Copy"),
        service("start", "Start Headroom", "primary"),
        service("stop", "Stop Headroom", "outline"),
        button("ghost", "md", "refresh", "Recheck", "data-headroom-check"),
        button("primary", "md", "", "Done", "data-close")
    );
    let more = format!(
        r#" <span class="text-xs px-2 py-0.5 rounded font-normal bg-warning/15 text-warning" data-headroom-state>Checking…</span> {}"#,
        modal("Setup", "text-xs text-primary underline hover:opacity-80", "Headroom", &body)
    );
    row(
        "Compress context",
        ("https://github.com/chopratejas/headroom", "Headroom"),
        "Compress prompts via /v1/compress before routing to the model",
        &more,
        &on_off("headroomEnabled", "Compress context", s.at("headroomEnabled").truthy()),
    ) + &format!(
        r#"<div data-headroom-extras data-code="{}" data-ml="{}" hidden class="ml-1 pl-3 border-l-2 border-border"></div>"#,
        s.at("headroomCodeAware").truthy(),
        s.at("headroomKompress") != &Value::Bool(false)
    )
}

pub(in crate::ui) async fn render(c: &Context) -> Result<String> {
    let s = c.get("/api/settings").await?;
    let on = |key: &str| s.at(key).truthy();
    let level = |key: &str| s.at(key).non_empty().unwrap_or("full").to_owned();
    let (caveman, ponytail) = (level("cavemanLevel"), level("ponytailLevel"));
    let chinese = c.language().starts_with("zh") || caveman.starts_with("wenyan");
    let mut controls = [String::new(), String::new()];
    if on("cavemanEnabled") {
        controls[0] = levels("cavemanLevel", "Caveman level", &CAVEMAN[..if chinese { 6 } else { 3 }], &caveman);
    }
    if on("ponytailEnabled") {
        controls[1] = levels("ponytailLevel", "Ponytail level", &PONYTAIL, &ponytail);
    }
    let rows = [
        row("Compress tool output", ("https://github.com/rtk-ai/rtk", "RTK"), "git/grep/ls/tree/logs → 60-90% fewer input tokens", "",
            &on_off("rtkEnabled", "Compress tool output", on("rtkEnabled"))),
        headroom(&s),
        row("Compress LLM output", ("https://github.com/JuliusBrussee/caveman", "Caveman"), "Terse-style system prompt → ~65% fewer output tokens (up to 87%)", "",
            &(controls[0].clone() + &on_off("cavemanEnabled", "Compress LLM output", on("cavemanEnabled")))),
        row("Lazy senior dev", ("https://github.com/DietrichGebert/ponytail", "Ponytail"), "Bias the model toward minimal code: YAGNI, reuse stdlib, deletion over addition", "",
            &(controls[1].clone() + &on_off("ponytailEnabled", "Lazy senior dev", on("ponytailEnabled")))),
        presets(&s),
        row("REA allow", ("https://github.com/morluto/rea", "morluto/rea"),
            "Replaces the built-in security-policy paragraphs with REA reverse-engineering guidance and injects it into requests that carry none", "",
            &on_off("reaAllowEnabled", "REA allow", on("reaAllowEnabled"))),
        row("Compress prompts as images", ("https://www.npmjs.com/package/pxpipe-proxy", "PXPIPE"),
            "Dense pages for the system prompt, tools, older turns and long results. Claude Fable 5 and Opus 5.5.",
            r#" <a class="text-xs font-normal text-primary underline hover:opacity-80" href="/dashboard/pxpipe">Statistics and settings</a>"#,
            &on_off("pxpipeEnabled", "Compress prompts as images", on("pxpipeEnabled"))),
    ];
    let rows: String = rows.iter().map(|r| format!(r#"<section class="py-4 border-t border-border space-y-3">{r}</section>"#)).collect();
    Ok(format!(
        r#"<div class="ref">{}</div>"#,
        card(&format!(r#"<h2 class="text-lg font-semibold flex items-center gap-2 mb-4">{} Token Saver</h2>{rows}"#, symbol("bolt", "text-primary")))
    ))
}

/// Page specific form actions. `None` hands the action to `ui::actions`.
pub(in crate::ui) async fn submit(c: &Context, action: &str, fields: &Form) -> Result<Option<Response>> {
    let f = |key: &str| fields.get(key).map(|v| v.trim()).unwrap_or_default();
    let known = |list: &[(&str, &str, &str)]| list.iter().any(|l| l.0 == f("value"));
    let change = match action {
        "settings" if f("name") == "customPromptEnabled" => json!({"customPromptEnabled": f("value") == "true"}),
        "saver-level" => match f("name") {
            key @ "cavemanLevel" if known(&CAVEMAN) => json!({key: f("value")}),
            key @ "ponytailLevel" if known(&PONYTAIL) => json!({key: f("value")}),
            _ => return Err("Invalid setting".into()),
        },
        "saver-headroom" => {
            let limit = f("headroomTimeoutMs").parse::<u64>().ok().filter(|n| *n > 0).unwrap_or(3000);
            json!({"headroomUrl": f("headroomUrl"), "headroomTimeoutMs": limit})
        }
        "preset-save" | "preset-use" | "preset-copy" | "preset-delete" => presets_after(c, action, fields).await?,
        _ => return Ok(None),
    };
    if action == "preset-delete" && f("confirmed") != "yes" {
        return Err("Confirmation required".into());
    }
    c.json("PATCH", "/api/settings", change).await?;
    Ok(Some(Redirect::to(&c.path).into_response()))
}

async fn presets_after(c: &Context, action: &str, fields: &Form) -> Result<Value> {
    let f = |key: &str| fields.get(key).map(|v| v.trim()).unwrap_or_default();
    let saved = c.get("/api/settings").await?;
    let config = saved.at("customPromptConfig");
    let mut active = config.at("active").text().to_owned();
    let mut presets = config.at("presets").items().to_vec();
    let name = f("name");
    match action {
        "preset-use" => active = name.to_owned(),
        "preset-delete" => presets.retain(|p| !p.at("name").eq_str(name)),
        "preset-copy" => {
            let mut copy = presets.iter().find(|p| p.at("name").eq_str(name)).cloned().ok_or("Unknown preset")?;
            let free = (2..).map(|n| format!("{name} ({n})")).find(|new| !presets.iter().any(|p| p.at("name").eq_str(new)));
            active = free.unwrap_or_default();
            copy["name"] = active.as_str().into();
            presets.push(copy);
        }
        _ => {
            let pairs = if f("pairs").is_empty() { json!([]) } else { jsval::parse(f("pairs")).filter(Value::is_array).ok_or("Invalid message pairs")? };
            let preset = json!({"name": name, "system": f("system"), "pairs": pairs});
            match presets.iter_mut().find(|p| !f("was").is_empty() && p.at("name").eq_str(f("was"))) {
                Some(old) => *old = preset,
                None => presets.push(preset),
            }
            active = name.to_owned();
        }
    }
    if !presets.iter().any(|p| p.at("name").eq_str(&active)) {
        active = presets.first().map(|p| p.at("name").text().to_owned()).unwrap_or_default();
    }
    Ok(json!({"customPromptConfig": {"active": active, "presets": presets}}))
}
