//! Calls to upstream providers: HTTP client, request building per provider,
//! retries, upstream errors and token refresh.

pub mod attribution;
pub mod aws;
pub mod browser;
pub mod claude_beta;
pub mod claude_cli_version;
pub mod claude_cloaking;
pub mod claude_tls_client;
pub mod deepseek_pow;
pub mod error;
pub mod executors;
pub mod gemini_long_decode;
pub mod grok_tls_client;
pub mod google_project;
pub mod http;
pub mod js_bridge;
pub mod mimo_account;
pub mod minimax_lease;
pub mod opencode_fingerprint;
pub mod opencode_tls_client;
pub mod refresh_providers;
mod single_flight;
pub mod token_refresh;
pub mod web_identity;
pub mod web_login;
pub mod zed_auth;
pub mod usage;

pub use error::{UpstreamError, parse_upstream_error};
pub use executors::{ExecRequest, ExecResponse, execute, is_native, may_run_here, preview, runs_here, refresh_credentials};
pub use http::{ExecError, Response};
pub use token_refresh::check_and_refresh_token;
