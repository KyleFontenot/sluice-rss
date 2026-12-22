//! Getting feeds into Sluice: fetching over HTTP, parsing RSS/Atom/JSON Feed,
//! sanitising content, discovering feeds from web pages, OPML, and the
//! background scheduler that keeps every feed fresh.

pub mod catalog;
pub mod dedup;
pub mod discover;
mod engine;
pub mod extract;
pub mod fetch;
pub mod icon;
pub mod opml;
pub mod parse;
pub mod rules;
pub mod typed;

pub use engine::{
    Engine, FullTextError, ImportReport, MaintenanceReport, Preview, RefreshOutcome, SaveError,
    SubscribeError,
};
pub use fetch::{FetchError, Fetcher};
