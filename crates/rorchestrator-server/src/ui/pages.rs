//! Dashboard pages corresponding to src/app/(dashboard)/dashboard.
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
        include_str!("../../ui/landing.html"),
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

pub(super) async fn render(c: &Context) -> Result<Response> {
    let parts: Vec<_> = c.path.trim_start_matches('/').split('/').skip(1).collect();
    let (title, symbol, subtitle, content) = match parts.as_slice() {
        [] | ["endpoint"] => ("Endpoint", "api", "API endpoint configuration", endpoint::endpoint(c).await?),
        ["combos"] => ("Combos", "layers", "Model combos with fallback", combos::combos(c, None).await?),
        ["providers"] => ("Providers", "dns", "Manage your AI provider connections", providers::providers(c, None).await?),
        ["providers", "new"] => {
            let kind = c.query.get("type").map_or("openai-compatible", String::as_str);
            ("Add provider", "dns", "", section("extension", "Custom Providers", &providers::node_form(kind)))
        }
        ["providers", key] => {
            let body = connections::connections(c, Some(key)).await?;
            return Ok(c.page(&provider::name(key), "dns", "", body));
        }
        ["media-providers"] => return Ok(Redirect::to("/dashboard/media-providers/embedding").into_response()),
        ["media-providers", "webSearch" | "webFetch"] => return Ok(Redirect::to("/dashboard/media-providers/web").into_response()),
        ["media-providers", "web"] => ("Web Fetch & Search", "travel_explore", "Manage your Web Fetch & Search providers", media::web(c).await?),
        ["media-providers", "combo", key] => ("Combos", "layers", "", media::combo(c, key).await?),
        ["media-providers", kind, key] => match media::detail(c, kind, key).await? {
            Some((title, body)) => return Ok(c.page(&title, "perm_media", "", body)),
            None => return Ok(StatusCode::NOT_FOUND.into_response()),
        },
        ["media-providers", kind] => {
            let Some((_, title, icon, _)) = MEDIA.iter().find(|m| m.0 == *kind) else {
                return Ok(StatusCode::NOT_FOUND.into_response());
            };
            (*title, *icon, "", media::kind(c, kind).await?)
        }
        ["profile"] => ("Settings", "settings", "Manage your preferences", profile::profile(c).await?),
        ["quota"] => ("Quota Tracker", "data_usage", "Track and manage your API quota limits", quota::render(c).await?),
        ["cli-tools"] | ["cli-tools", _] => {
            ("CLI Tools", "terminal", "Configure CLI tools", tools::tools(c, parts.get(1).copied()).await?)
        }
        ["mitm"] => ("MITM", "shield", "Route IDE tools to your models", mitm::render(c).await?),
        ["proxy-pools"] => ("Proxy Pools", "lan", "Manage your proxy pool configurations", pools::pools(c).await?),
        ["skills"] => (
            "Agent Skills",
            "extension",
            "Copy a link and paste to your AI to use ROrchestrator — no install needed",
            skills::skills(),
        ),
        ["agent"] => return agent::render(c).await,
        ["basic-chat"] => ("Basic Chat", "chat", "", chat::chat("", "", "")),
        ["pxpipe"] => ("PXPIPE", "image", "Context compression", reports::pxpipe(c).await?),
        ["token-saver"] => {
            ("Token Saver", "savings", "Compress prompts and outputs to save tokens", token_saver::render(c).await?)
        }
        ["settings", "pricing"] => (
            "Pricing Settings",
            "payments",
            "Configure pricing rates for cost tracking and calculations",
            reports::pricing(c).await?,
        ),
        ["translator"] => ("Translator", "translate", "Debug translation flow between formats", translator::render(c)),
        ["usage"] => (
            "Usage & Analytics",
            "bar_chart",
            "Monitor your API usage, token consumption, and request logs",
            reports::usage(c).await?,
        ),
        ["console-log"] => ("Console Log", "terminal", "Live server console output", console::render()),
        _ => return Ok(StatusCode::NOT_FOUND.into_response()),
    };
    Ok(c.page(title, symbol, subtitle, content))
}
