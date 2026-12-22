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
}

impl Feed {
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
#[derive(Debug, Clone, PartialEq)]
pub struct NewEntry {
    pub guid: String,
    pub url: String,
    pub title: String,
    pub author: Option<String>,
    pub content: String,
    pub published_at: Option<String>,
    pub comments_url: Option<String>,
    pub enclosures: Vec<Enclosure>,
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
        };
        assert_eq!(entry.reading_time(), 2);
    }
}
