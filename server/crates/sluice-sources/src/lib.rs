//! Getting feeds into Sluice: fetching over HTTP, parsing RSS/Atom/JSON Feed,
//! sanitising content, discovering feeds from web pages, OPML, and the
//! background scheduler that keeps every feed fresh.

pub mod discover;
mod engine;
pub mod fetch;
pub mod opml;
pub mod parse;

pub use engine::{Engine, ImportReport, RefreshOutcome, SubscribeError};
pub use fetch::{FetchError, Fetcher};
