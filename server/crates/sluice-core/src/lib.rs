//! Domain types and configuration shared by every Sluice crate.

pub mod config;

pub use config::Config;

/// The server's version, as reported by `/healthz` and `sluice --version`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
