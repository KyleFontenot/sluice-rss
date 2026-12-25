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
pub mod media;
pub mod newsletter;
pub mod opml;
pub mod parse;
pub mod rules;
pub mod social;
pub mod thin;
pub mod typed;
pub mod worldnews;

pub use engine::{
    BackfillReport, DiscoverPollReport, EmailError, EmailOutcome, Engine, FullTextError,
    ImportReport, MaintenanceReport, Preview, RefreshOutcome, SaveError, SubscribeError,
    THIN_BACKFILL_PER_CYCLE, THIN_MAX_ATTEMPTS,
};
pub use engine::{BrokerBudget, BrokeredError, Chosen, DEFAULT_SPEND_CAP_USD};
pub use engine::{VIDEO_LOOKUPS_PER_PASS, VIDEO_MAX_ATTEMPTS, VideoReport, hides_shorts};
pub use fetch::{FetchError, Fetcher};
