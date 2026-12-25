//! Channel kinds for Sluice.
//!
//! A **channel** is one input stream of posts that Sluice polls. Users add a
//! channel by pasting whatever they have (a site URL, a feed URL,
//! `!woodworking@lemmy.ca`, a YouTube `@handle`, `@user@mastodon.social`,
//! `hn 100`, …). This crate turns that input into a channel and fetches its posts:
//!
//! 1. [`recognize`] (pure, no network) parses the input into ranked
//!    [`Candidate`]s.
//! 2. [`resolve`] (network) turns a candidate into a fetchable
//!    [`ChannelSpec`], filling in canonical ids (YouTube channel id, Mastodon
//!    account id, Bluesky DID), the fetch URL, the title and the site URL.
//!    [`resolve_input`] does both steps, trying candidates in order.
//!    Kinds Sluice has set aside (Reddit: see [`ChannelKind::unsupported`])
//!    are still recognised, so a client can say why, but never resolve:
//!    they fail with [`ChannelError::Unsupported`].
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

pub mod apod;
mod bluesky;
pub mod brand;
pub mod brokered;
mod error;
mod feed;
mod github;
mod hackernews;
mod http;
mod identity;
pub mod keyword;
mod lemmy;
mod mastodon;
pub mod podcast;
mod recognize;
mod reddit;
pub mod reviews;
pub mod score;
mod search;
mod types;
pub mod video;
pub mod website;
pub mod wikipedia;
pub mod worldnews;
mod xmlbits;
mod youtube;

pub use brand::{brand, is_social, social_feed};
pub use error::ChannelError;
pub use http::{USER_AGENT, client, default_client};
pub use identity::{auto_title, canonical, fetch_url, is_auto_title, lookup_keys};
pub use recognize::{is_name_query, recognize};
pub use reddit::{
    BLOCKED_MESSAGE as REDDIT_BLOCKED_MESSAGE, CLIENT_ID_REFUSED as REDDIT_CLIENT_ID_REFUSED,
    RETIRED_MESSAGE as REDDIT_RETIRED_MESSAGE, RedditAuth,
    UNSUPPORTED_MESSAGE as REDDIT_UNSUPPORTED_MESSAGE,
    unsupported_notice as reddit_unsupported_notice,
};
pub use search::{lemmy_communities, search};
pub use types::*;

/// Parsers for the JSON APIs, exposed so they can be tested against fixtures
/// without the network.
pub mod parse {
    pub use crate::apod::{parse_api as apod_api, parse_feed as apod_feed};
    pub use crate::bluesky::{parse_feed as bluesky_posts, parse_feed_info as bluesky_feed_info};
    pub use crate::hackernews::parse_hits as hackernews_hits;
    pub use crate::keyword::{merge as keyword_merge, parse_source as keyword_source};
    pub use crate::lemmy::{
        Filter as LemmyFilter, parse_posts as lemmy_posts, search_communities as lemmy_communities,
    };
    pub use crate::mastodon::parse_statuses as mastodon_statuses;
    pub use crate::podcast::{
        itunes_feed, parse as podcast_feed, parse_chapters as podcast_chapters, spotify_show,
    };
    pub use crate::reddit::parse_listing as reddit_listing;
    pub use crate::reviews::parse_letterboxd as letterboxd_feed;
    pub use crate::search::{
        bluesky_actors, itunes_podcasts, mastodon_search, rank as rank_search_results,
    };
    pub use crate::wikipedia::{
        parse_bots as wikipedia_bots, parse_compare as wikipedia_compare,
        parse_featured as wikipedia_featured, parse_revisions as wikipedia_revisions,
        revision_post as wikipedia_revision_post, substantive as wikipedia_substantive,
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
        // Read through a data provider when the config names one.
        ChannelConfig::Reddit(c) if c.broker.is_some() => match brokered::subreddit(c) {
            Some(_) => Ok(reddit::resolve(c)),
            None => Err(ChannelError::Unsupported(
                brokered::REDDIT_USERS_UNSUPPORTED.to_owned(),
            )),
        },
        ChannelConfig::Reddit(c) => Err(ChannelError::Unsupported(reddit::unsupported_notice(
            &c.target, None,
        ))),
        ChannelConfig::Instagram(_) | ChannelConfig::Tiktok(_) => {
            Ok(brokered::resolve(&spec.config))
        }
        ChannelConfig::Youtube(c) => youtube::resolve(http, c).await,
        ChannelConfig::Github(c) => github::resolve(http, c).await,
        ChannelConfig::Hackernews(c) => Ok(hackernews::resolve(c)),
        ChannelConfig::Mastodon(c) => match mastodon::resolve(http, c).await {
            // `@user@host` on a server that isn't Mastodon: maybe Lemmy.
            Err(e) if !matches!(e, ChannelError::Network(_)) => {
                match lemmy_user_instead(http, c).await {
                    Some(spec) => Ok(spec),
                    None => Err(e),
                }
            }
            other => other,
        },
        ChannelConfig::Bluesky(c) => bluesky::resolve(http, c).await,
        ChannelConfig::Lemmy(c) => lemmy::resolve(http, c).await,
        ChannelConfig::Worldnews(c) => worldnews::resolve(c),
        ChannelConfig::Keyword(c) => keyword::resolve(c),
        ChannelConfig::Wikipedia(c) => wikipedia::resolve(http, c).await,
        ChannelConfig::Apod(c) => Ok(apod::resolve(c)),
        ChannelConfig::Podcast(c) => podcast::resolve(http, c).await,
        ChannelConfig::Letterboxd(c) => reviews::resolve_letterboxd(http, c).await,
        ChannelConfig::Goodreads(_) => Err(ChannelError::Unsupported(
            reviews::GOODREADS_UNSUPPORTED.to_owned(),
        )),
    }
}

/// The Lemmy user a Mastodon account config names, when its server turns
/// out to be a Lemmy server that knows the user.
async fn lemmy_user_instead(http: &reqwest::Client, c: &MastodonConfig) -> Option<ChannelSpec> {
    let MastodonTarget::Account { username, .. } = &c.target else {
        return None;
    };
    if recognize::KNOWN_MASTODON.contains(&c.instance.as_str()) || !lemmy::is_name(username) {
        return None;
    }
    let config = LemmyConfig {
        instance: c.instance.clone(),
        target: LemmyTarget::User {
            name: username.clone(),
        },
        sort: None,
        min_score: c.min_score,
        include_nsfw: false,
    };
    lemmy::resolve(http, &config).await.ok()
}

/// [`recognize`] then [`resolve`] the candidates in order, returning the
/// first that resolves (or the first candidate's error when none does).
/// Input naming a kind Sluice no longer follows (`r/rust`) fails with
/// [`ChannelError::Unsupported`] rather than falling through to a guess.
pub async fn resolve_input(
    input: &str,
    http: &reqwest::Client,
) -> Result<ChannelSpec, ChannelError> {
    let candidates = recognize(input);
    let mut first_error = None;
    for candidate in &candidates {
        match resolve(candidate, http).await {
            Ok(spec) => return Ok(spec),
            Err(e @ ChannelError::Unsupported(_)) => return Err(e),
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
    /// Reddit refuses). Reddit is set aside (see [`ChannelKind::unsupported`]):
    /// only a direct [`fetch_with`] of a Reddit spec still reaches it.
    pub reddit: Option<&'a RedditAuth>,
    /// The user's api.nasa.gov key for APOD channels; `DEMO_KEY` without.
    pub nasa_api_key: Option<&'a str>,
}

/// [`fetch`] with credentials.
pub async fn fetch_with(
    channel: &ChannelSpec,
    http: &reqwest::Client,
    state: &FetchState,
    options: &FetchOptions<'_>,
) -> Result<FetchOutcome, ChannelError> {
    // Broker-read kinds are fetched by the engine, which holds the keys.
    if channel.config.broker().is_some() {
        return Err(ChannelError::Unsupported(
            brokered::NEEDS_PROVIDER.to_owned(),
        ));
    }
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
        ChannelConfig::Lemmy(c) => lemmy::fetch(http, c).await,
        ChannelConfig::Worldnews(c) => worldnews::fetch(http, c).await,
        ChannelConfig::Keyword(c) => keyword::fetch(http, c).await,
        ChannelConfig::Wikipedia(c) => wikipedia::fetch(http, c, state).await,
        ChannelConfig::Apod(c) => apod::fetch(http, c, options.nasa_api_key).await,
        ChannelConfig::Podcast(c) => podcast::fetch(http, c, state).await,
        ChannelConfig::Letterboxd(c) => reviews::fetch_letterboxd(http, c, state).await,
        ChannelConfig::Goodreads(_) => Err(ChannelError::Unsupported(
            reviews::GOODREADS_UNSUPPORTED.to_owned(),
        )),
        ChannelConfig::Instagram(_) | ChannelConfig::Tiktok(_) => Err(ChannelError::Unsupported(
            brokered::NEEDS_PROVIDER.to_owned(),
        )),
    }
}
