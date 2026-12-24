//! Console log. `ui/js/console.js` adds new lines at the end.
use super::*;

pub(in crate::ui) fn render() -> String {
    let mut logs = String::new();
    for line in crate::console_log::lines() {
        let _ = write!(logs, r#"<span data-level="{}">{}</span>"#, esc(line.at("level").text()), esc(line.at("line").text()));
    }
    if logs.is_empty() {
        logs += "No logs yet."
    }
    let actions = format!(r#"<div class="bar"><p>Updates every few seconds.</p>{}</div>"#, confirm("clear-log", "", "Clear log", ""));
    actions + &panel(&format!(r#"<div id="log"><pre>{logs}</pre></div>"#))
}

/// Page specific form actions. `None` hands the action to `ui::actions`.
pub(in crate::ui) async fn submit(_c: &Context, _action: &str, _fields: &Form) -> Result<Option<Response>> {
    Ok(None)
}
