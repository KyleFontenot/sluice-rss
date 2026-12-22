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

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Category {
    pub id: i64,
    pub user_id: i64,
    pub title: String,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Feed {
    pub id: i64,
    pub user_id: i64,
    pub category_id: Option<i64>,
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
    /// `feed` (fetched), `saved` (pages saved by URL) or `digest`.
    pub kind: String,
    /// AI triage for this feed: off, flag or hide; `None` follows the user's setting.
    pub ai_triage: Option<String>,
    /// The feed's icon, in the `icons` table.
    pub icon_id: Option<i64>,
    /// When Sluice last looked for an icon, found or not.
    pub icon_checked_at: Option<String>,
}

/// A feed icon. Shared by every feed whose icon has the same bytes.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Icon {
    pub id: i64,
    /// Hex SHA-256 of `data`.
    pub hash: String,
    pub mime_type: String,
    pub data: Vec<u8>,
    pub created_at: String,
}

/// Kinds of feed. Only [`FEED_KIND`] feeds are fetched.
pub const FEED_KIND: &str = "feed";
pub const SAVED_KIND: &str = "saved";
pub const DIGEST_KIND: &str = "digest";

impl Feed {
    /// Whether the scheduler fetches this feed.
    pub fn is_fetched(&self) -> bool {
        self.kind == FEED_KIND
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
    pub feed_id: i64,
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
}

/// A rule as stored. Matching lives in sluice-sources.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Rule {
    pub id: i64,
    pub name: String,
    pub enabled: bool,
    pub feed_id: Option<i64>,
    pub category_id: Option<i64>,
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
    /// Keep at most this many entries per feed.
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
    pub object_type: String,
    pub object_id: i64,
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
            feed_id: 1,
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
        };
        assert_eq!(entry.reading_time(), 2);
    }
}
