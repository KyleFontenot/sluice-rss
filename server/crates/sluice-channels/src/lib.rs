//! Channel kinds for Sluice.
//!
//! A **channel** is one input stream of posts that Sluice polls. Users add a
//! channel by pasting whatever they have (a site URL, a feed URL,
//! `r/woodworking`, a YouTube `@handle`, `@user@mastodon.social`, `hn 100`,
//! …). This crate turns that input into a channel and fetches its posts:
//!
//! 1. [`recognize`] (pure, no network) parses the input into ranked
//!    [`Candidate`]s.
//! 2. [`resolve`] (network) turns a candidate into a fetchable
//!    [`ChannelSpec`], filling in canonical ids (YouTube channel id, Mastodon
//!    account id, Bluesky DID), the fetch URL, the title and the site URL.
//!    [`resolve_input`] does both steps, trying candidates in order.
//!    For bare names, [`search`] queries free public directories and returns
//!    a ranked pick-list of [`SearchResult`]s.
//! 3. [`fetch`] (network) polls a channel and returns new [`FetchedPost`]s plus
//!    the [`FetchState`] to pass to the next poll.
//!
//! A channel is stored as its [`ChannelKind`] plus a JSON config
//! ([`ChannelConfig::config_json`] / [`ChannelConfig::from_parts`]).
//!
//! # Scores
//!
//! Every post may carry `engagement` (the raw number the source reports) and
//! `score`, a normalised value the feed composer uses to keep a busy
//! channel's best posts. See [`score`] for what each kind maps.

mod bluesky;
pub mod brand;
mod error;
mod feed;
mod github;
mod hackernews;
mod http;
mod identity;
mod mastodon;
mod recognize;
mod reddit;
pub mod score;
mod search;
mod types;
pub mod website;
mod youtube;

pub use brand::{brand, is_social, social_feed};
pub use error::ChannelError;
pub use http::{USER_AGENT, default_client};
pub use identity::{auto_title, canonical, fetch_url, is_auto_title, lookup_keys};
pub use recognize::{is_name_query, recognize};
pub use reddit::{
    BLOCKED_MESSAGE as REDDIT_BLOCKED_MESSAGE, CLIENT_ID_REFUSED as REDDIT_CLIENT_ID_REFUSED,
    RedditAuth,
};
pub use search::search;
pub use types::*;

/// Parsers for the JSON APIs, exposed so they can be tested against fixtures
/// without the network.
pub mod parse {
    pub use crate::bluesky::parse_feed as bluesky_posts;
    pub use crate::hackernews::parse_hits as hackernews_hits;
    pub use crate::mastodon::parse_statuses as mastodon_statuses;
    pub use crate::reddit::parse_listing as reddit_listing;
    pub use crate::search::{
        bluesky_actors, itunes_podcasts, mastodon_search, rank as rank_search_results,
    };
}

/// Turns a candidate into a fetchable channel. Network access depends on the
/// kind: a YouTube handle is looked up to find its channel id, a Mastodon
/// account to find its id, a Bluesky handle to find its DID, a plain URL to
/// find whether it's a feed, a page advertising a feed, or a page to watch.
pub async fn resolve(
    candidate: &Candidate,
    http: &reqwest::Client,
) -> Result<ChannelSpec, ChannelError> {
    let spec = &candidate.spec;
    match &spec.config {
        ChannelConfig::Rss(c) => feed::resolve_url(http, &c.url, false).await,
        ChannelConfig::Website(c) => feed::resolve_url(http, &c.url, true).await,
        ChannelConfig::Reddit(c) => Ok(reddit::resolve(c)),
        ChannelConfig::Youtube(c) => youtube::resolve(http, c).await,
        ChannelConfig::Github(c) => github::resolve(http, c).await,
        ChannelConfig::Hackernews(c) => Ok(hackernews::resolve(c)),
        ChannelConfig::Mastodon(c) => mastodon::resolve(http, c).await,
        ChannelConfig::Bluesky(c) => bluesky::resolve(http, c).await,
    }
}

/// [`recognize`] then [`resolve`] the candidates in order, returning the
/// first that resolves (or the first candidate's error when none does).
pub async fn resolve_input(
    input: &str,
    http: &reqwest::Client,
) -> Result<ChannelSpec, ChannelError> {
    let candidates = recognize(input);
    let mut first_error = None;
    for candidate in &candidates {
        match resolve(candidate, http).await {
            Ok(spec) => return Ok(spec),
            Err(e) => {
                first_error.get_or_insert(e);
            }
        }
    }
    Err(first_error.unwrap_or_else(|| ChannelError::Unrecognized(input.trim().to_owned())))
}

/// Polls a channel. `state` is what the previous poll returned
/// ([`FetchState::default`] the first time); store the outcome's `state` for
/// the next poll. Posts are returned newest first where the source allows.
pub async fn fetch(
    channel: &ChannelSpec,
    http: &reqwest::Client,
    state: &FetchState,
) -> Result<FetchOutcome, ChannelError> {
    fetch_with(channel, http, state, &FetchOptions::default()).await
}

/// Credentials and other per-user options for [`fetch_with`].
#[derive(Debug, Default, Clone, Copy)]
pub struct FetchOptions<'a> {
    /// Reddit app-only OAuth; without it Reddit is read anonymously (which
    /// Reddit often refuses from servers).
    pub reddit: Option<&'a RedditAuth>,
}

/// [`fetch`] with credentials.
pub async fn fetch_with(
    channel: &ChannelSpec,
    http: &reqwest::Client,
    state: &FetchState,
    options: &FetchOptions<'_>,
) -> Result<FetchOutcome, ChannelError> {
    if let (ChannelConfig::Reddit(c), Some(auth)) = (&channel.config, options.reddit) {
        return reddit::fetch_oauth(http, auth, c, state).await;
    }
    match &channel.config {
        ChannelConfig::Rss(c) => {
            let url = channel.fetch_url.as_deref().unwrap_or(&c.url);
            feed::fetch(http, url, state, feed::Flavor::Plain).await
        }
        ChannelConfig::Website(c) => website::fetch(http, &c.url, state).await,
        ChannelConfig::Reddit(c) => reddit::fetch(http, c, state).await,
        ChannelConfig::Youtube(c) => youtube::fetch(http, c, state).await,
        ChannelConfig::Github(c) => github::fetch(http, c, state).await,
        ChannelConfig::Hackernews(c) => hackernews::fetch(http, c).await,
        ChannelConfig::Mastodon(c) => mastodon::fetch(http, c, state).await,
        ChannelConfig::Bluesky(c) => bluesky::fetch(http, c).await,
    }
}
