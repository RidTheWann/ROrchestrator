//! RTK token saver and system prompt injection (`open-sse/rtk`).
//!
//! Everything here is fail-open: on any problem the body stays as it was.

mod compress;
mod custom_prompt;
mod detect;
pub mod filters;
mod headroom;
mod prompts;
mod system_inject;

pub use compress::{Hit, Stats, compress_messages, format_rtk_log, normalize_tool_result};
pub use custom_prompt::inject_custom_prompt;
pub use detect::{auto_detect_filter, detect_filter};
pub use headroom::{
    Diagnostics, HeadroomOptions, Sizes, compress_with_headroom, format_headroom_log, format_headroom_size_log,
    is_headroom_phantom_savings,
};
pub use prompts::{inject_caveman, inject_ponytail};
pub use system_inject::inject_system_prompt;
