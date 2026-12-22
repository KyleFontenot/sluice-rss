//! Domain types, configuration and small shared helpers for every Sluice crate.

pub mod auth;
pub mod config;
pub mod time;

pub use config::Config;

/// The server's version, as reported by `/healthz` and `sluice --version`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// User-Agent sent when fetching feeds.
pub const USER_AGENT: &str = concat!(
    "Sluice/",
    env!("CARGO_PKG_VERSION"),
    " (+https://github.com/KyleFontenot/sluice-rss)"
);
