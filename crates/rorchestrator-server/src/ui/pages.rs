//! Dashboard pages corresponding to src/app/(dashboard)/dashboard.
pub(super) mod account;
pub(super) mod chat;
pub(super) mod combos;
pub(super) mod connections;
pub(super) mod console;
pub(super) mod endpoint;
pub(super) mod kit;
pub(super) mod media;
pub(super) mod mitm;
pub(super) mod pools;
pub(super) mod profile;
pub(super) mod provider;
pub(super) mod providers;
pub(super) mod quota;
pub(crate) mod ready;
mod start;
pub(super) mod reports;
pub(super) mod skills;
pub(super) mod token_saver;
pub(super) mod tools;
pub(super) mod translator;
use super::*;
use crate::api::manage::providers::{ai_provider, ai_providers, display_name};
use std::fmt::Write;

/// Kind, name, icon and endpoint (`MEDIA_PROVIDER_KINDS`).
pub(super) const MEDIA: [(&str, &str, &str, &str); 10] = [
    ("embedding", "Embedding", "data_array", "/v1/embeddings"),
    ("image", "Text to Image", "brush", "/v1/images/generations"),
    ("imageToText", "Image to Text", "image_search", "/v1/images/understanding"),
    ("tts", "Text To Speech", "record_voice_over", "/v1/audio/speech"),
    ("stt", "Speech To Text", "mic", "/v1/audio/transcriptions"),
    ("webSearch", "Web Search", "travel_explore", "/v1/search"),
    ("webFetch", "Web Fetch", "language", "/v1/web/fetch"),
    ("video", "Video", "movie", "/v1/videos/generations"),
    ("music", "Music", "music_note", "/v1/audio/music"),
    ("systemone", "System One", "psychology", "/v1/systemone"),
];

fn icon(name: &str) -> String {
    format!(
        r#"<span class="material-symbols-outlined text-primary" aria-hidden="true">{name}</span>"#
    )
}
fn section(symbol: &str, label: &str, content: &str) -> String {
    format!(
        r#"<section class="lg-surface lg-pane"><h2>{} {}</h2>{content}</section>"#,
        icon(symbol),
        lit(label)
    )
}
fn hidden(key: &str, value: &str) -> String {
    format!(
        r#"<input type="hidden" name="{key}" value="{}">"#,
        esc(value)
    )
}
fn input(name: &str, label: &str, ty: &str, value: &str) -> String {
    format!(
        r#"<label>{}<input class="lg-inset" type="{ty}" name="{name}" value="{}"></label>"#,
        lit(label),
        esc(value)
    )
}
fn text(name: &str, label: &str) -> String {
    input(name, label, "text", "")
}
fn password(name: &str, label: &str) -> String {
    input(name, label, "password", "")
}
fn area(name: &str, label: &str, value: &str) -> String {
    format!(
        r#"<label>{label}<textarea class="lg-inset" name="{name}">{}</textarea></label>"#,
        esc(value)
    )
}
fn select(name: &str, label: &str, options: &[&str], selected: &str) -> String {
    let options = options
        .iter()
        .map(|v| {
            format!(
                "<option {}>{}</option>",
                if *v == selected { "selected" } else { "" },
                esc(v)
            )
        })
        .collect::<String>();
    format!(r#"<label>{label}<select class="lg-inset" name="{name}">{options}</select></label>"#)
}
/// A choice with a label for each value.
fn choice(name: &str, label: &str, options: &[(&str, &str)], selected: &str) -> String {
    let mut html = format!(r#"<label>{}<select class="lg-inset" name="{name}">"#, lit(label));
    for (value, label) in options {
        let mark = if *value == selected { " selected" } else { "" };
        let _ = write!(html, r#"<option value="{value}"{mark}>{}</option>"#, lit(label));
    }
    html + "</select></label>"
}
pub(super) fn form(action: &str, target: &str, fields: &str, label: &str) -> String {
    format!(
        r#"<form method="post" class="fields">{}{}{fields}<button type="submit">{}</button></form>"#,
        hidden("action", action),
        hidden("id", target),
        lit(label)
    )
}
/// The same words on the button that opens the question and on the one that answers it.
fn confirm(action: &str, target: &str, label: &str, more: &str) -> String {
    let fields = hidden("confirmed", "yes") + more;
    let body = format!("<p>This cannot be undone.</p>{}", form(action, target, &fields, label));
    modal(&lit(label), "action warn", label, &body)
}
fn toggle(settings: &Value, name: &str, label: &str) -> String {
    let on = settings.at(name).truthy();
    let fields = hidden("action", "settings")
        + &hidden("name", name)
        + &hidden("value", if on { "false" } else { "true" });
    format!(
        r#"<form method="post" class="line"><label for="switch-{name}">{label}</label>{fields}<button id="switch-{name}" aria-label="{label}" type="submit" role="switch" aria-checked="{on}"></button></form>"#
    )
}
/// What a question of [`confirm`] is about.
fn subject(name: &str) -> String {
    format!(r#"<p class="subject">{}</p>"#, esc(name))
}
/// A button that opens a form in a dialog. A leading `+` marks the main action of a page.
fn expandable(label: &str, fields: &str) -> String {
    match label.strip_prefix("+ ") {
        Some(label) => {
            let button = format!(r#"<span class="material-symbols-outlined">add</span>{}"#, lit(label));
            modal(&button, "action primary", label, fields)
        }
        None => modal(&lit(label), "action", label, fields),
    }
}
/// A row of a list that opens in place.
fn fold(label: &str, content: &str) -> String {
    format!("<details><summary>{}</summary>{content}</details>", lit(label))
}
/// A surface whose name is already in the header.
fn panel(content: &str) -> String {
    format!(r#"<section class="lg-surface lg-pane">{content}</section>"#)
}
/// An empty list, with what to do about it.
fn empty(symbol: &str, title: &str, hint: &str, action: &str) -> String {
    format!(
        r#"<div class="empty">{}<strong>{}</strong><p>{}</p>{action}</div>"#,
        icon(symbol),
        lit(title),
        lit(hint)
    )
}
/// A moment in UTC. Scripts write it in the time of the reader (`when` in `ui/js/00-core.js`).
/// Totals of a day only have its date.
fn moment(iso: &str) -> String {
    let text = match jsval::date::parse(iso) {
        Some(ms) if iso.len() > 10 => jsval::date::iso(ms).get(..16).unwrap_or(iso).replace('T', " ") + " UTC",
        _ if iso.is_empty() => return "—".into(),
        _ => iso.to_owned(),
    };
    format!(r#"<time datetime="{}" data-when>{}</time>"#, esc(iso), esc(&text))
}
fn pretty(data: &Value) -> String {
    format!("<pre>{}</pre>", esc(&jsval::stringify_pretty(data, 2)))
}




fn tile(provider: &str, name: &str, subtitle: &str, url: &str) -> String {
    let logo_id = match provider {
        "chatgpt" => "openai",
        "minimax-code" | "minimax-code-global" => "minimax",
        _ => provider,
    };
    let image = format!("/providers/{logo_id}.png");
    let logo = if asset(&image).is_some() {
        format!(r#"<img loading="lazy" alt="" src="{}">"#, esc(&image))
    } else {
        icon("extension")
    };
    let on = subtitle.ends_with(" connected") || matches!(subtitle, "Ready" | "Configured");
    format!(
        r#"<a class="lg-inset{}" href="{}">{logo}<span>{}<small>{}</small></span></a>"#,
        if on { " on" } else { "" },
        esc(url),
        esc(name),
        lit(subtitle)
    )
}

pub(super) fn landing(c: &Context) -> Response {
    data_page(
        "ROrchestrator",
        include_str!("../../ui/html/landing.html"),
        c.dark,
    )
}

/// A `<details>` that opens as a dialog. It works without scripts, where the backdrop is part
/// of the summary and closes it; `ui/js/00-core.js`
/// adds Escape and focus handling.
pub(super) fn modal(label: &str, class: &str, title: &str, body: &str) -> String {
    format!(
        r#"<details class="modal"><summary class="{class}">{label}</summary><div class="modal-back"><div class="modal-panel lg-surface" role="dialog" aria-modal="true" aria-label="{0}"><header><h3>{0}</h3><button type="button" class="icon" data-close aria-label="Close"><span class="material-symbols-outlined">close</span></button></header>{body}</div></div></details>"#,
        lit(title)
    )
}

/// A button that copies `text`. Never pass a secret that the page does not already show.
pub(super) fn copy(text: &str, label: &str) -> String {
    format!(
        r#"<button type="button" class="icon" data-copy="{}" aria-label="{1}" title="{1}"><span class="material-symbols-outlined">content_copy</span></button>"#,
        esc(text),
        lit(label)
    )
}

/// Every model and combo that can be picked, for [`model_input`] and [`model_list`]. Once per page.
pub(super) async fn model_options(kinds: &[&str]) -> String {
    let mut html = String::from(r#"<datalist id="models">"#);
    for model in crate::api::models::build_models_list(kinds, true).await.unwrap_or_default() {
        if let Some(name) = model.at("id").non_empty().filter(|name| !crate::chat::leftover::out_of_reach(name)) {
            let _ = write!(html, r#"<option value="{}"></option>"#, esc(name));
        }
    }
    html + "</datalist>"
}

/// One model: free text with suggestions, and a picker with scripts.
pub(super) fn model_input(name: &str, label: &str, value: &str) -> String {
    format!(
        r#"<label>{}<input class="lg-inset" type="text" name="{name}" value="{}" list="models" autocomplete="off" data-model></label>"#,
        lit(label),
        esc(value)
    )
}

/// An ordered list of models, one per line; with scripts a list to drag, remove from and add to.
pub(super) fn model_list(name: &str, label: &str, value: &str) -> String {
    format!(
        r#"<label>{}<textarea class="lg-inset" name="{name}" data-models>{}</textarea></label>"#,
        lit(label),
        esc(value)
    )
}

/// Form actions that belong to the page they were sent from.
pub(super) async fn submit(c: &Context, action: &str, f: &Form) -> Result<Option<Response>> {
    let parts: Vec<_> = c.path.trim_start_matches('/').split('/').skip(1).collect();
    match parts.as_slice() {
        [] | ["endpoint"] => endpoint::submit(c, action, f).await,
        ["combos"] => combos::submit(c, action, f).await,
        ["providers"] | ["providers", "new"] => providers::submit(c, action, f).await,
        ["providers", _] => provider::submit(c, action, f).await,
        ["media-providers", ..] => media::submit(c, action, f).await,
        ["profile"] => profile::submit(c, action, f).await,
        ["quota"] => quota::submit(c, action, f).await,
        ["cli-tools", ..] => tools::submit(c, action, f).await,
        ["proxy-pools"] => pools::submit(c, action, f).await,
        ["mitm"] => mitm::submit(c, action, f).await,
        ["skills"] => skills::submit(c, action, f).await,
        ["basic-chat"] => chat::submit(c, action, f).await,
        ["token-saver"] => token_saver::submit(c, action, f).await,
        ["translator"] => translator::submit(c, action, f).await,
        ["console-log"] => console::submit(c, action, f).await,
        ["usage"] | ["pxpipe"] | ["settings", ..] => reports::submit(c, action, f).await,
        _ => Ok(None),
    }
}

fn connect_wrap(page: &str, attrs: &str, body: String) -> String {
    format!(r#"<div id="connect-root" class="ref" data-connect-page="{page}"{attrs}>{body}</div>"#)
}

pub(super) async fn render(c: &Context) -> Result<Response> {
    let parts: Vec<_> = c.path.trim_start_matches('/').split('/').skip(1).collect();
    let machine_id = crate::machine_id::machine_id();
    let machine_attr = format!(r#" data-machine-id="{}""#, esc(&machine_id));
    let (title, subtitle, content) = match parts.as_slice() {
        // In the browser this is the place to see how everything is doing. The desktop program
        // opens the chat by itself: see `run_server` in `desktop/src/main.rs`.
        [] => return Ok(Redirect::to("/dashboard/usage").into_response()),
        ["endpoint"] => (
            "Address and keys",
            "Your apps reach every connected model through this address, with a key.",
            connect_wrap("endpoint", &machine_attr, endpoint::endpoint(c).await?),
        ),
        ["combos"] => ("Combos", "Several models under one name. When one fails or runs out, the next one answers.", combos::combos(c, None).await?),
        ["providers"] => (
            "AI accounts",
            "Connect the AI services you use. One is enough to start.",
            connect_wrap("providers", "", providers::providers(c, None).await?),
        ),
        ["providers", "new"] => {
            let kind = c.query.get("type").map_or("openai-compatible", String::as_str);
            ("Add provider", "", section("extension", "Custom Providers", &providers::node_form(kind)))
        }
        ["providers", key] => {
            let body = connect_wrap(
                "provider-detail",
                &format!(r#" data-provider-id="{}""#, esc(key)),
                connections::connections(c, Some(key)).await?,
            );
            return Ok(c.page(&provider::name(key), "", body));
        }
        ["media-providers"] => return Ok(Redirect::to("/dashboard/media-providers/embedding").into_response()),
        ["media-providers", "webSearch" | "webFetch"] => return Ok(Redirect::to("/dashboard/media-providers/web").into_response()),
        ["media-providers", "web"] => ("Web Fetch & Search", "Manage your Web Fetch & Search providers", media::web(c).await?),
        ["media-providers", "combo", key] => ("Combos", "", media::combo(c, key).await?),
        ["media-providers", kind, key] => match media::detail(c, kind, key).await? {
            Some((title, body)) => return Ok(c.page(&title, "", body)),
            None => return Ok(StatusCode::NOT_FOUND.into_response()),
        },
        ["media-providers", kind] => {
            let Some((_, title, ..)) = MEDIA.iter().find(|m| m.0 == *kind) else {
                return Ok(StatusCode::NOT_FOUND.into_response());
            };
            (*title, "", media::kind(c, kind).await?)
        }
        ["profile"] => ("Settings", "", profile::profile(c).await?),
        ["quota"] => ("Limits", "How much of the allowance of each account is left, and when it comes back.", quota::render(c).await?),
        ["cli-tools"] => (
            "Apps",
            "Let the coding apps on this computer use your models.",
            connect_wrap("cli-tools", &machine_attr, tools::tools(c, None).await?),
        ),
        ["cli-tools", tool] => (
            "Apps",
            "Let the coding apps on this computer use your models.",
            connect_wrap(
                "cli-tool-detail",
                &format!(r#" data-tool-id="{}"{machine_attr}"#, esc(tool)),
                tools::tools(c, Some(tool)).await?,
            ),
        ),
        ["mitm"] => ("MITM", "Route IDE tools to your models", connect_wrap("mitm", &machine_attr, mitm::render(c).await?)),
        ["proxy-pools"] => ("Proxy Pools", "Send requests through other internet addresses.", pools::pools(c).await?),
        ["skills"] => (
            "Agent Skills",
            "Copy a link and paste to your AI to use ROrchestrator — no install needed",
            skills::skills(),
        ),
        ["agent"] => return agent::render(c).await,
        ["basic-chat"] => ("Basic Chat", "", chat::chat("", "", "")),
        ["pxpipe"] => ("PXPIPE", "Context compression", reports::pxpipe(c).await?),
        ["token-saver"] => {
            ("Token Saver", "Send less text to the models, so that your limits last longer.", token_saver::render(c).await?)
        }
        ["settings", "pricing"] => (
            "Pricing Settings",
            "Configure pricing rates for cost tracking and calculations",
            reports::pricing(c).await?,
        ),
        ["translator"] => ("Translator", "Debug translation flow between formats", translator::render(c)),
        ["usage"] => (
            "Usage",
            "What was sent, to which model, and what it would have cost.",
            reports::usage(c).await?,
        ),
        ["console-log"] => ("Console Log", "What the server is doing right now.", console::render()),
        _ => return Ok(StatusCode::NOT_FOUND.into_response()),
    };
    Ok(c.page(title, subtitle, content))
}
