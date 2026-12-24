//! Provider registry, model metadata, capabilities, thinking levels and
//! pricing. Port of `open-sse/providers`, `open-sse/config/providerModels.js`,
//! `open-sse/services/{model,provider}.js` and the runtime constants.
//!
//! The tables live in `assets/*.json` and are edited by hand.

pub mod app_constants;
pub mod capabilities;
pub mod codebuddy;
pub mod data;
pub mod errors;
pub mod formats;
pub mod grok_cli;
pub mod kiro;
pub mod model;
pub mod models;
pub mod pricing;
pub mod provider;
pub mod runtime;
pub mod shared;
pub mod thinking_levels;
pub mod vision;

pub use capabilities::capabilities_for;
pub use data::{provider_config, providers, registry, registry_entry};
pub use thinking_levels::thinking_levels;
