//! The channel data model: kinds, per-kind config, candidates, posts.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::ChannelError;

/// What a channel is. Stored as a short snake_case string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelKind {
    /// A plain RSS, Atom or JSON Feed.
    Rss,
    /// A page without a feed, watched for new article links.
    Website,
    /// A subreddit or a Reddit user. No longer supported (Reddit closed its
    /// feeds and public API in late 2026): recognised, never resolved or
    /// polled; see [`ChannelKind::unsupported`].
    Reddit,
    /// A YouTube channel or playlist.
    Youtube,
    /// A GitHub repository's releases, tags or commits.
    Github,
    /// A Hacker News list.
    Hackernews,
    /// A Mastodon (or compatible) account or hashtag.
    Mastodon,
    /// A Bluesky account or hashtag.
    Bluesky,
    /// A Lemmy community or user.
    Lemmy,
    /// World news: many outlets' feeds, clustered into stories (see
    /// [`crate::worldnews`]).
    Worldnews,
    /// A keyword watched across sources the user picks (news search, Hacker
    /// News, arXiv, Stack Exchange, Lemmy, Mastodon, Bluesky); see
    /// [`crate::keyword`].
    Keyword,
    /// Wikipedia's daily features (on this day, featured article, picture
    /// of the day, in the news), or one article's substantive revisions.
    Wikipedia,
    /// NASA's Astronomy Picture of the Day.
    Apod,
    /// A podcast: its RSS feed, with episode durations and chapters.
    Podcast,
    /// A Letterboxd member's diary and reviews.
    Letterboxd,
    /// A Goodreads shelf. No longer available (Goodreads removed its RSS
    /// feeds): recognised, never resolved; see [`ChannelKind::unsupported`].
    Goodreads,
    /// An Instagram account's posts, read through a data provider (a
    /// "broker", see [`crate::brokered`]) with the owner's own key.
    Instagram,
    /// A TikTok account's videos, read through a data provider.
    Tiktok,
}

impl ChannelKind {
    pub const ALL: [ChannelKind; 18] = [
        Self::Rss,
        Self::Website,
        Self::Reddit,
        Self::Youtube,
        Self::Github,
        Self::Hackernews,
        Self::Mastodon,
        Self::Bluesky,
        Self::Lemmy,
        Self::Worldnews,
        Self::Keyword,
        Self::Wikipedia,
        Self::Apod,
        Self::Podcast,
        Self::Letterboxd,
        Self::Goodreads,
        Self::Instagram,
        Self::Tiktok,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rss => "rss",
            Self::Website => "website",
            Self::Reddit => "reddit",
            Self::Youtube => "youtube",
            Self::Github => "github",
            Self::Hackernews => "hackernews",
            Self::Mastodon => "mastodon",
            Self::Bluesky => "bluesky",
            Self::Lemmy => "lemmy",
            Self::Worldnews => "worldnews",
            Self::Keyword => "keyword",
            Self::Wikipedia => "wikipedia",
            Self::Apod => "apod",
            Self::Podcast => "podcast",
            Self::Letterboxd => "letterboxd",
            Self::Goodreads => "goodreads",
            Self::Instagram => "instagram",
            Self::Tiktok => "tiktok",
        }
    }

    /// The platform a data provider ("broker") must cover for channels of
    /// this kind: `instagram`, `tiktok`, `reddit`. Reddit channels are read
    /// through a broker only when their config names one (see
    /// [`RedditConfig::broker`]); others of this kind are set aside.
    pub fn broker_platform(self) -> Option<&'static str> {
        match self {
            Self::Instagram => Some("instagram"),
            Self::Tiktok => Some("tiktok"),
            Self::Reddit => Some("reddit"),
            _ => None,
        }
    }

    /// Why channels of this kind can no longer be added or polled, for
    /// kinds Sluice still recognises but has set aside (Reddit, unless the
    /// user has a data provider for it: see [`ChannelKind::broker_platform`]).
    pub fn unsupported(self) -> Option<&'static str> {
        match self {
            Self::Reddit => Some(crate::reddit::UNSUPPORTED_MESSAGE),
            Self::Goodreads => Some(crate::reviews::GOODREADS_UNSUPPORTED),
            _ => None,
        }
    }
}

impl std::fmt::Display for ChannelKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for ChannelKind {
    type Err = ChannelError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|k| k.as_str() == s)
            .ok_or_else(|| ChannelError::InvalidConfig(format!("unknown channel kind {s:?}")))
    }
}

/// Kind-specific configuration. Serialised adjacently tagged
/// (`{"kind": "reddit", "config": {...}}`); for a DB row use
/// [`ChannelConfig::kind`] + [`ChannelConfig::config_json`] and read back
/// with [`ChannelConfig::from_parts`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "config", rename_all = "snake_case")]
pub enum ChannelConfig {
    Rss(RssConfig),
    Website(WebsiteConfig),
    Reddit(RedditConfig),
    Youtube(YoutubeConfig),
    Github(GithubConfig),
    Hackernews(HackernewsConfig),
    Mastodon(MastodonConfig),
    Bluesky(BlueskyConfig),
    Lemmy(LemmyConfig),
    Worldnews(WorldnewsConfig),
    Keyword(KeywordConfig),
    Wikipedia(WikipediaConfig),
    Apod(ApodConfig),
    Podcast(PodcastConfig),
    Letterboxd(LetterboxdConfig),
    Goodreads(GoodreadsConfig),
    Instagram(InstagramConfig),
    Tiktok(TiktokConfig),
}

impl ChannelConfig {
    pub fn kind(&self) -> ChannelKind {
        match self {
            Self::Rss(_) => ChannelKind::Rss,
            Self::Website(_) => ChannelKind::Website,
            Self::Reddit(_) => ChannelKind::Reddit,
            Self::Youtube(_) => ChannelKind::Youtube,
            Self::Github(_) => ChannelKind::Github,
            Self::Hackernews(_) => ChannelKind::Hackernews,
            Self::Mastodon(_) => ChannelKind::Mastodon,
            Self::Bluesky(_) => ChannelKind::Bluesky,
            Self::Lemmy(_) => ChannelKind::Lemmy,
            Self::Worldnews(_) => ChannelKind::Worldnews,
            Self::Keyword(_) => ChannelKind::Keyword,
            Self::Wikipedia(_) => ChannelKind::Wikipedia,
            Self::Apod(_) => ChannelKind::Apod,
            Self::Podcast(_) => ChannelKind::Podcast,
            Self::Letterboxd(_) => ChannelKind::Letterboxd,
            Self::Goodreads(_) => ChannelKind::Goodreads,
            Self::Instagram(_) => ChannelKind::Instagram,
            Self::Tiktok(_) => ChannelKind::Tiktok,
        }
    }

    /// The kind-specific part, for a JSON column next to the kind column.
    pub fn config_json(&self) -> serde_json::Value {
        let mut whole = serde_json::to_value(self).expect("config serialises");
        whole
            .get_mut("config")
            .map(serde_json::Value::take)
            .unwrap_or(serde_json::Value::Null)
    }

    /// Rebuilds a config from its kind and [`Self::config_json`].
    pub fn from_parts(kind: ChannelKind, config: serde_json::Value) -> Result<Self, ChannelError> {
        serde_json::from_value(serde_json::json!({ "kind": kind, "config": config }))
            .map_err(|e| ChannelError::InvalidConfig(e.to_string()))
    }

    /// The data provider a channel of this config is read through: the
    /// config's `broker` (`auto` = the user's preferred provider for the
    /// platform), for Instagram, TikTok and broker-read Reddit; `None` for
    /// every other config (including Reddit channels set aside).
    pub fn broker(&self) -> Option<&str> {
        match self {
            Self::Instagram(c) => Some(c.broker.as_deref().unwrap_or(crate::brokered::AUTO)),
            Self::Tiktok(c) => Some(c.broker.as_deref().unwrap_or(crate::brokered::AUTO)),
            Self::Reddit(c) => c.broker.as_deref(),
            _ => None,
        }
    }

    /// Hours between polls the user chose, for kinds read through a data
    /// provider (`None`: the kind's default, see [`crate::brokered`]).
    pub fn interval_hours(&self) -> Option<u32> {
        match self {
            Self::Instagram(c) => c.interval_hours,
            Self::Tiktok(c) => c.interval_hours,
            Self::Reddit(c) => c.interval_hours,
            _ => None,
        }
        .filter(|h| *h > 0)
    }

    /// The minimum engagement a post needs to be emitted, for kinds that
    /// support a threshold.
    pub fn min_score(&self) -> Option<i64> {
        match self {
            Self::Reddit(c) => c.min_score,
            Self::Hackernews(c) => c.min_score,
            Self::Mastodon(c) => c.min_score,
            Self::Bluesky(c) => c.min_score,
            Self::Lemmy(c) => c.min_score,
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RssConfig {
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebsiteConfig {
    /// The page to watch (a blog index, a news listing).
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedditConfig {
    pub target: RedditTarget,
    #[serde(default)]
    pub sort: RedditSort,
    /// Only emit posts with at least this many upvotes (Reddit "score").
    /// With a threshold, the `top` listing of the past week is polled so a
    /// post is emitted on the first poll after it crosses the threshold.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_score: Option<i64>,
    /// The data provider the subreddit is read through (`auto`, or a broker
    /// id such as `anyapi`). Reddit closed its feeds and public API in late
    /// 2026: a Reddit channel without one is set aside (kept, never polled).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub broker: Option<String>,
    /// Posts asked for on each poll (the top 25, 100, 300...); `None` means
    /// [`crate::brokered::REDDIT_DEFAULT_LIMIT`]. Broker-read channels only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// With `sort: top`, the window ranked; `None` means the past week, or
    /// the day for broker-read channels polled daily.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeframe: Option<RedditTimeframe>,
    /// Hours between polls; `None` follows the budget planner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_hours: Option<u32>,
}

impl RedditConfig {
    /// A subreddit's hot listing, without a provider.
    pub fn subreddit(name: impl Into<String>) -> Self {
        Self {
            target: RedditTarget::Subreddit { name: name.into() },
            sort: RedditSort::Hot,
            min_score: None,
            broker: None,
            limit: None,
            timeframe: None,
            interval_hours: None,
        }
    }

    #[must_use]
    pub fn with_target(mut self, target: RedditTarget) -> Self {
        self.target = target;
        self
    }
}

/// The window of Reddit's `top` listing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RedditTimeframe {
    Hour,
    Day,
    #[default]
    Week,
    Month,
    Year,
    All,
}

impl RedditTimeframe {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hour => "hour",
            Self::Day => "day",
            Self::Week => "week",
            Self::Month => "month",
            Self::Year => "year",
            Self::All => "all",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RedditTarget {
    /// `r/name`; `name` may be a multireddit like `a+b`.
    Subreddit { name: String },
    /// `u/name`: the user's submissions.
    User { name: String },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RedditSort {
    #[default]
    Hot,
    New,
    Rising,
    /// Top of the past week.
    Top,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct YoutubeConfig {
    pub target: YoutubeTarget,
    /// Keep Shorts. When false they are still stored, but in the Filtered
    /// bin (reason `short`), so turning this back on brings them back.
    /// Only `false` is serialised: a config without it keeps Shorts.
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub include_shorts: bool,
}

impl YoutubeConfig {
    /// A channel or playlist with every upload, Shorts included.
    pub fn new(target: YoutubeTarget) -> Self {
        Self {
            target,
            include_shorts: true,
        }
    }
}

fn yes() -> bool {
    true
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde's skip_serializing_if signature
fn is_true(b: &bool) -> bool {
    *b
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum YoutubeTarget {
    /// A channel id (`UC…`): the canonical, fetchable form.
    Channel {
        id: String,
    },
    /// An `@handle` (without the `@`); resolved to a channel id.
    Handle {
        handle: String,
    },
    /// A legacy `/c/name` or `/user/name` path; resolved to a channel id.
    Custom {
        path: String,
    },
    Playlist {
        id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubConfig {
    pub owner: String,
    pub repo: String,
    pub track: GithubTrack,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum GithubTrack {
    Releases,
    Tags,
    /// Commits on `branch`, or the default branch when `None`.
    Commits {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        branch: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HackernewsConfig {
    #[serde(default)]
    pub list: HnList,
    /// Only emit stories with at least this many points. Each poll re-checks
    /// a lookback window (see `hackernews` module docs), so a story is
    /// emitted on the first poll after it crosses the threshold.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_score: Option<i64>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HnList {
    #[default]
    Front,
    Newest,
    Best,
    Show,
    Ask,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MastodonConfig {
    /// The instance's host, e.g. `mastodon.social`.
    pub instance: String,
    pub target: MastodonTarget,
    /// Only emit statuses with at least this many favourites + 2 × boosts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_score: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MastodonTarget {
    Account {
        /// The local username on `instance` (no `@`).
        username: String,
        /// The account id on `instance`, filled in by `resolve`. Without it
        /// the channel falls back to the account's RSS feed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },
    Hashtag {
        tag: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlueskyConfig {
    pub target: BlueskyTarget,
    /// Only emit posts with at least this many likes + 2 × (reposts + quotes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_score: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BlueskyTarget {
    /// A handle (`pfrazee.com`) or DID; `resolve` replaces a handle with the DID.
    Account {
        actor: String,
        /// The handle, kept for display after resolution.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        handle: Option<String>,
    },
    /// Posts tagged `#tag` (uses the unauthenticated search endpoint; see the
    /// `bluesky` module docs for caveats).
    Hashtag { tag: String },
    /// A custom feed (feed generator): `at://{did}/app.bsky.feed.generator/{rkey}`.
    /// `bsky.app/profile/{handle}/feed/{rkey}` is recognised with the handle
    /// in place of the DID; `resolve` replaces it.
    Feed {
        uri: String,
        /// The feed's name, kept for display after resolution.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    /// A list's posts: `at://{did}/app.bsky.graph.list/{rkey}`.
    List {
        uri: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LemmyConfig {
    /// The instance the channel is read through, e.g. `lemmy.world`:
    /// the community's (or user's) home instance when it answers, so
    /// `resolve` moves a community found through another instance home.
    pub instance: String,
    pub target: LemmyTarget,
    /// The listing polled; `None` means `hot` (`top_day` with a
    /// `min_score`) for a community, `new` for a user (see
    /// [`LemmyConfig::effective_sort`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort: Option<LemmySort>,
    /// Only emit posts with at least this score (upvotes − downvotes).
    /// Each poll also re-checks the newest posts, so a post is emitted on
    /// the first poll after it crosses the threshold.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_score: Option<i64>,
    /// Keep posts marked NSFW (and posts of NSFW communities). Off by default.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub include_nsfw: bool,
}

impl LemmyConfig {
    /// The sort actually polled.
    pub fn effective_sort(&self) -> LemmySort {
        self.sort.unwrap_or(match (&self.target, self.min_score) {
            (LemmyTarget::User { .. }, _) => LemmySort::New,
            (LemmyTarget::Community { .. }, Some(_)) => LemmySort::TopDay,
            (LemmyTarget::Community { .. }, None) => LemmySort::Hot,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LemmyTarget {
    /// A community: `name` on `instance`, or `name@host` for a community
    /// of another server read through `instance` (when its home instance
    /// isn't a Lemmy server that answers).
    Community { name: String },
    /// A user's posts: `name` on `instance`, or `name@host`.
    User { name: String },
}

impl LemmyTarget {
    pub fn name(&self) -> &str {
        match self {
            Self::Community { name } | Self::User { name } => name,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LemmySort {
    Hot,
    Active,
    New,
    TopDay,
    TopWeek,
    TopMonth,
}

impl LemmySort {
    /// The value of Lemmy's `sort` parameter.
    pub fn api_value(self) -> &'static str {
        match self {
            Self::Hot => "Hot",
            Self::Active => "Active",
            Self::New => "New",
            Self::TopDay => "TopDay",
            Self::TopWeek => "TopWeek",
            Self::TopMonth => "TopMonth",
        }
    }
}
pub use crate::worldnews::WorldnewsConfig;

pub use crate::apod::ApodConfig;
pub use crate::brokered::{InstagramConfig, TiktokConfig};
pub use crate::keyword::{KeywordConfig, KeywordSource};
pub use crate::podcast::PodcastConfig;
pub use crate::reviews::{GoodreadsConfig, LetterboxdConfig};
pub use crate::wikipedia::{WikiSection, WikipediaConfig, WikipediaTarget};

/// A channel: what's stored for it, plus what `resolve` learned.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChannelSpec {
    pub config: ChannelConfig,
    /// The URL `fetch` polls (informational for API kinds; for `rss` it's the feed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetch_url: Option<String>,
    /// A display title: a hint before resolution, the real title after.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_url: Option<String>,
}

impl ChannelSpec {
    pub fn new(config: ChannelConfig) -> Self {
        Self {
            config,
            fetch_url: None,
            title: None,
            site_url: None,
            icon_url: None,
        }
    }

    pub fn kind(&self) -> ChannelKind {
        self.config.kind()
    }
}

/// How sure [`crate::recognize`] is about a candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    /// A guess from a bare name ("woodworking" → r/woodworking). Prefer
    /// [`crate::search`] results for these inputs.
    Guess,
    Low,
    Medium,
    /// The input names this channel unambiguously (a full URL of that site).
    High,
}

/// One reading of the user's input.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Candidate {
    pub spec: ChannelSpec,
    /// Human description, e.g. "Subreddit r/woodworking".
    pub label: String,
    pub confidence: Confidence,
}

/// A result of [`crate::search`]: a channel found in a public directory.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchResult {
    pub candidate: Candidate,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_url: Option<String>,
    /// Subscribers / followers / members as reported by the directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub followers: Option<u64>,
    /// Which directory found it: "bluesky", "mastodon", "lemmy", "itunes", "guess".
    pub source: String,
}

/// What a channel needs to remember between polls. Store it as JSON.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FetchState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_modified: Option<String>,
    /// `website`: links already emitted, most recent first (capped).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub seen: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Enclosure {
    pub url: String,
    pub mime_type: Option<String>,
    pub size: Option<u64>,
}

/// One post, as fetched.
///
/// API kinds (reddit, hackernews, mastodon, bluesky) return every qualifying
/// post in their window on each poll, with current engagement: upsert by
/// `guid` to pick up new posts and refresh scores. Feed kinds return what the
/// feed holds; `website` returns only links not seen before.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FetchedPost {
    /// Stable unique id within the channel.
    pub guid: String,
    pub url: String,
    pub title: Option<String>,
    pub author: Option<String>,
    /// Unsanitised HTML; sanitise before display.
    pub content_html: Option<String>,
    pub published: Option<DateTime<Utc>>,
    /// The raw engagement number the source reports (see [`crate::score`]).
    pub engagement: Option<f64>,
    /// Normalised score (see [`crate::score`]).
    pub score: Option<f64>,
    /// Comments the source reports (Lemmy, Hacker News, Reddit).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comments: Option<u64>,
    pub comments_url: Option<String>,
    pub enclosures: Vec<Enclosure>,
    pub image: Option<String>,
    /// Social posts (Mastodon, Bluesky) and Lemmy: the author's avatar URL.
    /// For a boost or repost, the original author's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_avatar: Option<String>,
    /// Social posts and Lemmy: the author's handle, `@user@instance` or `@handle`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_handle: Option<String>,
    /// Aggregate kinds (`worldnews`): where the post came from, as
    /// `outlet_id/region` (see [`crate::worldnews`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    /// Kind-specific structured data clients render (a podcast episode's
    /// duration and chapters, a review's rating, APOD's media, Wikipedia's
    /// events...). A JSON object with a `type` naming its shape; see the
    /// kind's module and docs/API.md ("Entry extras").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra: Option<serde_json::Value>,
}

impl FetchedPost {
    pub(crate) fn new(guid: impl Into<String>, url: impl Into<String>) -> Self {
        Self {
            guid: guid.into(),
            url: url.into(),
            title: None,
            author: None,
            content_html: None,
            published: None,
            engagement: None,
            score: None,
            comments: None,
            comments_url: None,
            enclosures: Vec::new(),
            image: None,
            author_avatar: None,
            author_handle: None,
            origin: None,
            extra: None,
        }
    }

    pub(crate) fn with_engagement(mut self, engagement: f64) -> Self {
        self.engagement = Some(engagement);
        self.score = Some(crate::score::normalize(engagement));
        self
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FetchOutcome {
    pub posts: Vec<FetchedPost>,
    /// Pass to the next [`crate::fetch`].
    pub state: FetchState,
    /// The server said nothing changed (conditional GET).
    pub not_modified: bool,
    /// The channel's current title, when the response carries one.
    pub title: Option<String>,
    /// Something worth surfacing, e.g. a fallback that lost scores.
    pub note: Option<String>,
}

impl FetchOutcome {
    pub(crate) fn posts(posts: Vec<FetchedPost>, state: FetchState) -> Self {
        Self {
            posts,
            state,
            not_modified: false,
            title: None,
            note: None,
        }
    }

    pub(crate) fn not_modified(state: &FetchState) -> Self {
        Self {
            posts: Vec::new(),
            state: state.clone(),
            not_modified: true,
            title: None,
            note: None,
        }
    }
}
