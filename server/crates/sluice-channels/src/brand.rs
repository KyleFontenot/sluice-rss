//! Which service a channel belongs to, for clients that label posts with a
//! brand mark, and which channels carry social posts (status updates with no
//! title of their own).
//!
//! Both are derived from what is stored for a channel (its type, feed URL and
//! site URL) without network access, so they also apply to plain feeds that
//! happen to come from those services (`https://mastodon.social/@user.rss`,
//! `https://bsky.app/profile/{handle}/rss`, a Nitter instance's
//! `/{user}/rss`).

use url::Url;

use crate::lemmy;
use crate::recognize::KNOWN_MASTODON;

/// A social network whose posts have no titles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Network {
    Mastodon,
    Bluesky,
    /// X/Twitter, read through a Nitter-style RSS bridge.
    Twitter,
}

impl Network {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mastodon => "mastodon",
            Self::Bluesky => "bluesky",
            Self::Twitter => "twitter",
        }
    }
}

/// A plain feed recognised as one account's (or hashtag's) social posts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SocialFeed {
    pub network: Network,
    /// The account's handle (`@user@instance`, `@alice.bsky.social`,
    /// `@user`), when the feed is one account's.
    pub handle: Option<String>,
}

/// Nitter instances and other Twitter-to-RSS bridges with `/{user}/rss` feeds.
const NITTER_HOSTS: &[&str] = &[
    "nitter.net",
    "nitter.poast.org",
    "nitter.privacydev.net",
    "nitter.cz",
    "nitter.space",
    "xcancel.com",
    "twiiit.com",
];

fn host_of(url: &str) -> Option<String> {
    let url = Url::parse(url).ok()?;
    let host = url.host_str()?.to_ascii_lowercase();
    Some(host.strip_prefix("www.").unwrap_or(&host).to_owned())
}

fn segments(url: &Url) -> Vec<&str> {
    url.path_segments()
        .map(|s| s.filter(|p| !p.is_empty()).collect())
        .unwrap_or_default()
}

fn is_name(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

/// Recognises a plain feed URL as a social account's (or hashtag's) feed.
pub fn social_feed(feed_url: &str) -> Option<SocialFeed> {
    let url = Url::parse(feed_url).ok()?;
    let host = host_of(feed_url)?;
    let segs = segments(&url);
    if host == "bsky.app" {
        // https://bsky.app/profile/{handle or did}/rss
        if let ["profile", actor, "rss"] = segs.as_slice() {
            let handle = (!actor.starts_with("did:")).then(|| format!("@{actor}"));
            return Some(SocialFeed {
                network: Network::Bluesky,
                handle,
            });
        }
        return None;
    }
    if NITTER_HOSTS.contains(&host.as_str()) || host.starts_with("nitter.") {
        if let [user, "rss"] = segs.as_slice()
            && is_name(user)
        {
            return Some(SocialFeed {
                network: Network::Twitter,
                handle: Some(format!("@{user}")),
            });
        }
        return None;
    }
    let mastodon = |user: &str| SocialFeed {
        network: Network::Mastodon,
        handle: Some(format!("@{user}@{host}")),
    };
    match segs.as_slice() {
        // Mastodon: /@user.rss; GoToSocial: /@user/feed.rss; also /users/user.rss.
        [user] if user.starts_with('@') && user.ends_with(".rss") => {
            let user = user.trim_start_matches('@').trim_end_matches(".rss");
            is_name(user).then(|| mastodon(user))
        }
        [user, "feed.rss"] if user.starts_with('@') => {
            let user = user.trim_start_matches('@');
            is_name(user).then(|| mastodon(user))
        }
        ["users", user] if user.ends_with(".rss") => {
            let user = user.trim_end_matches(".rss");
            is_name(user).then(|| mastodon(user))
        }
        // Hashtag feeds only on servers known to be Mastodon: plenty of
        // blogs have /tags/{tag}.rss too.
        ["tags", tag] if tag.ends_with(".rss") && KNOWN_MASTODON.contains(&host.as_str()) => {
            Some(SocialFeed {
                network: Network::Mastodon,
                handle: None,
            })
        }
        _ => None,
    }
}

/// Whether a channel's posts are social posts (no titles; an author with an
/// avatar and a handle): `mastodon` and `bluesky` channels, and plain feeds
/// [`social_feed`] recognises.
pub fn is_social(channel_type: &str, feed_url: &str) -> bool {
    match channel_type {
        "mastodon" | "bluesky" | "instagram" | "tiktok" => true,
        "rss" => social_feed(feed_url).is_some(),
        _ => false,
    }
}

/// The brand a channel is labelled with: `mastodon`, `bluesky`, `twitter`,
/// `lemmy`, `reddit`, `youtube`, `hackernews`, `github`, `substack`,
/// `lobsters`, `medium`, `wikipedia`, `nasa` (APOD), `podcast`,
/// `letterboxd`, `goodreads`, `instagram`, `tiktok`, or `rss` for any other feed and `web` for
/// watched pages, keyword watches and pages saved by URL.
pub fn brand(channel_type: &str, feed_url: &str, site_url: Option<&str>) -> &'static str {
    match channel_type {
        "mastodon" => return "mastodon",
        "bluesky" => return "bluesky",
        "reddit" => return "reddit",
        "youtube" => return "youtube",
        "hackernews" => return "hackernews",
        "github" => return "github",
        "lemmy" => return "lemmy",
        "wikipedia" => return "wikipedia",
        "apod" => return "nasa",
        "podcast" => return "podcast",
        "letterboxd" => return "letterboxd",
        "goodreads" => return "goodreads",
        "instagram" => return "instagram",
        "tiktok" => return "tiktok",
        _ => {}
    }
    if channel_type == "rss"
        && let Some(social) = social_feed(feed_url)
    {
        return social.network.as_str();
    }
    for url in [Some(feed_url), site_url].into_iter().flatten() {
        if let Some(host) = host_of(url)
            && let Some(brand) = host_brand(&host)
        {
            return brand;
        }
    }
    if channel_type == "rss" { "rss" } else { "web" }
}

fn host_brand(host: &str) -> Option<&'static str> {
    let is = |domain: &str| host == domain || host.ends_with(&format!(".{domain}"));
    Some(if is("substack.com") {
        "substack"
    } else if is("lobste.rs") {
        "lobsters"
    } else if is("medium.com") {
        "medium"
    } else if host == "news.ycombinator.com" || host == "hnrss.org" {
        "hackernews"
    } else if is("github.com") {
        "github"
    } else if is("youtube.com") || host == "youtu.be" {
        "youtube"
    } else if is("reddit.com") {
        "reddit"
    } else if host == "bsky.app" {
        "bluesky"
    } else if KNOWN_MASTODON.contains(&host) {
        "mastodon"
    } else if lemmy::is_known(host) {
        "lemmy"
    } else if is("instagram.com") {
        "instagram"
    } else if is("tiktok.com") {
        "tiktok"
    } else if host == "twitter.com" || host == "x.com" {
        "twitter"
    } else {
        return None;
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn social_feeds_are_recognised() {
        let m = social_feed("https://mastodon.social/@Gargron.rss").unwrap();
        assert_eq!(m.network, Network::Mastodon);
        assert_eq!(m.handle.as_deref(), Some("@Gargron@mastodon.social"));
        let g = social_feed("https://gts.example.org/@me/feed.rss").unwrap();
        assert_eq!(g.handle.as_deref(), Some("@me@gts.example.org"));
        let b = social_feed("https://bsky.app/profile/pfrazee.com/rss").unwrap();
        assert_eq!(b.network, Network::Bluesky);
        assert_eq!(b.handle.as_deref(), Some("@pfrazee.com"));
        let d = social_feed("https://bsky.app/profile/did:plc:abc/rss").unwrap();
        assert_eq!(d.handle, None);
        let n = social_feed("https://nitter.net/rustlang/rss").unwrap();
        assert_eq!(n.network, Network::Twitter);
        assert_eq!(n.handle.as_deref(), Some("@rustlang"));
        assert!(social_feed("https://fosstodon.org/tags/rust.rss").is_some());
        // Not social: ordinary blog feeds, unknown servers' tag feeds.
        assert!(social_feed("https://blog.example.com/tags/rust.rss").is_none());
        assert!(social_feed("https://blog.example.com/feed.xml").is_none());
        assert!(social_feed("https://medium.com/feed/@someone").is_none());
        assert!(social_feed("https://bsky.app/profile/x").is_none());
    }

    #[test]
    fn is_social_by_type_and_feed() {
        assert!(is_social(
            "mastodon",
            "https://mastodon.social/@a#mastodon:x"
        ));
        assert!(is_social("bluesky", "https://bsky.app/profile/a"));
        assert!(is_social("rss", "https://hachyderm.io/@a.rss"));
        assert!(!is_social("rss", "https://example.com/feed"));
        assert!(!is_social("reddit", "https://www.reddit.com/r/rust/"));
        assert!(!is_social(
            "lemmy",
            "https://lemmy.ca/c/woodworking#lemmy:x"
        ));
    }

    #[test]
    fn brands() {
        let cases = [
            (
                "mastodon",
                "https://fosstodon.org/tags/rust#mastodon:x",
                None,
                "mastodon",
            ),
            (
                "bluesky",
                "https://bsky.app/profile/a#bluesky:x",
                None,
                "bluesky",
            ),
            (
                "reddit",
                "https://www.reddit.com/r/rust/#reddit:x",
                None,
                "reddit",
            ),
            (
                "youtube",
                "https://www.youtube.com/channel/x",
                None,
                "youtube",
            ),
            (
                "hackernews",
                "https://news.ycombinator.com/#hn",
                None,
                "hackernews",
            ),
            ("github", "https://github.com/a/b#github", None, "github"),
            (
                "lemmy",
                "https://lemmy.ca/c/woodworking#lemmy:x",
                None,
                "lemmy",
            ),
            ("rss", "https://lemmy.world/feeds/c/rust.xml", None, "lemmy"),
            ("rss", "https://example.substack.com/feed", None, "substack"),
            ("rss", "https://substack.com/@x/feed", None, "substack"),
            ("rss", "https://lobste.rs/rss", None, "lobsters"),
            ("rss", "https://medium.com/feed/@x", None, "medium"),
            ("rss", "https://hnrss.org/frontpage", None, "hackernews"),
            ("rss", "https://www.reddit.com/r/rust/.rss", None, "reddit"),
            ("rss", "https://mastodon.social/@a.rss", None, "mastodon"),
            ("rss", "https://bsky.app/profile/a.com/rss", None, "bluesky"),
            ("rss", "https://nitter.net/a/rss", None, "twitter"),
            (
                "rss",
                "https://feeds.example.com/x",
                Some("https://github.com/o/r"),
                "github",
            ),
            ("rss", "https://blog.example.com/feed", None, "rss"),
            ("website", "https://blog.example.com/", None, "web"),
        ];
        for (kind, feed, site, want) in cases {
            assert_eq!(brand(kind, feed, site), want, "{kind} {feed}");
        }
    }
}
