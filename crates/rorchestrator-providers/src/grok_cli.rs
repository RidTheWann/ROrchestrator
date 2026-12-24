//! Grok CLI identity constants (`open-sse/config/grokCli.js`).

use jsval::re;

/// cli-chat-proxy rejects older identities with HTTP 426.
/// Current `@xai-official/grok` release (1.0.44 as of 2026-10-01; minimum 1.0.13).
pub const GROK_CLI_VERSION: &str = "1.0.44";
pub const GROK_CLI_MODEL: &str = "grok-build";
pub const GROK_CLI_BASE_URL: &str = "https://cli-chat-proxy.grok.com/v1";
pub const GROK_CLI_CLIENT_IDENTIFIER: &str = "grok-shell";
pub const GROK_CLI_USER_AGENT: &str = "grok-shell/1.0.44 (linux; x86_64)";
pub const GROK_CLI_PAGER_USER_AGENT: &str =
    "grok-pager/1.0.44 grok-shell/1.0.44 (linux; x86_64)";

/// `supportsGrokCliReasoningEffort(model)`
pub fn supports_grok_cli_reasoning_effort(model: &str) -> bool {
    re!(r"^grok-4\.5(?:$|-)").test(model)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effort_support() {
        assert!(supports_grok_cli_reasoning_effort("grok-4.5"));
        assert!(supports_grok_cli_reasoning_effort("grok-4.5-beta"));
        assert!(!supports_grok_cli_reasoning_effort("grok-build"));
        assert!(!supports_grok_cli_reasoning_effort("grok-4.50"));
        assert!(!supports_grok_cli_reasoning_effort(""));
    }
}
