//! Channels of other types than `rss` (Lemmy, Hacker News, YouTube...),
//! fetched by `sluice-channels`: turning stored channels into specs and
//! fetched posts into entries for the usual ingest pipeline.

use sluice_channels::{ChannelConfig, ChannelError, ChannelKind, ChannelSpec, FetchedPost};
use sluice_core::time;
use sluice_store::{Channel, Enclosure, Ingest, NewEntry};
use url::Url;

use crate::parse;

/// Kinds whose every poll returns the posts of a window with their current
/// engagement: a post seen again only gets its engagement refreshed.
pub fn is_api_kind(kind: ChannelKind) -> bool {
    matches!(
        kind,
        ChannelKind::Reddit
            | ChannelKind::Hackernews
            | ChannelKind::Mastodon
            | ChannelKind::Bluesky
            | ChannelKind::Lemmy
            | ChannelKind::Keyword
            | ChannelKind::Instagram
            | ChannelKind::Tiktok
    )
}

/// The stored channel as a fetchable spec.
pub fn spec_of(channel: &Channel) -> Result<ChannelSpec, ChannelError> {
    let kind: ChannelKind = channel.channel_type.parse()?;
    let config = match (kind, channel.config.as_deref()) {
        (ChannelKind::Rss, None) => ChannelConfig::Rss(sluice_channels::RssConfig {
            url: channel.feed_url.clone(),
        }),
        (_, Some(json)) => ChannelConfig::from_parts(
            kind,
            serde_json::from_str(json).map_err(|e| ChannelError::InvalidConfig(e.to_string()))?,
        )?,
        (_, None) => {
            return Err(ChannelError::InvalidConfig(format!(
                "{kind} channel without a config"
            )));
        }
    };
    let mut spec = ChannelSpec::new(config);
    spec.title = channel.title.clone();
    spec.site_url = channel.site_url.clone();
    if kind == ChannelKind::Rss {
        spec.fetch_url = Some(channel.feed_url.clone());
    }
    Ok(spec)
}

/// Flattens a JSON config into `a.b=value` pairs, keys in order.
fn flatten(prefix: &str, value: &serde_json::Value, out: &mut Vec<(String, String)>) {
    match value {
        serde_json::Value::Object(map) => {
            for (k, v) in map {
                // Which provider reads a channel, and how often, doesn't
                // make it another channel.
                if prefix.is_empty() && (k == "broker" || k == "interval_hours") {
                    continue;
                }
                let key = if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{prefix}.{k}")
                };
                flatten(&key, v, out);
            }
        }
        serde_json::Value::Null => {}
        serde_json::Value::String(s) => out.push((prefix.to_owned(), s.clone())),
        other => out.push((prefix.to_owned(), other.to_string())),
    }
}

/// The address that identifies a typed channel (`channels.feed_url`, unique
/// per user): `base` (the channel's site, e.g. `https://www.reddit.com/r/rust/`)
/// plus a fragment naming the kind and every config value, e.g.
/// `#reddit:sort=top&target.name=rust&target.type=subreddit&min_score=500`.
/// Compatibility clients show it as the feed address.
pub fn identity_url(base: &str, config: &ChannelConfig) -> String {
    if let ChannelConfig::Rss(c) = config {
        return c.url.clone();
    }
    if let ChannelConfig::Website(c) = config {
        return c.url.clone();
    }
    let mut pairs = Vec::new();
    flatten("", &config.config_json(), &mut pairs);
    pairs.sort();
    let fragment = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs)
        .finish();
    let base = base.split('#').next().unwrap_or(base);
    format!("{base}#{}:{fragment}", config.kind())
}

/// The identity address of a resolved spec (see [`identity_url`]).
pub fn spec_identity(spec: &ChannelSpec) -> String {
    let base = spec
        .site_url
        .as_deref()
        .or(spec.fetch_url.as_deref())
        .unwrap_or("sluice:");
    identity_url(base, &spec.config)
}

/// A fetched post as a new entry. The HTML from `sluice-channels` is
/// untrusted: it is sanitised exactly like feed content. Posts of social
/// kinds (Mastodon, Bluesky) keep an empty title: clients show the author
/// and the text instead. Lemmy posts have titles: they are not social posts,
/// though they keep their author's avatar and handle.
pub fn to_entry_of(kind: ChannelKind, post: &FetchedPost) -> NewEntry {
    let mut entry = to_entry(post);
    if matches!(
        kind,
        ChannelKind::Mastodon | ChannelKind::Bluesky | ChannelKind::Instagram | ChannelKind::Tiktok
    ) {
        entry.social = true;
        entry.title = post
            .title
            .as_deref()
            .map(parse::plain_text)
            .unwrap_or_default();
    }
    entry
}

/// [`to_entry_of`] for a post of a kind with titles: a post without one gets
/// its address.
pub fn to_entry(post: &FetchedPost) -> NewEntry {
    let base = Url::parse(&post.url)
        .ok()
        .filter(|u| matches!(u.scheme(), "http" | "https"))
        .unwrap_or_else(|| Url::parse("https://invalid.example/").expect("static URL"));
    let mut html = post.content_html.clone().unwrap_or_default();
    if let Some(image) = &post.image
        && !html.contains("<img")
        && image.starts_with("http")
    {
        html = format!(
            "<p><img src=\"{}\" alt=\"\"></p>{html}",
            image.replace('&', "&amp;").replace('"', "&quot;")
        );
    }
    let title = post
        .title
        .as_deref()
        .map(parse::plain_text)
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| post.url.clone());
    NewEntry {
        guid: post.guid.clone(),
        url: post.url.clone(),
        title,
        author: post.author.clone().filter(|a| !a.trim().is_empty()),
        content: parse::sanitize(&html, &base),
        // Future dates would pin a post to the top of every list.
        published_at: post.published.map(|p| time::format(p.min(time::now()))),
        comments_url: post.comments_url.clone(),
        enclosures: post
            .enclosures
            .iter()
            .map(|e| Enclosure {
                url: e.url.clone(),
                mime_type: e
                    .mime_type
                    .clone()
                    .unwrap_or_else(|| "application/octet-stream".into()),
                size: e.size.and_then(|s| i64::try_from(s).ok()).unwrap_or(0),
            })
            .collect(),
        engagement: post.engagement.filter(|e| e.is_finite()),
        comment_count: post.comments.and_then(|n| i64::try_from(n).ok()),
        author_avatar: post.author_avatar.clone().filter(|a| {
            a.starts_with("https://")
                || a.starts_with("http://")
                || a.starts_with(crate::media::MEDIA_PATH)
        }),
        author_handle: post.author_handle.clone().filter(|h| !h.trim().is_empty()),
        social: false,
        ingest: Ingest::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sluice_channels::{HackernewsConfig, HnList, RedditConfig, RedditSort, RedditTarget};

    #[test]
    fn identity_includes_kind_and_config() {
        let hn = ChannelConfig::Hackernews(HackernewsConfig {
            list: HnList::Front,
            min_score: Some(100),
        });
        assert_eq!(
            identity_url("https://news.ycombinator.com/", &hn),
            "https://news.ycombinator.com/#hackernews:list=front&min_score=100"
        );
        let r = ChannelConfig::Reddit(RedditConfig {
            target: RedditTarget::Subreddit {
                name: "rust".into(),
            },
            sort: RedditSort::Top,
            min_score: None,
            broker: None,
            limit: None,
            timeframe: None,
            interval_hours: None,
        });
        assert_eq!(
            identity_url("https://www.reddit.com/r/rust/#reddit:old", &r),
            "https://www.reddit.com/r/rust/#reddit:sort=top&target.name=rust&target.type=subreddit"
        );
    }

    #[test]
    fn posts_are_sanitised() {
        let post: FetchedPost = serde_json::from_value(serde_json::json!({
            "guid": "hn:1", "url": "https://example.com/a", "title": "A <b>title</b>",
            "author": "pg", "content_html": "<p onclick=\"x()\">Hi<script>alert(1)</script><a href=\"/rel\">r</a></p>",
            "published": "2026-12-20T10:00:00Z", "engagement": 150.0, "score": 5.0,
            "comments_url": null, "enclosures": [], "image": "https://img.example/x.png"
        }))
        .unwrap();
        let e = to_entry(&post);
        assert_eq!(e.title, "A title");
        assert!(
            !e.content.contains("script") && !e.content.contains("onclick"),
            "{}",
            e.content
        );
        assert!(
            e.content.contains("https://example.com/rel"),
            "{}",
            e.content
        );
        assert!(
            e.content.contains("https://img.example/x.png"),
            "{}",
            e.content
        );
        assert_eq!(e.engagement, Some(150.0));
        assert_eq!(e.published_at.as_deref(), Some("2026-12-20T10:00:00.000Z"));
        assert!(!e.social);
    }

    #[test]
    fn social_posts_have_no_title() {
        let post: FetchedPost = serde_json::from_value(serde_json::json!({
            "guid": "at://x/1", "url": "https://bsky.app/profile/did:plc:x/post/1", "title": null,
            "author": "Alice", "content_html": "<p>Hello there</p>",
            "published": null, "engagement": null, "score": null,
            "comments_url": null, "enclosures": [], "image": null,
            "author_avatar": "https://cdn.bsky.app/img/avatar/plain/x", "author_handle": "@alice.bsky.social"
        }))
        .unwrap();
        let e = to_entry_of(ChannelKind::Bluesky, &post);
        assert_eq!(e.title, "");
        assert!(e.social);
        assert_eq!(e.author_handle.as_deref(), Some("@alice.bsky.social"));
        assert_eq!(
            e.author_avatar.as_deref(),
            Some("https://cdn.bsky.app/img/avatar/plain/x")
        );
        // Other kinds fall back to the address.
        assert_eq!(
            to_entry_of(ChannelKind::Rss, &post).title,
            "https://bsky.app/profile/did:plc:x/post/1"
        );
    }
}
