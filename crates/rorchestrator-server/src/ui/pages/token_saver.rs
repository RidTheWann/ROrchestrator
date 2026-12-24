//! Token saver (`dashboard/token-saver/TokenSaverClient.js`). `ui/js/saver.js` asks Headroom how
//! it is and edits the example conversations. The presets and the two views are our own.
use super::kit::{Field, badge, button, card, dialog, dialog_buttons, post, submit as send, switch, symbol};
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

/// How much to save, from nothing to everything. A level of `None` leaves that saver off.
struct Preset {
    id: &'static str,
    label: &'static str,
    text: &'static str,
    rtk: bool,
    headroom: bool,
    caveman: Option<&'static str>,
    ponytail: Option<&'static str>,
    pxpipe: bool,
}

const PRESETS: [Preset; 5] = [
    Preset {
        id: "off",
        label: "Off",
        text: "Nothing is shortened. To compare, or when an answer looks wrong.",
        rtk: false, headroom: false, caveman: None, ponytail: None, pxpipe: false,
    },
    Preset {
        id: "essential",
        label: "Essential",
        text: "Shortens what tools such as git, grep and logs print. Answers stay as they are.",
        rtk: true, headroom: false, caveman: None, ponytail: None, pxpipe: false,
    },
    Preset {
        id: "balanced",
        label: "Balanced",
        text: "For everyday coding. Answers without filler, and simple code. Sentences stay complete.",
        rtk: true, headroom: false, caveman: Some("lite"), ponytail: Some("lite"), pxpipe: false,
    },
    Preset {
        id: "strong",
        label: "Strong",
        text: "For long sessions and large projects. Answers become short fragments.",
        rtk: true, headroom: true, caveman: Some("full"), ponytail: Some("full"), pxpipe: false,
    },
    Preset {
        id: "maximum",
        label: "Maximum",
        text: "Everything at the highest level. Small details can get lost.",
        rtk: true, headroom: true, caveman: Some("ultra"), ponytail: Some("ultra"), pxpipe: true,
    },
];

impl Preset {
    /// The settings it writes. A saver that is off keeps its level for later.
    fn settings(&self) -> Value {
        let mut all = json!({
            "rtkEnabled": self.rtk,
            "headroomEnabled": self.headroom,
            "cavemanEnabled": self.caveman.is_some(),
            "ponytailEnabled": self.ponytail.is_some(),
            "pxpipeEnabled": self.pxpipe,
        });
        for (key, level) in [("cavemanLevel", self.caveman), ("ponytailLevel", self.ponytail)] {
            if let Some(level) = level {
                all.set(key, level);
            }
        }
        all
    }

    fn is_chosen(&self, s: &Value) -> bool {
        let same = |key: &str, on: bool| s.at(key).truthy() == on;
        let at = |key: &str, wanted: Option<&str>| wanted.is_none_or(|wanted| level(s, key) == wanted);
        same("rtkEnabled", self.rtk)
            && same("headroomEnabled", self.headroom)
            && same("pxpipeEnabled", self.pxpipe)
            && same("cavemanEnabled", self.caveman.is_some())
            && same("ponytailEnabled", self.ponytail.is_some())
            && at("cavemanLevel", self.caveman)
            && at("ponytailLevel", self.ponytail)
    }
}

fn level<'a>(s: &'a Value, key: &str) -> &'a str {
    s.at(key).non_empty().unwrap_or("full")
}

/// What is saved, in plain words, and the project that does it.
const SAVERS: [(&str, &str, &str, &str, &str); 5] = [
    ("rtkEnabled", "", "Output of tools", "RTK", "https://github.com/rtk-ai/rtk"),
    ("headroomEnabled", "", "The conversation", "Headroom", "https://github.com/headroomlabs-ai/headroom"),
    ("cavemanEnabled", "cavemanLevel", "Short answers", "Caveman", "https://github.com/JuliusBrussee/caveman"),
    ("ponytailEnabled", "ponytailLevel", "Simple code", "Ponytail", "https://github.com/DietrichGebert/ponytail"),
    ("pxpipeEnabled", "", "Text as images, for Claude", "PXPIPE", "https://github.com/teamchong/pxpipe"),
];

/// The name of the level that `s` has for a saver with levels.
fn level_label(s: &Value, key: &str) -> &'static str {
    CAVEMAN.iter().chain(&PONYTAIL).find(|l| l.0 == level(s, key)).map_or("", |l| l.1)
}

/// The simple view: one choice for all savers, side by side.
fn basic(c: &Context, s: &Value) -> String {
    let chosen = PRESETS.iter().position(|p| p.is_chosen(s));
    let cell = |tag: &str, n: usize, body: &str| {
        let class = if chosen == Some(n) { r#" class="on""# } else { "" };
        format!("<{tag}{class}>{body}</{}>", tag.split(' ').next().unwrap_or_default())
    };
    let columns = |make: &dyn Fn(usize, &Preset) -> String| PRESETS.iter().enumerate().map(|(n, p)| make(n, p)).collect::<String>();
    let head = columns(&|n, p| {
        let mark = if p.id == "essential" { badge("default", "Default", false) } else { String::new() };
        let on = chosen == Some(n);
        cell(r#"th scope="col""#, n, &format!(
            r#"<b>{}</b>{mark}<button type="submit" name="value" value="{}" aria-pressed="{on}" aria-label="{0}"{}>{}</button>"#,
            lit(p.label),
            p.id,
            if p.headroom { " data-needs-headroom" } else { "" },
            if on { symbol("check", "") + "<span>In use</span>" } else { "<span>Use</span>".into() }
        ))
    });
    let mut rows = format!(r#"<tr class="about"><th scope="row">{}</th>{}</tr>"#, lit("What you get"), columns(&|n, p| cell("td", n, &lit(p.text))));
    for (key, level_key, what, project, url) in SAVERS {
        let cells = columns(&|n, p| {
            let settings = p.settings();
            cell("td", n, &match (settings.at(key).truthy(), level_key) {
                (false, _) => r#"<i class="no" title="Off"></i>"#.to_owned(),
                (true, "") => format!(r#"<i class="yes" title="On">{}</i>"#, symbol("check", "")),
                (true, level_key) => format!("<b>{}</b>", esc(level_label(&settings, level_key))),
            })
        });
        let _ = write!(rows, r#"<tr><th scope="row">{} <a href="{url}" target="_blank" rel="noopener noreferrer">{project}</a></th>{cells}</tr>"#, lit(what));
    }
    let own = if chosen.is_none() {
        let on: Vec<String> = SAVERS.iter().filter(|v| s.at(v.0).truthy())
            .map(|(_, level_key, _, project, _)| if level_key.is_empty() { (*project).into() } else { format!("{project} {}", level_label(s, level_key)) }).collect();
        format!(
            r#"<p class="notice" data-saver-custom><span>{}</span> <b>{}</b></p>"#,
            lit("You use a mix of your own. A preset replaces it."),
            esc(&on.join(", "))
        )
    } else {
        String::new()
    };
    // Only a preset that uses Headroom has to ask how it is.
    let service = if s.at("headroomEnabled").truthy() {
        format!(
            r#"<div data-headroom class="saver-service"><p>Headroom {STATE}</p>{}<p data-when="external" hidden>Start Headroom separately at the configured URL, then recheck.</p><div data-headroom-setup hidden></div></div>"#,
            headroom_page(c)
        )
    } else {
        String::new()
    };
    let others: Vec<String> = [("customPromptEnabled", "Custom prompt presets"), ("reaAllowEnabled", "REA allow")]
        .iter().filter(|(key, _)| s.at(key).truthy()).map(|(_, title)| format!("<span>{}</span>", lit(title))).collect();
    let others = if others.is_empty() {
        String::new()
    } else {
        format!(r#"<p class="saver-others"><span>Also on, under Advanced:</span> {}</p>"#, others.join(", "))
    };
    format!(
        r#"{own}<form method="post" class="saver-presets">{}<table class="saver-table"><thead><tr><td></td>{head}</tr></thead><tbody>{rows}</tbody></table></form>{service}{others}"#,
        hidden("action", "saver-preset")
    )
}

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

/// The page of Headroom itself, for people at this computer: `api/system` answers nobody else.
fn headroom_page(c: &Context) -> String {
    if !c.local {
        return String::new();
    }
    format!(
        r#"<a data-when="page" hidden class="text-sm text-primary underline" href="/api/headroom/proxy/dashboard" target="_blank" rel="noopener noreferrer">{}</a>"#,
        lit("Open the page of Headroom")
    )
}

/// `ui/js/saver.js` writes here how Headroom is.
const STATE: &str = r#"<span class="text-xs px-2 py-0.5 rounded font-normal bg-warning/15 text-warning" data-headroom-state>Checking…</span>"#;

fn headroom(c: &Context, s: &Value) -> String {
    let install = r#"pip install "headroom-ai[proxy]""#;
    let service = |command: &str, label: &str, variant: &str| {
        post("headroom", command, "", &send(variant, "md", "", label, "")).replacen("<form ", &format!("<form data-when=\"{command}\" hidden "), 1)
    };
    let body = format!(
        r#"<div class="flex flex-col gap-4"><p class="text-sm text-text-muted">Headroom compresses prompts on a local service before they go to the model. If it does not answer, requests are sent as they are.</p>
<div class="flex items-center justify-between text-sm"><span>Status</span><span data-headroom-state>Checking…</span></div>{}{}
<p class="text-sm text-text-muted" data-when="external" hidden>Start Headroom separately at the configured URL, then recheck.</p>
<div data-headroom-setup hidden></div>
<div data-when="install" hidden class="flex flex-col gap-1"><p class="text-xs text-text-muted">Or install it yourself:</p><div class="flex items-center gap-2"><code class="flex-1 rounded lg-inset p-2 text-xs overflow-x-auto">{}</code>{}</div></div>
{}<div class="grid grid-cols-2 gap-2">{}{}</div></div>"#,
        headroom_page(c),
        post("saver-headroom", "", "flex flex-col gap-4", &format!(
            "{}{}{}",
            Field { name: "headroomUrl", label: "Proxy URL", value: s.at("headroomUrl").text(), placeholder: "http://localhost:8787", hint: "Use a local proxy for Start/Stop, or an external Docker sidecar like http://headroom:8787.", ..Default::default() }.html(),
            Field { name: "headroomTimeoutMs", label: "Timeout (ms)", kind: "number", value: &s.at("headroomTimeoutMs").as_u64().unwrap_or(3000).to_string(), hint: "Request timeout in milliseconds. Defaults to 3000 ms.", attrs: r#"min="1""#, ..Default::default() }.html(),
            send("primary", "md", "", "Save", "")
        )),
        esc(install),
        copy(install, "Copy"),
        service("stop", "Stop Headroom", "outline"),
        button("ghost", "md", "refresh", "Recheck", "data-headroom-check"),
        button("primary", "md", "", "Done", "data-close")
    );
    let more = format!(
        " {STATE} {}",
        modal("Setup", "text-xs text-primary underline hover:opacity-80", "Headroom", &body)
    );
    r#"<div data-headroom class="space-y-3">"#.to_owned() + &row(
        "Compress context",
        ("https://github.com/headroomlabs-ai/headroom", "Headroom"),
        "Compress prompts via /v1/compress before routing to the model",
        &more,
        &on_off("headroomEnabled", "Compress context", s.at("headroomEnabled").truthy()),
    ) + &format!(
        r#"<div data-headroom-setup hidden></div><div data-headroom-extras data-code="{}" data-ml="{}" hidden class="ml-1 pl-3 border-l-2 border-border"></div></div>"#,
        s.at("headroomCodeAware").truthy(),
        s.at("headroomKompress") != &Value::Bool(false)
    )
}

/// The cookie that remembers the view.
const VIEW: &str = "saver_view";

pub(in crate::ui) async fn render(c: &Context) -> Result<String> {
    let s = c.get("/api/settings").await?;
    let is_advanced = auth::cookie(&c.headers, VIEW).as_deref() == Some("advanced");
    let views: String = [("basic", "Basic", !is_advanced), ("advanced", "Advanced", is_advanced)].iter()
        .map(|(id, label, on)| format!(r#"<button type="submit" name="value" value="{id}" aria-pressed="{on}">{label}</button>"#)).collect();
    let view = format!(
        r#"<form method="post" class="saver-view" role="group" aria-label="View">{}{views}</form>"#,
        hidden("action", "saver-view")
    );
    Ok(if is_advanced {
        format!(r#"{view}<div class="ref">{}</div>"#, card(&advanced(c, &s)))
    } else {
        format!(r#"{view}<section class="lg-surface">{}</section>"#, basic(c, &s))
    })
}

/// Every saver with its own switch, as in 9Router.
fn advanced(c: &Context, s: &Value) -> String {
    let on = |key: &str| s.at(key).truthy();
    let (caveman, ponytail) = (level(s, "cavemanLevel"), level(s, "ponytailLevel"));
    let chinese = c.language().starts_with("zh") || caveman.starts_with("wenyan");
    let mut controls = [String::new(), String::new()];
    if on("cavemanEnabled") {
        controls[0] = levels("cavemanLevel", "Caveman level", &CAVEMAN[..if chinese { 6 } else { 3 }], caveman);
    }
    if on("ponytailEnabled") {
        controls[1] = levels("ponytailLevel", "Ponytail level", &PONYTAIL, ponytail);
    }
    let rows = [
        row("Compress tool output", ("https://github.com/rtk-ai/rtk", "RTK"), "git/grep/ls/tree/logs → 60-90% fewer input tokens", "",
            &on_off("rtkEnabled", "Compress tool output", on("rtkEnabled"))),
        headroom(c, s),
        row("Compress LLM output", ("https://github.com/JuliusBrussee/caveman", "Caveman"), "Terse-style system prompt → ~65% fewer output tokens (up to 87%)", "",
            &(controls[0].clone() + &on_off("cavemanEnabled", "Compress LLM output", on("cavemanEnabled")))),
        row("Lazy senior dev", ("https://github.com/DietrichGebert/ponytail", "Ponytail"), "Bias the model toward minimal code: YAGNI, reuse stdlib, deletion over addition", "",
            &(controls[1].clone() + &on_off("ponytailEnabled", "Lazy senior dev", on("ponytailEnabled")))),
        presets(s),
        row("REA allow", ("https://github.com/morluto/rea", "morluto/rea"),
            "Replaces the built-in security-policy paragraphs with REA reverse-engineering guidance and injects it into requests that carry none", "",
            &on_off("reaAllowEnabled", "REA allow", on("reaAllowEnabled"))),
        row("Compress prompts as images", ("https://github.com/teamchong/pxpipe", "PXPIPE"),
            "Dense pages for the system prompt, tools, older turns and long results. Claude Fable 5 and Opus 5.5.",
            r#" <a class="text-xs font-normal text-primary underline hover:opacity-80" href="/dashboard/pxpipe">Statistics and settings</a>"#,
            &on_off("pxpipeEnabled", "Compress prompts as images", on("pxpipeEnabled"))),
    ];
    rows.iter().map(|r| format!(r#"<section class="saver-row space-y-3">{r}</section>"#)).collect()
}

/// Page specific form actions. `None` hands the action to `ui::actions`.
pub(in crate::ui) async fn submit(c: &Context, action: &str, fields: &Form) -> Result<Option<Response>> {
    let f = |key: &str| fields.get(key).map(|v| v.trim()).unwrap_or_default();
    let known = |list: &[(&str, &str, &str)]| list.iter().any(|l| l.0 == f("value"));
    let change = match action {
        "saver-view" => {
            if !matches!(f("value"), "basic" | "advanced") {
                return Err("Invalid setting".into());
            }
            let mut res = Redirect::to(&c.path).into_response();
            auth::set_cookie(&mut res, VIEW, f("value"), 31_536_000, jsval::env::now_ms(), auth::wants_secure_cookie(&c.headers));
            return Ok(Some(res));
        }
        "saver-preset" => PRESETS.iter().find(|p| p.id == f("value")).ok_or("Unknown preset")?.settings(),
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
