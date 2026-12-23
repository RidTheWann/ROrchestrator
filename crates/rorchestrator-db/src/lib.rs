//! SQLite storage, API keys and key access.
//!
//! Call [`init`] once at start-up and [`close`] on shutdown. The old Node app
//! may have the same `data.sqlite` open, so schema, version bookkeeping and row
//! encoding are exactly those of `src/lib/db`.

#![recursion_limit = "256"]

pub mod aliases;
pub mod api_key;
pub mod api_keys;
mod backup;
pub mod catalog;
pub mod combos;
pub mod connection_proxy;
pub mod connections;
pub mod data_dir;
pub mod disabled_models;
mod driver;
pub mod key_access;
pub mod key_limits;
pub mod local;
mod migrate;
pub mod nodes;
#[cfg(test)]
mod parity_tests;
pub mod pricing;
pub mod proxy_pools;
pub mod request_details;
mod schema;
pub mod settings;
pub mod thinking;
mod transfer;
pub mod usage;

pub use driver::{Error, Result, close, init};
pub use transfer::{export_db, import_db};
