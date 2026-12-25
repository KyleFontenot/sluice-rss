//! Rows as stored. API layers convert these into their own wire formats.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct User {
    pub id: i64,
    pub username: String,
    pub password_hash: String,
    pub is_admin: bool,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct ApiToken {
    pub id: i64,
    pub name: String,
    pub created_at: String,
    pub last_used_at: Option<String>,
}

/// A Feed: a set of channels the user puts together ("Morning",
/// "Woodworking"), each with settings of its own in that Feed.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Feed {
    pub id: i64,
    pub user_id: i64,
    pub title: String,
    pub position: i64,
    /// Share the Feed out by the channels' weights.
    pub use_proportions: bool,
    /// `chronological`, `diverse` or `strictly_diverse`.
    #[sqlx(rename = "ordering")]
    pub order: String,
    /// Show more than a channel's share when there's nothing else to show.
    pub allow_quantity_overflow: bool,
}

/// Ways a Feed can be ordered.
pub const FEED_ORDERS: [&str; 3] = ["chronological", "diverse", "strictly_diverse"];

/// A channel's place in a Feed, with its settings there.
#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow)]
pub struct Membership {
    pub feed_id: i64,
    pub channel_id: i64,
    /// How much of the Feed the channel gets, relative to the others (> 0).
    pub weight: f64,
    /// AI triage in this Feed only: off, flag or hide; `None` follows the channel.
    pub ai_triage: Option<String>,
    pub position: i64,
}

/// One input stream Sluice polls (an RSS or Atom feed today), or one of the
/// pseudo-channels holding saved pages and digests.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Channel {
    pub id: i64,
    pub user_id: i64,
    /// The Feed Miniflux and Google Reader clients see first; always one of
    /// the channel's Feeds, `None` when it is in none.
    pub home_feed_id: Option<i64>,
    /// Where the channel is fetched from (the feed document's URL).
    pub feed_url: String,
    pub site_url: Option<String>,
    pub title: Option<String>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub last_checked_at: Option<String>,
    pub next_check_at: Option<String>,
    pub error_count: i64,
    pub last_error: Option<String>,
    pub created_at: String,
    pub disabled: bool,
    /// Fetch the full article for new entries.
    pub full_text: bool,
    /// CSS selector for the article body; automatic extraction when unset.
    pub scraper_selector: Option<String>,
    /// Stored role: [`REGULAR_KIND`], [`SAVED_KIND`] or [`DIGEST_KIND`].
    pub kind: String,
    /// AI triage for this channel: off, flag or hide; `None` follows the user's setting.
    pub ai_triage: Option<String>,
    /// The channel's icon, in the `icons` table.
    pub icon_id: Option<i64>,
    /// When Sluice last looked for an icon, found or not.
    pub icon_checked_at: Option<String>,
    /// What the channel is: `rss` (fetched through the feed pipeline), or
    /// one of the kinds sluice-channels fetches (`website`, `youtube`,
    /// `github`, `hackernews`, `mastodon`, `bluesky`, `lemmy`), `reddit`
    /// (set aside: kept, never fetched; see [`Channel::is_retired`]), or
    /// `newsletter` (received by email, never fetched).
    pub channel_type: String,
    /// Kind-specific configuration (JSON); `None` for `rss`.
    pub config: Option<String>,
    /// What the fetcher keeps between polls (JSON); `None` for `rss`.
    pub fetch_state: Option<String>,
    /// Other keys the channel answers to in lookups (JSON array of
    /// strings), e.g. the YouTube handle a channel id was resolved from.
    pub lookup_keys: Option<String>,
}

impl Channel {
    /// [`Channel::lookup_keys`] as a list.
    pub fn extra_lookup_keys(&self) -> Vec<String> {
        self.lookup_keys
            .as_deref()
            .and_then(|k| serde_json::from_str(k).ok())
            .unwrap_or_default()
    }
}

/// The channel type of plain feeds.
pub const RSS_TYPE: &str = "rss";

/// The channel type of newsletters received by email: never polled, its
/// entries arrive through the inbound email endpoint.
pub const NEWSLETTER_TYPE: &str = "newsletter";

/// Channel types Sluice no longer polls (Reddit closed its feeds and
/// public API in late 2026). Their channels and entries are kept.
pub const RETIRED_TYPES: &[&str] = &["reddit"];

/// A channel icon. Shared by every channel whose icon has the same bytes.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Icon {
    pub id: i64,
    /// Hex SHA-256 of `data`.
    pub hash: String,
    pub mime_type: String,
    pub data: Vec<u8>,
    pub created_at: String,
}

/// Channel roles as stored. Only [`REGULAR_KIND`] channels are fetched.
/// Regular channels keep the stored value `feed` from before channels and
/// Feeds were separate (changing it would mean rebuilding the table); APIs
/// show it as `regular` (see [`Channel::kind_name`]).
pub const REGULAR_KIND: &str = "feed";
pub const SAVED_KIND: &str = "saved";
pub const DIGEST_KIND: &str = "digest";

impl Channel {
    /// Whether this is a regular channel (fetched by the scheduler, unless
    /// it is a newsletter, which arrives by email: see [`Channel::is_polled`]).
    pub fn is_fetched(&self) -> bool {
        self.kind == REGULAR_KIND
    }

    /// Whether the scheduler polls this channel for new entries.
    pub fn is_polled(&self) -> bool {
        self.is_fetched() && !self.is_newsletter() && !self.is_retired()
    }

    /// A channel of a type Sluice has set aside ([`RETIRED_TYPES`]): kept
    /// with its entries, never polled. A Reddit channel whose config names
    /// a data provider (`broker`) is read through it, so isn't retired.
    pub fn is_retired(&self) -> bool {
        RETIRED_TYPES.contains(&self.channel_type.as_str()) && !self.has_broker()
    }

    /// The channel's config names a data provider (`"broker": ...`).
    pub fn has_broker(&self) -> bool {
        self.config
            .as_deref()
            .and_then(|c| serde_json::from_str::<serde_json::Value>(c).ok())
            .is_some_and(|v| v.get("broker").is_some_and(|b| !b.is_null()))
    }

    /// A newsletter received by email.
    pub fn is_newsletter(&self) -> bool {
        self.channel_type == NEWSLETTER_TYPE
    }

    /// A plain RSS, Atom or JSON feed, fetched through the feed pipeline.
    pub fn is_rss(&self) -> bool {
        self.channel_type == RSS_TYPE
    }

    /// The channel's role as APIs show it: `regular`, `saved` or `digest`.
    pub fn kind_name(&self) -> &str {
        if self.kind == REGULAR_KIND {
            "regular"
        } else {
            &self.kind
        }
    }

    /// The title to show: the stored title, else the site or feed URL.
    pub fn display_title(&self) -> &str {
        self.title
            .as_deref()
            .filter(|t| !t.trim().is_empty())
            .or(self.site_url.as_deref())
            .unwrap_or(&self.feed_url)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EntryStatus {
    Unread,
    Read,
    Removed,
}

impl EntryStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unread => "unread",
            Self::Read => "read",
            Self::Removed => "removed",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "unread" => Some(Self::Unread),
            "read" => Some(Self::Read),
            "removed" => Some(Self::Removed),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Enclosure {
    pub url: String,
    pub mime_type: String,
    #[serde(default)]
    pub size: i64,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Entry {
    pub id: i64,
    pub user_id: i64,
    pub channel_id: i64,
    pub guid: String,
    pub url: String,
    pub title: String,
    pub author: Option<String>,
    pub content: String,
    /// Always set by Sluice (falls back to the time first seen).
    pub published_at: String,
    /// When Sluice first stored the entry.
    pub created_at: String,
    pub changed_at: String,
    pub status: String,
    pub starred: bool,
    pub comments_url: Option<String>,
    pub enclosures: Option<String>,
    /// Why the entry is in the Filtered bin, if it is.
    pub filtered_reason: Option<String>,
    pub duplicate_of: Option<i64>,
    pub score: i64,
    pub skip_ai: bool,
    pub full_text_at: Option<String>,
    pub pruned_at: Option<String>,
    /// When the entry was saved for later.
    pub saved_at: Option<String>,
    /// AI triage: `done`, `failed`, `skipped`, or `None` when not looked at.
    pub ai_state: Option<String>,
    /// keep, ad or low_value.
    pub ai_verdict: Option<String>,
    pub ai_confidence: Option<f64>,
    pub ai_reason: Option<String>,
    pub summary: Option<String>,
    /// Raw engagement the source reports (points, upvotes, likes...).
    pub engagement: Option<f64>,
    /// Comments the source reports (Lemmy, Hacker News).
    pub comment_count: Option<i64>,
    /// Whether the feed's text is next to nothing (a "Comments" link, a
    /// one-line teaser); `None` when not looked at.
    pub thin: Option<bool>,
    /// Automatic full-text fetches tried (for thin entries).
    pub full_text_attempts: i64,
    /// Social posts: the author's avatar URL.
    pub author_avatar: Option<String>,
    /// Social posts: the author's handle (`@user@instance`, `@handle`).
    pub author_handle: Option<String>,
    /// A social post (Mastodon, Bluesky...): no title; shown by its author
    /// and text.
    pub social: bool,
    /// YouTube videos: `video`, `short`, `live` or `upcoming`; `None` for
    /// other entries and videos not looked at yet.
    pub video_kind: Option<String>,
    /// YouTube videos: the length, when known.
    pub duration_seconds: Option<i64>,
    /// A digest, briefing or catch-up: what it covers (JSON, see
    /// [`crate::DigestMeta`]).
    pub digest_meta: Option<String>,
    /// A post covered by a channel digest: that digest's entry.
    pub in_digest: Option<i64>,
    /// How prominently to show it: 0 normal, 1 notable, 2 top story
    /// (fading), 3 top story (world news sets it; see migration 0020).
    #[sqlx(default)]
    pub prominence: i64,
}

impl Entry {
    pub fn status(&self) -> EntryStatus {
        EntryStatus::parse(&self.status).unwrap_or(EntryStatus::Unread)
    }

    pub fn enclosures(&self) -> Vec<Enclosure> {
        self.enclosures
            .as_deref()
            .and_then(|json| serde_json::from_str(json).ok())
            .unwrap_or_default()
    }

    /// Rough reading time in minutes at 265 words per minute, as Miniflux does.
    pub fn reading_time(&self) -> i64 {
        let mut words = 0usize;
        let mut in_tag = false;
        let mut in_word = false;
        for c in self.content.chars() {
            match c {
                '<' => {
                    in_tag = true;
                    in_word = false;
                }
                '>' => in_tag = false,
                _ if in_tag => {}
                c if c.is_whitespace() => in_word = false,
                _ => {
                    if !in_word {
                        words += 1;
                        in_word = true;
                    }
                }
            }
        }
        i64::try_from(words.div_ceil(265)).unwrap_or(i64::MAX)
    }
}

/// An entry as parsed from a feed, before it is stored.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NewEntry {
    pub guid: String,
    pub url: String,
    pub title: String,
    pub author: Option<String>,
    pub content: String,
    pub published_at: Option<String>,
    pub comments_url: Option<String>,
    pub enclosures: Vec<Enclosure>,
    /// Raw engagement the source reports, for channel types that have one.
    pub engagement: Option<f64>,
    /// Comments the source reports, for channel types that have them.
    pub comment_count: Option<i64>,
    /// Social posts: the author's avatar URL and handle.
    pub author_avatar: Option<String>,
    pub author_handle: Option<String>,
    /// A social post; its title is empty.
    pub social: bool,
    /// Decisions made by the ingest pipeline (dedup, rules) before storing.
    pub ingest: Ingest,
}

/// How a new entry is stored. Only applies when the entry is first inserted.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Ingest {
    pub canonical_url: Option<String>,
    pub fingerprint: Option<String>,
    /// Defaults to unread.
    pub status: Option<EntryStatus>,
    pub starred: bool,
    pub score: i64,
    pub filtered_reason: Option<String>,
    pub duplicate_of: Option<i64>,
    pub skip_ai: bool,
    /// Whether the content is thin (see [`Entry::thin`]). Also refreshed
    /// when a refresh changes the content.
    pub thin: Option<bool>,
}

/// A rule as stored. Matching lives in sluice-sources.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Rule {
    pub id: i64,
    pub name: String,
    pub enabled: bool,
    /// Scope: one channel, or the channels of one Feed; neither means all.
    pub channel_id: Option<i64>,
    pub feed_id: Option<i64>,
    pub field: String,
    pub match_type: String,
    pub pattern: String,
    pub action: String,
    pub position: i64,
    pub created_at: String,
}

/// Retention settings at one scope. `None` inherits; `Some(0)` means never.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, sqlx::FromRow)]
pub struct Retention {
    /// Remove read entries first seen more than this many days ago.
    pub keep_read_days: Option<i64>,
    /// Remove unread entries first seen more than this many days ago.
    pub expire_unread_days: Option<i64>,
    /// Keep at most this many entries per channel.
    pub keep_last: Option<i64>,
    /// When subscribing, store entries published longer ago than this as read.
    pub stale_after_days: Option<i64>,
}

impl Retention {
    /// Built-in defaults, used where the user has set nothing.
    pub const DEFAULT: Self = Self {
        keep_read_days: Some(60),
        expire_unread_days: Some(180),
        keep_last: Some(0),
        stale_after_days: Some(14),
    };

    /// Fills unset fields from `parent`.
    pub fn or(self, parent: Self) -> Self {
        Self {
            keep_read_days: self.keep_read_days.or(parent.keep_read_days),
            expire_unread_days: self.expire_unread_days.or(parent.expire_unread_days),
            keep_last: self.keep_last.or(parent.keep_last),
            stale_after_days: self.stale_after_days.or(parent.stale_after_days),
        }
    }

    /// A field's effective value: `None` for "never".
    pub fn days(value: Option<i64>) -> Option<i64> {
        value.filter(|v| *v > 0)
    }
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Change {
    pub seq: i64,
    /// entry, channel, feed or membership.
    pub object_type: String,
    /// For a membership, its Feed.
    pub object_id: i64,
    /// For a membership, its channel.
    pub object_id2: Option<i64>,
    pub op: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reading_time_ignores_markup() {
        let words = vec!["word"; 530].join(" ");
        let entry = Entry {
            id: 1,
            user_id: 1,
            channel_id: 1,
            guid: "g".into(),
            url: "u".into(),
            title: String::new(),
            author: None,
            content: format!("<p class=\"a b c\">{words}</p>"),
            published_at: String::new(),
            created_at: String::new(),
            changed_at: String::new(),
            status: "unread".into(),
            starred: false,
            comments_url: None,
            enclosures: None,
            filtered_reason: None,
            duplicate_of: None,
            score: 0,
            skip_ai: false,
            full_text_at: None,
            pruned_at: None,
            saved_at: None,
            ai_state: None,
            ai_verdict: None,
            ai_confidence: None,
            ai_reason: None,
            summary: None,
            engagement: None,
            comment_count: None,
            thin: None,
            full_text_attempts: 0,
            author_avatar: None,
            author_handle: None,
            social: false,
            video_kind: None,
            duration_seconds: None,
            digest_meta: None,
            in_digest: None,
            prominence: 0,
        };
        assert_eq!(entry.reading_time(), 2);
    }
}
