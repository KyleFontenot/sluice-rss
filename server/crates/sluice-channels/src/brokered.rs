//! Channels read through a data provider ("broker"): Instagram accounts,
//! TikTok accounts and (since Reddit closed its feeds) subreddits.
//!
//! These platforms have no public feed or API Sluice can read on its own.
//! Third-party data APIs (AnyAPI and others, see the `sluice-brokers`
//! crate) sell the same posts per request; each Sluice owner brings their
//! own key and pays the provider. This module holds what Sluice knows about
//! such channels without the network: their configs, titles, addresses and
//! default polling intervals. The fetching lives in `sluice-brokers` and the
//! engine, which own the keys, caps and usage records:
//! [`crate::fetch_with`] refuses these kinds with
//! [`crate::ChannelError::Unsupported`] ([`NEEDS_PROVIDER`]).

use serde::{Deserialize, Serialize};

use crate::{ChannelConfig, ChannelSpec, RedditConfig, RedditTarget};

/// `broker` value meaning "the user's preferred provider for the platform".
pub const AUTO: &str = "auto";

/// Default hours between polls of an Instagram or TikTok account: each
/// poll is a paid call, and most accounts post a few times a day at most.
pub const SOCIAL_DEFAULT_INTERVAL_HOURS: u32 = 6;
/// Default hours between polls of a subreddit when no plan applies.
pub const REDDIT_DEFAULT_INTERVAL_HOURS: u32 = 24;
/// Posts asked for on each poll of a subreddit by default.
pub const REDDIT_DEFAULT_LIMIT: u32 = 25;
/// Most posts asked for on one poll of a subreddit.
pub const REDDIT_MAX_LIMIT: u32 = 1000;

/// Why a channel of these kinds can't be read: no provider configured.
pub const NEEDS_PROVIDER: &str = "This channel is read through a data provider (AnyAPI or another). Add your own key in Settings → Data providers";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstagramConfig {
    /// The account's username, without `@`.
    pub handle: String,
    /// The provider to read it through; `None` means [`AUTO`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub broker: Option<String>,
    /// Hours between polls; `None` means [`SOCIAL_DEFAULT_INTERVAL_HOURS`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_hours: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TiktokConfig {
    /// The account's username, without `@`.
    pub handle: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub broker: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_hours: Option<u32>,
}

impl InstagramConfig {
    pub fn new(handle: impl Into<String>) -> Self {
        Self {
            handle: handle.into(),
            broker: None,
            interval_hours: None,
        }
    }
}

impl TiktokConfig {
    pub fn new(handle: impl Into<String>) -> Self {
        Self {
            handle: handle.into(),
            broker: None,
            interval_hours: None,
        }
    }
}

/// Instagram usernames: letters, digits, `.` and `_`, at most 30.
pub fn is_instagram_handle(s: &str) -> bool {
    (1..=30).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_')
        && !s.starts_with('.')
        && !s.ends_with('.')
}

/// TikTok usernames: letters, digits, `.` and `_`, 2 to 24.
pub fn is_tiktok_handle(s: &str) -> bool {
    (2..=24).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_')
        && !s.ends_with('.')
}

pub fn instagram_url(handle: &str) -> String {
    format!("https://www.instagram.com/{handle}/")
}

pub fn tiktok_url(handle: &str) -> String {
    format!("https://www.tiktok.com/@{handle}")
}

/// A title hint shown before the first poll names the account.
pub fn title(config: &ChannelConfig) -> Option<String> {
    Some(match config {
        ChannelConfig::Instagram(c) => format!("@{} on Instagram", c.handle),
        ChannelConfig::Tiktok(c) => format!("@{} on TikTok", c.handle),
        _ => return None,
    })
}

/// Resolution needs no network: the address follows from the handle (the
/// account's name and avatar come with the first poll).
pub fn resolve(config: &ChannelConfig) -> ChannelSpec {
    let site = match config {
        ChannelConfig::Instagram(c) => Some(instagram_url(&c.handle)),
        ChannelConfig::Tiktok(c) => Some(tiktok_url(&c.handle)),
        _ => None,
    };
    ChannelSpec {
        config: config.clone(),
        fetch_url: site.clone(),
        title: title(config),
        site_url: site,
        icon_url: None,
    }
}

/// Default hours between polls for a broker-read config.
pub fn default_interval_hours(config: &ChannelConfig) -> u32 {
    match config {
        ChannelConfig::Reddit(_) => REDDIT_DEFAULT_INTERVAL_HOURS,
        _ => SOCIAL_DEFAULT_INTERVAL_HOURS,
    }
}

/// The subreddit a Reddit config reads, when it is one (users can't be
/// read through a provider).
pub fn subreddit(c: &RedditConfig) -> Option<&str> {
    match &c.target {
        RedditTarget::Subreddit { name } => Some(name),
        RedditTarget::User { .. } => None,
    }
}

/// Why a Reddit user can't be followed even with a provider.
pub const REDDIT_USERS_UNSUPPORTED: &str =
    "Reddit users can't be followed: data providers only offer subreddits";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles() {
        assert!(is_instagram_handle("nasa"));
        assert!(is_instagram_handle("natgeo_travel.photos"));
        assert!(!is_instagram_handle(".nasa"));
        assert!(!is_instagram_handle("has space"));
        assert!(is_tiktok_handle("nasa"));
        assert!(!is_tiktok_handle("x"));
    }

    #[test]
    fn resolves_offline() {
        let spec = resolve(&ChannelConfig::Instagram(InstagramConfig::new("nasa")));
        assert_eq!(
            spec.site_url.as_deref(),
            Some("https://www.instagram.com/nasa/")
        );
        assert_eq!(spec.title.as_deref(), Some("@nasa on Instagram"));
        assert_eq!(spec.config.broker(), Some(AUTO));
        let tt = resolve(&ChannelConfig::Tiktok(TiktokConfig::new("nasa")));
        assert_eq!(tt.site_url.as_deref(), Some("https://www.tiktok.com/@nasa"));
    }
}
