//! Data API brokers for Sluice.
//!
//! Instagram, TikTok and (since November 2026) Reddit offer no feed or
//! public API a self-hosted reader can use. Third-party data APIs
//! ("brokers") sell their public posts per request. Sluice is open source
//! and self-hosted, so no key ships with it: each owner signs up with a
//! broker, pastes their own key, pays the broker, and is responsible for
//! complying with the source platforms' terms.
//!
//! This crate knows each broker's API and prices:
//!
//! - [`Broker`]: one provider: its [`BrokerInfo`] (name, sign-up link,
//!   free allowance), its [`Capability`]s (which platform and operation it
//!   covers, with a worst-case cost per call), and [`Broker::run`], which
//!   makes one call with the owner's key and a cost ceiling.
//! - [`anyapi::AnyApi`]: AnyAPI (`POST /v1/run/{sku}`), paid per request
//!   from a prepaid wallet; covers Instagram, TikTok and Reddit.
//! - [`brightdata::BrightData`]: Bright Data's Reddit scraper, whose free
//!   tier renews 5,000 records every month; covers Reddit only.
//! - [`Registry`]: the brokers Sluice offers, and which ones can serve a
//!   platform.
//! - [`convert`]: broker posts → [`sluice_channels::FetchedPost`] with a
//!   kind-specific `extra` (`instagram_post`, `tiktok_video`, `reddit_post`).
//! - [`planner`]: the Reddit budget planner, fitting the user's subreddits
//!   into a monthly allowance.
//!
//! Keys, caps, usage records and media caching belong to the engine
//! (`sluice-sources`), which calls [`Broker::run`] with its SSRF-guarded
//! client.
//!
//! Adding a platform (X, Threads, YouTube...) means a [`Platform`], an
//! [`Operation`], a [`Request`] variant, a [`Data`] variant and a
//! [`convert`] function; adding a broker means implementing [`Broker`] and
//! listing it in [`Registry::with_base_urls`].

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

pub mod anyapi;
pub mod brightdata;
pub mod convert;
pub mod model;
pub mod planner;

pub use model::{InstagramPost, Media, Profile, RedditPost, TiktokVideo};

/// A boxed future, so [`Broker`] can be used as a trait object.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A source platform a broker reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Platform {
    Instagram,
    Tiktok,
    Reddit,
}

impl Platform {
    pub const ALL: [Platform; 3] = [Self::Instagram, Self::Tiktok, Self::Reddit];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Instagram => "instagram",
            Self::Tiktok => "tiktok",
            Self::Reddit => "reddit",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.as_str() == s)
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Instagram => "Instagram",
            Self::Tiktok => "TikTok",
            Self::Reddit => "Reddit",
        }
    }
}

/// What is asked of a platform.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    /// An account's recent posts (Instagram).
    UserPosts,
    /// An account's recent videos (TikTok).
    ProfileVideos,
    /// An account's profile: name, avatar, counts.
    Profile,
    /// A subreddit's listing.
    SubredditPosts,
}

/// One call to make.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    InstagramPosts {
        handle: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<String>,
    },
    InstagramProfile {
        handle: String,
    },
    TiktokVideos {
        handle: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<String>,
    },
    TiktokProfile {
        handle: String,
    },
    SubredditPosts {
        subreddit: String,
        sort: RedditSort,
        /// With `sort: top`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeframe: Option<sluice_channels::RedditTimeframe>,
        /// Posts wanted (1..=1000).
        limit: u32,
    },
}

/// The listings brokers offer (Reddit's `rising` reads as `hot`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RedditSort {
    Hot,
    New,
    Top,
}

impl RedditSort {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hot => "hot",
            Self::New => "new",
            Self::Top => "top",
        }
    }
}

impl Request {
    pub fn platform(&self) -> Platform {
        match self {
            Self::InstagramPosts { .. } | Self::InstagramProfile { .. } => Platform::Instagram,
            Self::TiktokVideos { .. } | Self::TiktokProfile { .. } => Platform::Tiktok,
            Self::SubredditPosts { .. } => Platform::Reddit,
        }
    }

    pub fn operation(&self) -> Operation {
        match self {
            Self::InstagramPosts { .. } => Operation::UserPosts,
            Self::TiktokVideos { .. } => Operation::ProfileVideos,
            Self::InstagramProfile { .. } | Self::TiktokProfile { .. } => Operation::Profile,
            Self::SubredditPosts { .. } => Operation::SubredditPosts,
        }
    }

    /// Items the request may bring back at most (for record-priced brokers).
    pub fn max_items(&self) -> u32 {
        match self {
            Self::SubredditPosts { limit, .. } => *limit,
            Self::InstagramProfile { .. } | Self::TiktokProfile { .. } => 1,
            Self::InstagramPosts { .. } | Self::TiktokVideos { .. } => 50,
        }
    }

    /// A short description for usage records: `instagram @nasa`, `r/news top/day 100`.
    pub fn describe(&self) -> String {
        match self {
            Self::InstagramPosts { handle, .. } => format!("Instagram @{handle} posts"),
            Self::InstagramProfile { handle } => format!("Instagram @{handle} profile"),
            Self::TiktokVideos { handle, .. } => format!("TikTok @{handle} videos"),
            Self::TiktokProfile { handle } => format!("TikTok @{handle} profile"),
            Self::SubredditPosts {
                subreddit,
                sort,
                timeframe,
                limit,
            } => match (sort, timeframe) {
                (RedditSort::Top, Some(t)) => {
                    format!("r/{subreddit} top/{} ×{limit}", t.as_str())
                }
                _ => format!("r/{subreddit} {} ×{limit}", sort.as_str()),
            },
        }
    }
}

/// One platform operation a broker covers, and what it costs.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Capability {
    pub platform: Platform,
    pub operation: Operation,
    /// The broker's own name for it (`instagram.user_posts`).
    pub sku: &'static str,
    /// Worst-case cost of one call (one page), in US dollars; 0 for
    /// record-priced brokers inside their free allowance.
    pub est_cost_usd: f64,
    /// Items one call (page) usually returns.
    pub items_per_call: u32,
}

/// How a broker's free use is measured.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Allowance {
    /// Records (posts) per calendar month, renewed on the 1st.
    RecordsPerMonth { records: u32 },
    /// A starting balance given once to new accounts.
    OneTimeUsd { usd: f64 },
}

/// Paid per call, or free within a monthly allowance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Billing {
    /// Each call is charged to a prepaid wallet; the user's monthly spend
    /// cap applies.
    Paid,
    /// Free up to a monthly allowance of records; Sluice stops at the
    /// user's record cap (below the allowance) so nothing is ever charged.
    FreeTier,
}

/// What the Data providers page shows about a broker.
#[derive(Debug, Clone, Serialize)]
pub struct BrokerInfo {
    pub id: &'static str,
    pub name: &'static str,
    pub homepage: &'static str,
    pub signup_url: &'static str,
    pub docs_url: &'static str,
    /// Where the key is found after signing up.
    pub key_help: &'static str,
    pub billing: Billing,
    /// Prices in a sentence.
    pub pricing: &'static str,
    pub allowance: Option<Allowance>,
    /// Price per record past the free allowance (record-priced brokers).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usd_per_record: Option<f64>,
}

/// Why a call failed.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum BrokerError {
    /// The key is missing, wrong, disabled or expired.
    #[error("{broker} refused the key: {message}")]
    Unauthorized { broker: String, message: String },
    /// The wallet is empty, or the key's own spend limit was reached.
    #[error("{broker}: {message}")]
    InsufficientFunds { broker: String, message: String },
    /// No source could serve the call under the cost ceiling.
    #[error("{broker} could not serve this under the cost ceiling of ${ceiling:.4}")]
    CostCeiling { broker: String, ceiling: f64 },
    #[error("{broker} is rate limiting requests; try again later")]
    RateLimited { broker: String },
    /// The account, subreddit... doesn't exist or can't be read.
    #[error("not found: {0}")]
    NotFound(String),
    /// The broker doesn't offer this platform or operation.
    #[error("{broker} doesn't offer {what}")]
    Unsupported { broker: String, what: String },
    /// The broker is still working on it (an async job that didn't finish
    /// in time); the next poll tries again.
    #[error("{broker} is still working on the request; it will be tried again")]
    Pending { broker: String },
    #[error("{broker} answered HTTP {status}: {message}")]
    Status {
        broker: String,
        status: u16,
        message: String,
    },
    #[error("network error talking to {broker}: {message}")]
    Network { broker: String, message: String },
    #[error("{broker} sent something Sluice could not read: {message}")]
    Parse { broker: String, message: String },
}

impl BrokerError {
    /// Errors that won't go away by retrying soon (a bad key, no funds).
    pub fn needs_attention(&self) -> bool {
        matches!(
            self,
            Self::Unauthorized { .. } | Self::InsufficientFunds { .. }
        )
    }

    /// As a channel error, for a channel's status line.
    pub fn into_channel_error(self) -> sluice_channels::ChannelError {
        use sluice_channels::ChannelError as E;
        match self {
            Self::NotFound(what) => E::NotFound(what),
            Self::Unsupported { .. } => E::Unsupported(self.to_string()),
            Self::Network { .. } => E::Network(self.to_string()),
            Self::Parse { .. } => E::Parse(self.to_string()),
            Self::Pending { .. } => E::Network(self.to_string()),
            _ => E::Blocked(self.to_string()),
        }
    }
}

/// The result of one call.
#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    pub data: Data,
    /// What the broker charged, as it reported it (`costUsd`); `None` when
    /// it doesn't say (record-priced brokers: see `records`).
    pub cost_usd: Option<f64>,
    /// Items returned (AnyAPI's `items`).
    pub items: u32,
    /// Records billed against a record allowance (Bright Data).
    pub records: u32,
    /// The source that served it, when the broker says.
    pub provider: Option<String>,
}

/// What a call brought back.
#[derive(Debug, Clone, PartialEq)]
pub enum Data {
    InstagramPosts {
        posts: Vec<InstagramPost>,
        next_cursor: Option<String>,
    },
    TiktokVideos {
        videos: Vec<TiktokVideo>,
        next_cursor: Option<String>,
    },
    RedditPosts {
        posts: Vec<RedditPost>,
        next_cursor: Option<String>,
    },
    Profile(Profile),
    /// The broker answered, but found nothing (`reason`: `not_found`,
    /// `private`, `banned`...).
    NotFound {
        reason: String,
    },
}

impl Data {
    /// A one-line summary for the "Test key" button.
    pub fn summary(&self) -> String {
        match self {
            Self::InstagramPosts { posts, .. } => format!("{} Instagram posts", posts.len()),
            Self::TiktokVideos { videos, .. } => format!("{} TikTok videos", videos.len()),
            Self::RedditPosts { posts, .. } => format!("{} Reddit posts", posts.len()),
            Self::Profile(p) => {
                let followers = p
                    .followers
                    .map(|f| format!(", {f} followers"))
                    .unwrap_or_default();
                format!(
                    "@{} ({}){followers}",
                    p.handle,
                    p.display_name.as_deref().unwrap_or("no name")
                )
            }
            Self::NotFound { reason } => format!("nothing found ({reason})"),
        }
    }
}

/// One call to make, with its cost ceiling.
#[derive(Debug, Clone)]
pub struct Call {
    pub request: Request,
    /// Refuse to run (and pay) more than this, in US dollars. Brokers that
    /// support it pass it on (AnyAPI's `max_cost_usd`); others are kept
    /// under it by Sluice's own accounting.
    pub max_cost_usd: f64,
}

/// What a broker can say about the account behind a key, for free.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AccountStatus {
    /// Wallet balance in US dollars (AnyAPI).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub balance_usd: Option<f64>,
    /// Free records left this month, when the broker says.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub free_remaining: Option<f64>,
    /// Anything else worth showing, as the broker put it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<serde_json::Value>,
}

/// A data provider.
pub trait Broker: Send + Sync {
    fn info(&self) -> &BrokerInfo;

    fn id(&self) -> &'static str {
        self.info().id
    }

    fn capabilities(&self) -> &[Capability];

    /// The capability that serves `platform`'s `operation`, if any.
    fn capability(&self, platform: Platform, operation: Operation) -> Option<&Capability> {
        self.capabilities()
            .iter()
            .find(|c| c.platform == platform && c.operation == operation)
    }

    fn supports(&self, platform: Platform) -> bool {
        self.capabilities().iter().any(|c| c.platform == platform)
    }

    /// Worst-case cost of `request` in US dollars (pages × the
    /// capability's per-call estimate), before any free allowance.
    fn estimate_usd(&self, request: &Request) -> f64;

    /// Pages (calls the broker bills) `request` takes.
    fn pages(&self, request: &Request) -> u32 {
        let _ = request;
        1
    }

    /// Makes one call with `key`. `http` must be Sluice's guarded client.
    fn run<'a>(
        &'a self,
        http: &'a reqwest::Client,
        key: &'a str,
        call: &'a Call,
    ) -> BoxFuture<'a, Result<Outcome, BrokerError>>;

    /// The cheapest call that proves a key works (for "Test key"); `None`
    /// when [`Broker::account`] is enough.
    fn test_request(&self) -> Option<Request>;

    /// A free look at the account (balance, free allowance left), when the
    /// broker offers one.
    fn account<'a>(
        &'a self,
        http: &'a reqwest::Client,
        key: &'a str,
    ) -> BoxFuture<'a, Result<Option<AccountStatus>, BrokerError>> {
        let _ = (http, key);
        Box::pin(async { Ok(None) })
    }

    /// Whether `key` looks like one of this broker's keys (shape only).
    fn key_looks_valid(&self, key: &str) -> bool {
        (8..=200).contains(&key.len()) && key.bytes().all(|b| b.is_ascii_graphic())
    }
}

/// The brokers Sluice offers.
#[derive(Clone)]
pub struct Registry {
    brokers: Vec<Arc<dyn Broker>>,
}

impl Default for Registry {
    fn default() -> Self {
        Self::with_base_urls(&HashMap::new())
    }
}

impl std::fmt::Debug for Registry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list()
            .entries(self.brokers.iter().map(|b| b.id()))
            .finish()
    }
}

impl Registry {
    /// Every broker, at its real address unless `base_urls` (broker id →
    /// base URL) says otherwise (tests, a local fake broker).
    pub fn with_base_urls(base_urls: &HashMap<String, String>) -> Self {
        let base = |id: &str| {
            base_urls
                .get(id)
                .map(|u| u.trim_end_matches('/').to_owned())
        };
        Self {
            brokers: vec![
                Arc::new(anyapi::AnyApi::new(base("anyapi"))),
                Arc::new(brightdata::BrightData::new(base("brightdata"))),
            ],
        }
    }

    /// [`Registry::with_base_urls`] from `SLUICE_BROKER_BASE_URLS`
    /// (`anyapi=http://127.0.0.1:18112,brightdata=...`), for testing
    /// against a fake broker. Unset: the real addresses.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Self {
        let mut map = HashMap::new();
        if let Some(raw) = lookup("SLUICE_BROKER_BASE_URLS") {
            for pair in raw.split(',') {
                if let Some((id, url)) = pair.split_once('=') {
                    let url = url.trim();
                    if url.starts_with("http://") || url.starts_with("https://") {
                        map.insert(id.trim().to_owned(), url.to_owned());
                    }
                }
            }
        }
        Self::with_base_urls(&map)
    }

    pub fn all(&self) -> &[Arc<dyn Broker>] {
        &self.brokers
    }

    pub fn get(&self, id: &str) -> Option<&Arc<dyn Broker>> {
        self.brokers.iter().find(|b| b.id() == id)
    }

    /// Brokers that cover `platform`, in the order offered.
    pub fn for_platform(&self, platform: Platform) -> impl Iterator<Item = &Arc<dyn Broker>> {
        self.brokers.iter().filter(move |b| b.supports(platform))
    }
}

/// The request a broker-read channel config polls, or why it can't be read
/// through a broker. `limit` overrides a Reddit config's own (the planner's
/// cut).
pub fn request_for(
    config: &sluice_channels::ChannelConfig,
    limit: Option<u32>,
) -> Result<Request, String> {
    use sluice_channels::ChannelConfig as C;
    match config {
        C::Instagram(c) => Ok(Request::InstagramPosts {
            handle: c.handle.clone(),
            cursor: None,
        }),
        C::Tiktok(c) => Ok(Request::TiktokVideos {
            handle: c.handle.clone(),
            cursor: None,
        }),
        C::Reddit(c) => {
            let Some(name) = sluice_channels::brokered::subreddit(c) else {
                return Err(sluice_channels::brokered::REDDIT_USERS_UNSUPPORTED.into());
            };
            let sort = match c.sort {
                sluice_channels::RedditSort::New => RedditSort::New,
                sluice_channels::RedditSort::Top => RedditSort::Top,
                sluice_channels::RedditSort::Hot | sluice_channels::RedditSort::Rising => {
                    // A threshold reads the past week's top, as without a broker.
                    if c.min_score.is_some() {
                        RedditSort::Top
                    } else {
                        RedditSort::Hot
                    }
                }
            };
            let limit = limit
                .or(c.limit)
                .unwrap_or(sluice_channels::brokered::REDDIT_DEFAULT_LIMIT)
                .clamp(1, sluice_channels::brokered::REDDIT_MAX_LIMIT);
            Ok(Request::SubredditPosts {
                subreddit: name.to_owned(),
                sort,
                timeframe: (sort == RedditSort::Top).then(|| c.timeframe.unwrap_or_default()),
                limit,
            })
        }
        other => Err(format!(
            "{} channels aren't read through a data provider",
            other.kind()
        )),
    }
}

/// The brand-neutral notice every page about brokers shows.
pub const OWNER_NOTICE: &str = "You supply your own key and pay the provider directly. Sluice sends requests only for channels you add, within the caps you set. You are responsible for complying with the terms of the provider and of the source platforms (Instagram, TikTok, Reddit).";

#[cfg(test)]
mod tests {
    use super::*;
    use sluice_channels::{ChannelConfig, InstagramConfig, RedditConfig};

    #[test]
    fn requests_for_configs() {
        let ig = request_for(
            &ChannelConfig::Instagram(InstagramConfig::new("nasa")),
            None,
        )
        .unwrap();
        assert_eq!(ig.platform(), Platform::Instagram);
        let mut r = RedditConfig::subreddit("news");
        r.sort = sluice_channels::RedditSort::Top;
        r.timeframe = Some(sluice_channels::RedditTimeframe::Day);
        r.limit = Some(300);
        let req = request_for(&ChannelConfig::Reddit(r.clone()), None).unwrap();
        assert_eq!(req.describe(), "r/news top/day ×300");
        assert_eq!(req.max_items(), 300);
        let cut = request_for(&ChannelConfig::Reddit(r), Some(150)).unwrap();
        assert_eq!(cut.max_items(), 150);
        let user = RedditConfig::subreddit("x").with_target(sluice_channels::RedditTarget::User {
            name: "spez".into(),
        });
        assert!(request_for(&ChannelConfig::Reddit(user), None).is_err());
    }

    #[test]
    fn registry_and_env() {
        let r = Registry::from_lookup(|k| {
            (k == "SLUICE_BROKER_BASE_URLS").then(|| "anyapi=http://127.0.0.1:9/,bogus".into())
        });
        assert!(r.get("anyapi").is_some());
        assert_eq!(r.for_platform(Platform::Reddit).count(), 2);
        assert_eq!(r.for_platform(Platform::Instagram).count(), 1);
    }
}
