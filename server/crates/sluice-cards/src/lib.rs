//! Dashboard cards for Sluice.
//!
//! A **card channel** is configured, not discovered: a weather location, a
//! list of market symbols, a sky/almanac location, a private calendar (ICS)
//! or a set of sports teams. Each refresh produces [`CardItem`]s: one card
//! per period (a day, a trading day), updated in place on later refreshes,
//! plus separate notable items (a severe weather alert).
//!
//! Every card carries structured `data` (JSON, shown by apps with their own
//! renderers) and a readable HTML fallback for clients that only show HTML
//! (Miniflux and Google Reader apps).
//!
//! Data sources (all free, no key unless noted; see `docs/API.md`):
//!
//! - weather: Open-Meteo forecast, air quality and geocoding (CC BY 4.0,
//!   attribution in every card); US alerts from api.weather.gov.
//! - markets: CoinGecko (crypto), Frankfurter (ECB rates, fx); stocks and
//!   indexes need the user's own Finnhub or Alpha Vantage key.
//! - sky: computed locally (sun, moon); tides from NOAA CO-OPS.
//! - calendar: the user's private ICS address (a secret).
//! - scores: TheSportsDB (free test key, or the user's own key).

mod error;
mod html;
mod http;
mod types;

pub mod astro;
pub mod calendar;
pub mod markets;
pub mod nyse;
pub mod scores;
pub mod sky;
pub mod weather;

pub use error::CardError;
pub use http::{USER_AGENT, client, client_for};
pub use types::*;

use chrono::{DateTime, Utc};

/// The channel types that are cards.
pub const CARD_TYPES: [&str; 5] = ["weather", "markets", "sky", "calendar", "scores"];

/// Whether a stored `channel_type` is a card channel.
pub fn is_card_type(channel_type: &str) -> bool {
    CARD_TYPES.contains(&channel_type)
}

/// Integration keys a user may have set (Settings > Dashboard data in Tailrace; `/api/v1/cards/integrations`).
#[derive(Debug, Clone, Default)]
pub struct Keys {
    pub finnhub: Option<String>,
    pub alphavantage: Option<String>,
    pub thesportsdb: Option<String>,
}

/// Integration keys as stored in the `integrations` table.
pub const FINNHUB_KEY: &str = "finnhub_api_key";
pub const ALPHAVANTAGE_KEY: &str = "alphavantage_api_key";
pub const THESPORTSDB_KEY: &str = "thesportsdb_api_key";

/// What a refresh may use besides the config.
#[derive(Debug, Clone, Copy)]
pub struct Context<'a> {
    pub http: &'a reqwest::Client,
    pub now: DateTime<Utc>,
    pub keys: &'a Keys,
    /// The channel's secret (a calendar's ICS address).
    pub secret: Option<&'a str>,
    /// The channel's latest card of its main type (period, data), for
    /// cards that build on the previous refresh (a market's intraday line).
    pub previous: Option<(&'a str, &'a serde_json::Value)>,
}

/// Fetches whatever the card needs and builds its items.
pub async fn refresh(config: &CardConfig, ctx: &Context<'_>) -> Result<Refresh, CardError> {
    match config {
        CardConfig::Weather(c) => weather::refresh(c, ctx).await,
        CardConfig::Markets(c) => markets::refresh(c, ctx).await,
        CardConfig::Sky(c) => sky::refresh(c, ctx).await,
        CardConfig::Calendar(c) => calendar::refresh(c, ctx).await,
        CardConfig::Scores(c) => scores::refresh(c, ctx).await,
    }
}

/// Checks a config from a client and fills in what can be looked up once
/// (a tide station, crypto ids), before it is stored.
pub async fn prepare(config: CardConfig, http: &reqwest::Client) -> Result<CardConfig, CardError> {
    let config = config.validated()?;
    Ok(match config {
        CardConfig::Sky(c) => CardConfig::Sky(sky::prepare(c, http).await?),
        CardConfig::Markets(c) => CardConfig::Markets(markets::prepare(c, http).await?),
        other => other,
    })
}
