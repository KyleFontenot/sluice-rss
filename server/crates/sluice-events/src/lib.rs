//! Event channels for Sluice.
//!
//! An **event channel** posts when something happens rather than when a
//! site publishes: a watched page changes, a product's price drops, a
//! service sends a webhook, a project releases a version, the earth
//! shakes. Like dashboard cards (`sluice-cards`), an event channel is
//! configured, not discovered, and every post carries structured `data`
//! next to a readable HTML body; unlike cards, its posts are ordinary posts
//! in Feeds. An item whose guid is already stored updates that entry in
//! place (a quake USGS revised, a product's running price chart).
//!
//! Kinds (`channel_type`):
//!
//! - `page_watch` ([`page`]): any web page, optionally a CSS selector or its
//!   main content; posts what text was added and removed. Times, counters,
//!   tokens and whitespace are ignored.
//! - `price` ([`price`]): a product page's price and availability, read from
//!   structured data (schema.org JSON-LD, microdata, OpenGraph), Shopify's
//!   product JSON and Amazon's page; posts drops and restocks and keeps a
//!   price history. Sites that refuse automated checks are reported as
//!   such ([`EventError::Blocked`]), never worked around.
//! - `webhook` ([`webhook`]): posts arrive by HTTP POST to a secret address.
//! - `releases` ([`releases`]): GitHub, GitLab, Codeberg, Docker Hub, GHCR,
//!   npm, crates.io and PyPI; only newer versions post.
//! - `earthquakes` ([`quakes`]): USGS real-time feeds.

mod error;
pub mod html;
pub mod http;
pub mod page;
pub mod price;
pub mod quakes;
mod recognize;
pub mod releases;
mod types;
pub mod version;
pub mod webhook;

pub use error::EventError;
pub use http::{USER_AGENT, client, client_for};
pub use recognize::recognize;
pub use types::*;

use chrono::{DateTime, Utc};

/// The channel types that are event channels.
pub const EVENT_TYPES: [&str; 5] = ["page_watch", "price", "webhook", "releases", "earthquakes"];

/// The item types their posts carry (`card.type` in the API).
pub const ITEM_TYPES: [&str; 6] = [
    "page_change",
    "price",
    "price_drop",
    "release",
    "earthquake",
    "webhook",
];

/// Whether a stored `channel_type` is an event channel.
pub fn is_event_type(channel_type: &str) -> bool {
    EVENT_TYPES.contains(&channel_type)
}

/// Integration keys as stored in the `integrations` table.
pub const GITHUB_TOKEN_KEY: &str = "github_token";
pub const KEEPA_KEY: &str = "keepa_api_key";

/// Keys a user may have set (`/api/v1/events/integrations`).
#[derive(Debug, Clone, Default)]
pub struct Keys {
    /// Raises GitHub's limit from 60 to 5,000 requests an hour.
    pub github_token: Option<String>,
    /// Keepa (paid): Amazon prices without reading Amazon's pages.
    pub keepa: Option<String>,
}

/// What a check may use besides the config.
#[derive(Debug, Clone, Copy)]
pub struct Context<'a> {
    pub http: &'a reqwest::Client,
    pub now: DateTime<Utc>,
    pub keys: &'a Keys,
    /// What the previous check remembered (`Refresh::state`); `None` the
    /// first time (or after a change of config that resets it).
    pub state: Option<&'a serde_json::Value>,
}

/// Checks the source and builds the posts.
pub async fn refresh(config: &EventConfig, ctx: &Context<'_>) -> Result<Refresh, EventError> {
    match config {
        EventConfig::PageWatch(c) => page::refresh(c, ctx).await,
        EventConfig::Price(c) => price::refresh(c, ctx).await,
        EventConfig::Releases(c) => releases::refresh(c, ctx).await,
        EventConfig::Earthquakes(c) => quakes::refresh(c, ctx).await,
        EventConfig::Webhook(_) => Ok(Refresh {
            items: Vec::new(),
            state: ctx.state.cloned().unwrap_or_default(),
            next_check: ctx.now + chrono::Duration::days(1),
            title: None,
        }),
    }
}

/// When to check next.
pub(crate) fn next_check(now: DateTime<Utc>, minutes: u32) -> DateTime<Utc> {
    now + chrono::Duration::minutes(i64::from(minutes.max(1)))
}

/// Reads the previous state as `T`, or the default when there's none (or
/// it doesn't parse, e.g. after an upgrade).
pub(crate) fn state_of<T: serde::de::DeserializeOwned + Default>(ctx: &Context<'_>) -> T {
    ctx.state
        .and_then(|s| serde_json::from_value(s.clone()).ok())
        .unwrap_or_default()
}
