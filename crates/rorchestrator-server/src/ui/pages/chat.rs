//! Basic Chat.
use super::*;

pub(in crate::ui) fn chat(model: &str, prompt: &str, response: &str) -> String {
    let mut chat = String::new();
    if !prompt.is_empty() {
        chat = format!(
            "<strong>You</strong><pre>{}</pre><strong>{}</strong><pre>{}</pre>",
            esc(prompt),
            esc(model),
            esc(response)
        )
    }
    chat += &form(
        "chat",
        "",
        &(input("model", "Model", "text", model) + &area("prompt", "Message", "")),
        "Send",
    );
    section("chat", "Start a conversation", &chat)
}

/// Page specific form actions. `None` hands the action to `ui::actions`.
pub(in crate::ui) async fn submit(_c: &Context, _action: &str, _fields: &Form) -> Result<Option<Response>> {
    Ok(None)
}
