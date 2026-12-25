//! The first card of the usage page and of the settings: what is left to do before the first answer, and the
//! address that apps use.
use super::*;

/// One step of the way to the first answer.
fn step(done: bool, now: bool, title: &str, text: &str, action: &str) -> String {
    let state = if done { "done" } else if now { "now" } else { "later" };
    let mark = if done { icon("check") } else { String::new() };
    format!(
        r#"<li class="{state}"><i aria-hidden="true">{mark}</i><div><strong>{}</strong><p>{text}</p></div>{action}</li>"#,
        lit(title)
    )
}

fn go(href: &str, label: &str, main: bool) -> String {
    format!(r#"<a class="action{}" href="{href}">{}</a>"#, if main { " primary" } else { "" }, lit(label))
}

pub(super) async fn card(c: &Context, settings: &Value) -> Result<String> {
    let providers = c.get("/api/providers").await?;
    let on = |list: &Value| list.items().iter().filter(|v| v.at("isActive") != &Value::Bool(false)).count();
    let accounts = on(providers.at("connections"));
    let needs_key = settings.at("requireApiKey").truthy();
    let keyed = !needs_key || on(c.get("/api/keys").await?.at("keys")) > 0;
    let ready = accounts > 0 && keyed;

    let address = format!("{}/v1", c.origin());
    let address = format!(
        r#"<div class="address"><span>{}</span><code>{}</code>{}</div>"#,
        lit("Address for your apps"),
        esc(&address),
        copy(&address, "Copy address")
    );
    if ready {
        let accounts = match accounts {
            1 => "<b>1</b> <span>account connected</span>".to_owned(),
            n => format!("<b>{n}</b> <span>accounts connected</span>"),
        };
        return Ok(format!(
            r#"<section class="hero">{address}<p class="hero-note"><a href="/dashboard/providers">{accounts}</a><a href="/dashboard/endpoint">{}</a><a href="/dashboard/cli-tools">{}</a></p></section>"#,
            lit("Address and keys"),
            lit("Set up an app")
        ));
    }
    let first = accounts > 0;
    let steps = step(
        first,
        !first,
        "Connect an AI account",
        &lit("Sign in to Claude, ChatGPT, Gemini or another service you use. A few work without an account."),
        &if first { String::new() } else { go("/dashboard/providers", "Choose a service", true) },
    ) + &step(
        keyed,
        first && !keyed,
        "Make a key",
        &lit("Your apps show it, so that nobody else can use your accounts."),
        &if keyed { String::new() } else { go("/dashboard/endpoint", "Make a key", first) },
    ) + &step(
        false,
        false,
        "Ask something",
        &lit("In the chat here, or in an app that you point at this address."),
        &go("/dashboard/agent", "Open the chat", false),
    );
    Ok(format!(r#"<section class="hero"><ol class="steps">{steps}</ol>{address}</section>"#))
}
