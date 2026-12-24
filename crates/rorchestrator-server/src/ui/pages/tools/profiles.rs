//! Profile-specific CLI settings. Never render the raw config file.
use super::*;

const ROLES: &[(&str, &str)] = &[
    ("delegation", "Delegation (subagents)"),
    ("vision", "Vision"),
    ("compression", "Compression"),
    ("title_generation", "Title Generation"),
    ("approval", "Approval"),
    ("skills_hub", "Skills Hub"),
    ("mcp", "MCP"),
    ("review", "Review (/review subagent)"),
    ("memory_query_rewrite", "Memory Query Rewrite"),
    ("background_review", "Background Review"),
    ("curator", "Curator"),
    ("monitor", "Monitor"),
    ("tts_audio_tags", "TTS Audio Tags"),
    ("triage_specifier", "Triage Specifier"),
    ("kanban_decomposer", "Kanban Decomposer"),
    ("profile_describer", "Profile Describer"),
    ("goal_judge", "Goal Judge"),
];

pub(super) fn codex_list(list: &Value) -> String {
    let mut html = expandable(
        "+ Add profile",
        &form(
            "codex-profile",
            "codex",
            &(text("name", "Profile name") + &model_input("model", "Model", "")),
            "Save profile",
        ),
    );
    for item in list.at("profiles").items() {
        let name = item.at("name").text();
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')) {
            continue;
        }
        let command = item.at("command").text();
        let remove = confirm(
            "delete-codex-profile",
            "codex",
            "Delete profile",
            &(subject(name) + &hidden("name", name)),
        );
        let _ = write!(
            html,
            r#"<div class="line"><strong>{}</strong><span>{}</span><code>{}</code>{}{remove}</div>"#,
            esc(name),
            esc(item.at("model").text()),
            esc(command),
            copy(command, "Copy command")
        );
    }
    section("terminal", "Codex profiles", &html)
}

pub(super) fn selected(c: &Context) -> Result<&str> {
    let name = c.query.get("profile").map_or("default", String::as_str);
    if !id(name) {
        return Err("Invalid Hermes profile".into());
    }
    Ok(name)
}

pub(super) fn hermes_list(list: &Value, selected: &str) -> Result<String> {
    let mut html = String::new();
    let mut found = false;
    for item in list.at("profiles").items() {
        let name = item.at("name").text();
        let command = item.at("command").text();
        let selected = name == selected;
        found |= selected;
        let class = if selected { "action primary" } else { "action" };
        let current = if selected { r#" aria-current="page""# } else { "" };
        let _ = write!(
            html,
            r#"<div class="line"><a class="{class}"{current} href="?profile={}">{}</a><span>{}</span><code>{}</code>{}</div>"#,
            esc(name),
            esc(item.at("displayName").non_empty().unwrap_or(name)),
            esc(item.at("model").text()),
            esc(command),
            copy(command, "Copy command")
        );
    }
    if !found {
        return Err("Hermes profile not found".into());
    }
    Ok(section("terminal", "Hermes profiles", &html))
}

pub(super) fn hermes_fields(profile: &str, info: &Value) -> String {
    let settings = info.at("settings");
    let mut roles = String::new();
    for &(role, label) in ROLES {
        let block = if role == "delegation" {
            settings.at(role)
        } else {
            settings.at("auxiliary").at(role)
        };
        roles += &model_input(role, label, block.at("model").text());
    }
    let audio = info.at("hasROrchestratorStt").truthy();
    let stt = if audio {
        settings.at("stt").at("model").text()
    } else {
        ""
    };
    hidden("profile", profile)
        + &model_input("model", "Default model", settings.at("model").at("default").text())
        + &fold("Role models", &roles)
        + &check(
            "audio",
            "Transcribe audio",
            "Use the transcription model for this profile.",
            audio,
        )
        + &input("sttModel", "Transcription model", "text", stt)
        + &check(
            "applyToAll",
            "Update endpoint and API key on all profiles",
            "Keeps existing models and skips profiles using other providers. Role and audio changes are ignored.",
            false,
        )
}

fn checked_profile<'a>(c: &'a Context, fields: &Form) -> Result<&'a str> {
    let name = selected(c)?;
    if c.path != "/dashboard/cli-tools/hermes" || fields.get("profile").map(String::as_str) != Some(name) {
        return Err("Select a Hermes profile first".into());
    }
    Ok(name)
}

fn back(profile: &str) -> Response {
    Redirect::to(&format!("/dashboard/cli-tools/hermes?profile={profile}")).into_response()
}

pub(super) async fn apply_hermes(c: &Context, fields: &Form, mut body: Value, info: &Value) -> Result<Response> {
    let profile = checked_profile(c, fields)?;
    let f = |k: &str| fields.get(k).map_or("", |s| s.trim());
    if f("model").is_empty() {
        return Err("Select a default model".into());
    }
    let bulk = f("applyToAll") == "on";
    body.set("profile", profile);
    if bulk {
        body.set("applyToAll", true);
    } else {
        let mut selections = json!([{"role":"default","model":f("model")}]);
        for &(role, _) in ROLES {
            let settings = info.at("settings");
            let now = if role == "delegation" { settings.at(role) } else { settings.at("auxiliary").at(role) };
            // A role that runs on another provider stays there until somebody changes it.
            let foreign = now.at("model").eq_str(f(role)) && !now.at("provider").eq_str("custom");
            if !f(role).is_empty() && !foreign {
                selections.push(json!({"role":role,"model":f(role)}));
            }
        }
        body.set("selections", selections);
        body.set("audio", json!({"enabled":f("audio")=="on","model":f("sttModel")}));
    }
    let result = c.json("POST", "/api/cli-tools/hermes-settings", body).await?;
    if bulk {
        let mut html = String::new();
        for row in result.at("results").items() {
            let _ = write!(
                html,
                "<p><strong>{}</strong> {} {}</p>",
                esc(row.at("profile").text()),
                esc(row.at("status").text()),
                esc(row.at("reason").text())
            );
        }
        let _ = write!(html, r#"<a href="?profile={}">Back to Hermes</a>"#, esc(profile));
        return Ok(c.page("Hermes profiles", "", panel(&html)));
    }
    Ok(back(profile))
}

pub(super) async fn submit(c: &Context, action: &str, fields: &Form) -> Result<Option<Response>> {
    let f = |key: &str| fields.get(key).map_or("", |s| s.trim());
    if action == "reset-tool" && f("id") == "hermes" {
        let profile = checked_profile(c, fields)?;
        c.json("DELETE", "/api/cli-tools/hermes-settings", json!({"profile":profile}))
            .await?;
        return Ok(Some(back(profile)));
    }
    if c.path != "/dashboard/cli-tools/codex" || !matches!(action, "codex-profile" | "delete-codex-profile") {
        return Ok(None);
    }
    let path = "/api/cli-tools/codex-profiles";
    let name = f("name").to_ascii_lowercase();
    if action == "codex-profile" {
        if c.get(path)
            .await?
            .at("profiles")
            .items()
            .iter()
            .any(|p| p.at("name").text().eq_ignore_ascii_case(&name))
        {
            return Err("A profile with this name already exists".into());
        }
        c.json("POST", path, json!({"name":name,"model":f("model")})).await?;
    } else {
        c.json("DELETE", path, json!({"name":name})).await?;
    }
    Ok(Some(Redirect::to(&c.path).into_response()))
}
