//! Name-based vision detection (`providers/visionPatterns.js`). Only ever
//! turns vision on for a model nobody has catalogued.

use jsval::re;

/// `looksLikeVisionModel(modelId)`
pub fn looks_like_vision_model(model: &str) -> bool {
    if model.is_empty() {
        return false;
    }
    let id = model.to_lowercase();
    // Generation and non-chat models share these words but take no image input.
    let not_vision = re!(
        "(^|[-_/:.])(image|img)([-_/:.]|$)|stable-image|gen[0-9]_image|nanobanana|imagine|t2v|i2v|flux|dall|sdxl|diffusion|embed|rerank|guard|moderation|tts|stt|whisper|voice|speech|audio",
        "i"
    );
    if not_vision.test(&id) {
        return false;
    }
    // The bare "<digit>v" branch needs a dotted version so "gpt-4v" cannot match.
    re!(
        r"(^|[-_/:.])(vision|vl|vlm|multimodal|omni|visual)([-_/:.]|$)|[0-9]\.[0-9]+v([-_/:.]|$)|(^|[-_/:.])glm-[0-9]+v([-_/:.]|$)|(^|[-_/:.])(llava|pixtral|internvl|cogvlm|minicpm-v|moondream|idefics|fuyu)",
        "i"
    )
    .test(&id)
}
