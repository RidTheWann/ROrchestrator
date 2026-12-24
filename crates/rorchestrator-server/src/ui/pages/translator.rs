//! Translation debugger (`translator/page.js`). All steps are one form, so every
//! button sends the contents along and gets the page back with the next step.
use super::kit::{submit as send, symbol};
use super::*;
use crate::api::translator::FILES;

const STEPS: [&str; 7] = [
    "Client Request",
    "Source Body",
    "OpenAI Intermediate",
    "Target Request",
    "Provider Response",
    "OpenAI Response",
    "Client Response",
];
const API: &str = "/api/translator/translate";

#[derive(Default)]
struct State {
    contents: [String; 7],
    open: [bool; 7],
    /// Provider, model and formats of the first step.
    meta: Value,
}

impl State {
    fn from(f: &Form) -> Self {
        let field = |name: String| f.get(&name).cloned().unwrap_or_default();
        State {
            // Browsers send line ends as CRLF.
            contents: std::array::from_fn(|n| field(format!("step-{}", n + 1)).replace("\r\n", "\n")),
            open: std::array::from_fn(|n| field("open".into()).split(',').any(|o| o == (n + 1).to_string())),
            meta: Value::Null,
        }
    }

    fn show(&mut self, step: usize, content: String) {
        self.contents[step] = content;
        self.open = [false; 7];
        self.open[step] = true;
    }

    fn json(&self, step: usize) -> Result<Value> {
        jsval::parse(&self.contents[step]).filter(Value::is_object).ok_or_else(|| format!("Step {} is not a JSON object", step + 1))
    }

    async fn detect(&mut self, c: &Context) {
        if let Ok(body) = self.json(0)
            && let Ok(found) = c.json("POST", API, json!({"step": 1, "body": body})).await
        {
            self.meta = found.at("result").clone();
        }
    }
}

fn meta_badges(meta: &Value) -> String {
    let mut html = String::new();
    for (label, key, color) in [
        ("src", "sourceFormat", "bg-blue-500/10 text-blue-500"),
        ("dst", "targetFormat", "bg-orange-500/10 text-orange-500"),
        ("provider", "provider", "bg-green-500/10 text-green-600 dark:text-green-400"),
        ("model", "model", "bg-purple-500/10 text-purple-500"),
    ] {
        let value = meta.at(key).text();
        let _ = write!(
            html,
            r#"<span class="inline-flex items-center gap-1 px-2 py-0.5 rounded text-xs font-mono {color}"{}><span class="opacity-70 font-sans text-[10px]">{label}:</span><span data-meta="{key}">{}</span></span>"#,
            if value.is_empty() { " hidden" } else { "" },
            esc(value)
        );
    }
    html
}

fn page(state: &State) -> String {
    let mut html = format!(
        r#"<div class="ref"><form method="post" id="translator" class="space-y-3 min-w-0"><div class="flex flex-wrap items-center justify-between gap-2"><div><h2 class="text-2xl font-bold text-text-main">Translator Debug</h2><p class="text-sm text-text-muted mt-1">Replay request flow — matches log files</p></div><div id="translator-meta" class="flex items-center gap-2 flex-wrap justify-end" data-i18n-skip>{}</div></div>"#,
        meta_badges(&state.meta)
    );
    for (n, title) in STEPS.iter().enumerate() {
        let (step, content) = (n + 1, &state.contents[n]);
        let button = |icon: &str, label: &str, action: &str, attrs: &str| {
            send("outline", "sm", icon, label, &format!(r#"name="action" value="{action}-{step}" {attrs}"#))
        };
        let mut buttons = button("folder_open", "Load", "tr-load", "")
            + &button("save", "Save", "tr-save", "")
            + &button("data_object", "Format", "tr-format", "")
            + &kit::button("outline", "sm", "content_copy", "Copy", &format!(r#"data-copy-step="{step}""#));
        buttons += &match step {
            1 => send("primary", "sm", "arrow_forward", "→ OpenAI", r#"name="action" value="tr-openai""#),
            3 => send("primary", "sm", "arrow_forward", "→ Target", r#"name="action" value="tr-target""#),
            4 => send("primary", "sm", "send", "Send", r#"name="action" value="tr-send" id="translator-send""#),
            _ => String::new(),
        };
        let count = if content.is_empty() { String::new() } else { format!("({} chars)", content.chars().count()) };
        let _ = write!(
            html,
            r#"<details class="translator-step lg-surface rounded-[18px] p-4" data-step="{step}"{}><summary class="flex flex-wrap items-center gap-2">{}<span class="text-xs font-mono text-text-muted w-4">{step}</span><h3 class="text-sm font-semibold text-text-main">{title}</h3><span class="text-xs text-text-muted font-mono" data-i18n-skip>{}</span><span class="text-xs text-green-600 dark:text-green-400" data-count data-i18n-skip>{count}</span></summary><div class="space-y-3 mt-3"><textarea class="lg-inset w-full rounded-lg p-3 font-mono text-xs" name="step-{step}" aria-label="{title}" rows="18" spellcheck="false" autocomplete="off">{}</textarea><div class="flex gap-2 flex-wrap">{buttons}</div></div></details>"#,
            if state.open[n] { " open" } else { "" },
            symbol("chevron_right", "text-[20px] text-text-muted step-arrow"),
            FILES[n],
            // A line end right after the tag would be dropped.
            format_args!("\n{}", esc(content)),
        );
    }
    html + r#"<input type="hidden" name="open" value=""></form></div>"#
}

pub(in crate::ui) fn render(_c: &Context) -> String {
    let mut state = State::default();
    state.open[0] = true;
    page(&state)
}

async fn save(c: &Context, step: usize, content: &str) -> Result<()> {
    c.json("POST", "/api/translator/save", json!({"file": FILES[step], "content": content})).await.map(|_| ())
}

fn pretty(value: &Value) -> String {
    jsval::stringify_pretty(value, 2)
}

/// Page specific form actions. `None` hands the action to `ui::actions`.
pub(in crate::ui) async fn submit(c: &Context, action: &str, f: &Form) -> Result<Option<Response>> {
    let Some(action) = action.strip_prefix("tr-") else { return Ok(None) };
    let (action, step) = action.split_once('-').unwrap_or((action, "1"));
    let step = step.parse::<usize>().ok().filter(|n| (1..=7).contains(n)).ok_or("Invalid step")? - 1;
    let mut state = State::from(f);
    match action {
        "load" => {
            let data = c.get(&format!("/api/translator/load?file={}", FILES[step])).await?;
            state.contents[step] = data.at("content").text().to_owned();
            state.open[step] = true;
        }
        "save" => {
            save(c, step, &state.contents[step]).await?;
            return Ok(Some(c.tell(&format!("<span>{}</span> {}", lit("Saved"), esc(FILES[step])), true, false)));
        }
        "format" => state.contents[step] = pretty(&jsval::parse(&state.contents[step]).ok_or("This step is not JSON")?),
        "openai" => {
            let body = state.json(0)?;
            save(c, 0, &state.contents[0]).await?;
            let source = json!({
                "timestamp": jsval::date::now_iso(),
                "headers": {},
                "body": jsval::or(body.at("body"), &body),
            });
            save(c, 1, &pretty(&source)).await?;
            let data = c.json("POST", API, json!({"step": 2, "body": body})).await?;
            state.show(2, pretty(data.at("result").at("body")));
        }
        "target" => {
            let mut body = state.json(2)?;
            save(c, 2, &state.contents[2]).await?;
            state.detect(c).await;
            let (provider, model) = (state.meta.at("provider").clone(), state.meta.at("model").clone());
            if provider.truthy() {
                body.set("provider", provider.clone());
                body.set("model", model.clone());
            }
            let data = c.json("POST", API, json!({"step": 3, "body": body})).await?;
            // With provider and model the next step can be sent on its own.
            let mut target = data.at("result").clone();
            target.set("provider", body.at("provider").clone());
            target.set("model", body.at("model").clone());
            state.show(3, pretty(&target));
        }
        "send" => {
            let target = state.json(3)?;
            save(c, 3, &state.contents[3]).await?;
            state.detect(c).await;
            let provider = jsval::or(target.at("provider"), state.meta.at("provider")).clone();
            let model = jsval::or(target.at("model"), state.meta.at("model")).clone();
            if !provider.truthy() || !model.truthy() {
                return Err("Missing provider or model. Please run step 1 first to detect them.".into());
            }
            let body = jsval::or(target.at("body"), &target);
            let res = c.call("POST", "/api/translator/send", json!({"provider": provider, "model": model, "body": body})).await;
            let status = res.status();
            let bytes = to_bytes(res.into_body(), 8 << 20).await.map_err(|_| "Response too large")?;
            let text = String::from_utf8_lossy(&bytes).into_owned();
            if !status.is_success() {
                let error = jsval::parse(&text).unwrap_or_default();
                return Err(error.at("error").non_empty().unwrap_or("Send failed").into());
            }
            save(c, 4, &text).await?;
            state.show(4, text);
        }
        _ => return Err("Unknown action".into()),
    }
    state.detect(c).await;
    Ok(Some(c.page("Translator", "Debug translation flow between formats", page(&state))))
}
