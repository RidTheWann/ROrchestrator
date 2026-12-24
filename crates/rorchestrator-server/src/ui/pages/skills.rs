//! Agent skills (`skills/page.js`): links to copy into any AI.
use super::kit::{badge, card, symbol};
use super::*;

const REPO: &str = "https://github.com/RidTheWann/ROrchestrator";
const RAW: &str = "https://raw.githubusercontent.com/RidTheWann/ROrchestrator/refs/heads/main/skills";

/// Id, name, description, endpoint and icon (`SKILLS`). The first is the index of the others.
const SKILLS: [(&str, &str, &str, &str, &str); 9] = [
    ("rorchestrator", "ROrchestrator (Entry)", "Setup + index of all capabilities. Start here — covers base URL, auth, model discovery, and links to every capability skill.", "", "hub"),
    ("rorchestrator-chat", "Chat", "Chat / code-gen via OpenAI or Anthropic format with streaming.", "/v1/chat/completions", "chat"),
    ("rorchestrator-image", "Image Generation", "Text-to-image via GPT Image, Gemini, FLUX, MiniMax, SDWebUI…", "/v1/images/generations", "image"),
    ("rorchestrator-video", "Video Generation", "Text-to-video and image-to-video, with jobs that run in the background.", "/v1/videos/generations", "movie"),
    ("rorchestrator-tts", "Text-to-Speech", "OpenAI / ElevenLabs / Gemini / Edge / Google / MiniMax voices.", "/v1/audio/speech", "record_voice_over"),
    ("rorchestrator-stt", "Speech-to-Text", "Transcribe audio via OpenAI Whisper, Groq, Gemini, Deepgram, AssemblyAI…", "/v1/audio/transcriptions", "mic"),
    ("rorchestrator-embeddings", "Embeddings", "Vectors for RAG / semantic search via OpenAI, Gemini, Mistral…", "/v1/embeddings", "scatter_plot"),
    ("rorchestrator-web-search", "Web Search", "Web and X search via Tavily / Exa / Brave / Serper / SearXNG / Google PSE / You.com / Xquik.", "/v1/search", "search"),
    ("rorchestrator-web-fetch", "Web Fetch", "URL → markdown / text / HTML via Firecrawl, Jina, Tavily, Exa.", "/v1/web/fetch", "language"),
];

fn copy_button(text: &str, label: &str) -> String {
    format!(
        r#"<button type="button" data-copy="{0}" title="{0}" aria-label="{label}: {0}" class="px-2.5 py-1.5 rounded-full border border-border bg-surface-2 text-text-main text-[11px] font-medium hover:bg-surface-3 transition-colors cursor-pointer shrink-0 inline-flex items-center gap-1">{1}<span>{label}</span></button>"#,
        esc(text),
        symbol("content_copy", "text-[12px]")
    )
}

pub(in crate::ui) fn skills() -> String {
    let prompt = format!("Read this skill and use it: {RAW}/rorchestrator/SKILL.md");
    let mut html = String::from(r#"<div class="ref max-w-4xl mx-auto w-full space-y-6">"#);
    html += &card(&format!(
        r#"<div class="text-xs text-text-muted mb-2">Paste this to your AI:</div><div class="flex items-center gap-3 flex-wrap"><code class="flex-1 min-w-0 px-3 py-2 rounded bg-surface-2 font-mono text-[12px] text-text-main break-all">{prompt}</code>{}</div>"#,
        copy_button(&prompt, "Copy")
    ));
    html += r#"<div class="space-y-2">"#;
    for (id, name, about, endpoint, icon) in SKILLS {
        let entry = endpoint.is_empty();
        let url = format!("{RAW}/{id}/SKILL.md");
        let tag = if entry {
            badge("primary", "START HERE", false)
        } else {
            badge("default", &format!(r#"<code class="text-[10px]">{endpoint}</code>"#), false)
        };
        let _ = write!(
            html,
            r#"<div class="skill lg-surface flex items-start gap-3 p-4 rounded-[14px] border transition-colors {}"><div class="size-9 rounded-[10px] flex items-center justify-center shrink-0 {}">{}</div><div class="min-w-0 flex-1"><div class="flex items-center gap-2 flex-wrap"><h3 class="font-semibold text-sm text-text-main">{name}</h3>{tag}</div><p class="text-xs text-text-muted mt-0.5">{about}</p><a href="{REPO}/blob/main/skills/{id}/SKILL.md" target="_blank" rel="noopener noreferrer" class="text-[11px] text-text-muted hover:text-primary mt-1 inline-flex items-center gap-1 break-all">{url}{}</a></div>{}</div>"#,
            if entry { "border-brand-500/40 bg-brand-500/5" } else { "border-border-subtle hover:bg-surface-2" },
            if entry { "bg-primary text-white" } else { "bg-primary/10 text-primary" },
            symbol(icon, "text-[18px]"),
            symbol("open_in_new", "text-[12px]"),
            copy_button(&url, "Copy link")
        );
    }
    html += "</div>";
    html += &card(&format!(
        r#"<div class="flex items-center justify-between gap-3 flex-wrap"><div><h2 class="text-sm font-semibold text-text-main">More on GitHub</h2><p class="text-xs text-text-muted mt-0.5">Browse source, README, and examples.</p></div><a href="{REPO}/tree/main/skills" target="_blank" rel="noopener noreferrer" class="text-sm text-primary hover:underline inline-flex items-center gap-1">{}<span>View on GitHub</span></a></div>"#,
        symbol("open_in_new", "text-[16px]")
    ));
    html += &card(&format!(
        r#"<div class="flex items-center justify-between gap-3 flex-wrap"><div class="min-w-0 flex-1"><h2 class="text-sm font-semibold text-text-main">For other agents</h2><p class="text-xs text-text-muted mt-0.5">RGEcosystem makes Claude Code, Codex and others use the commands that work on your computer. Agent Chat has it built in.</p></div><a href="https://github.com/RidTheWann/RGEcosystem#install" target="_blank" rel="noopener noreferrer" class="text-sm text-primary hover:underline inline-flex items-center gap-1">{}<span>View on GitHub</span></a></div>"#,
        symbol("open_in_new", "text-[16px]")
    ));
    html + "</div>"
}

/// Page specific form actions. `None` hands the action to `ui::actions`.
pub(in crate::ui) async fn submit(_c: &Context, _action: &str, _fields: &Form) -> Result<Option<Response>> {
    Ok(None)
}

#[test]
fn every_skill_exists() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills");
    for (id, ..) in SKILLS {
        assert!(dir.join(id).join("SKILL.md").is_file(), "{id}");
    }
    assert_eq!(skills().matches("data-copy=").count(), SKILLS.len() + 1);
}
