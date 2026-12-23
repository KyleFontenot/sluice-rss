//! Feeds (RSS, Atom, JSON Feed) and plain URLs.
//!
//! `rss` channels, and the feed-backed kinds (YouTube, GitHub, Mastodon and
//! Reddit fallbacks), are fetched here with feed-rs. This duplicates only a
//! small part of the existing pipeline's parser: content is returned
//! unsanitised, and the caller may route `rss` channels through the existing
//! pipeline instead.

use chrono::{DateTime, Utc};
use feed_rs::model::{self, LinkTarget};
use scraper::{Html, Selector};
use url::Url;

use crate::http::{self, ACCEPT_FEED, ACCEPT_HTML, Body, Got, html_to_text, text_to_html};
use crate::website;
use crate::{
    ChannelConfig, ChannelError, ChannelSpec, Enclosure, FetchOutcome, FetchState, FetchedPost,
    RssConfig, WebsiteConfig,
};

/// How to read feed entries for a kind.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Flavor {
    Plain,
    /// Likes/views from `media:community`.
    Youtube,
    /// A fixed score for every entry.
    Fixed(f64),
}

pub(crate) struct ParsedFeed {
    pub title: Option<String>,
    pub site_url: Option<String>,
    pub icon_url: Option<String>,
    pub posts: Vec<FetchedPost>,
}

pub(crate) fn parse(bytes: &[u8], base: &Url, flavor: Flavor) -> Result<ParsedFeed, ChannelError> {
    let feed = feed_rs::parser::Builder::new()
        .base_uri(Some(base.as_str()))
        .sanitize_content(false)
        .build()
        .parse(bytes)
        .map_err(|e| ChannelError::Parse(format!("not a feed: {e}")))?;
    let site_url = feed
        .links
        .iter()
        .find(|l| l.rel.as_deref().is_none_or(|r| r == "alternate") && l.href != base.as_str())
        .and_then(|l| absolute(&l.href, base));
    let icon_url = feed
        .icon
        .iter()
        .chain(feed.logo.iter())
        .find_map(|i| absolute(&i.uri, base));
    let posts = feed
        .entries
        .into_iter()
        .filter_map(|e| convert(e, base, flavor))
        .collect();
    Ok(ParsedFeed {
        title: feed
            .title
            .map(|t| html_to_text(&t.content))
            .filter(|t| !t.is_empty()),
        site_url,
        icon_url,
        posts,
    })
}

fn convert(e: model::Entry, base: &Url, flavor: Flavor) -> Option<FetchedPost> {
    let url = e
        .links
        .iter()
        .filter(|l| l.target.is_none())
        .find(|l| l.rel.as_deref().is_none_or(|r| r == "alternate"))
        .or_else(|| e.links.iter().find(|l| l.target.is_none()))
        .and_then(|l| absolute(&l.href, base))
        .unwrap_or_default();
    let guid = if e.id.trim().is_empty() {
        url.clone()
    } else {
        e.id.clone()
    };
    if guid.is_empty() {
        return None;
    }
    let mut post = FetchedPost::new(guid, url);
    post.title = e
        .title
        .as_ref()
        .map(|t| html_to_text(&t.content))
        .filter(|t| !t.is_empty());
    post.author = e
        .authors
        .first()
        .and_then(|a| a.name.as_deref())
        .map(|n| n.trim().to_owned())
        .filter(|a| !a.is_empty());
    post.published = e
        .published
        .as_ref()
        .or(e.updated.as_ref())
        .and_then(|d| DateTime::from_timestamp_millis(d.timestamp().as_millisecond()))
        // Future dates are clock errors or scheduled posts.
        .map(|d| d.min(Utc::now()));
    post.comments_url = e
        .links
        .iter()
        .find(|l| l.target == Some(LinkTarget::Comments))
        .and_then(|l| absolute(&l.href, base));
    post.content_html = e
        .content
        .as_ref()
        .and_then(|c| {
            let body = c.body.as_deref()?.trim();
            if body.is_empty() {
                None
            } else if c.content_type.essence().to_string().contains("html") {
                Some(body.to_owned())
            } else {
                Some(text_to_html(body))
            }
        })
        .or_else(|| e.summary.as_ref().map(|s| s.content.clone()))
        .filter(|s| !s.trim().is_empty());

    let mut engagement = None;
    for media in &e.media {
        if post.content_html.is_none()
            && let Some(desc) = &media.description
        {
            post.content_html = Some(text_to_html(&desc.content));
        }
        if post.image.is_none() {
            post.image = media.thumbnails.first().map(|t| t.image.uri.clone());
        }
        for content in &media.content {
            if let Some(u) = &content.url
                && flavor != Flavor::Youtube
            {
                post.enclosures.push(Enclosure {
                    url: u.to_string(),
                    mime_type: content.content_type.as_ref().map(ToString::to_string),
                    size: content.size,
                });
            }
        }
        if let Some(c) = &media.community {
            engagement = c
                .stars_count
                .map(|n| n as f64)
                .or(c.stats_views.map(|v| v as f64 / 50.0));
        }
    }
    for link in &e.links {
        if link.rel.as_deref() == Some("enclosure")
            && post.enclosures.iter().all(|x| x.url != link.href)
        {
            post.enclosures.push(Enclosure {
                url: link.href.clone(),
                mime_type: link.media_type.clone(),
                size: link.length,
            });
        }
    }
    match flavor {
        Flavor::Plain => {}
        Flavor::Youtube => {
            if let Some(e) = engagement {
                post = post.with_engagement(e);
            }
        }
        Flavor::Fixed(s) => post.score = Some(s),
    }
    Some(post)
}

fn absolute(href: &str, base: &Url) -> Option<String> {
    let u = base.join(href.trim()).ok()?;
    matches!(u.scheme(), "http" | "https").then(|| u.to_string())
}

/// Fetches and parses a feed with conditional GET.
pub(crate) async fn fetch(
    http: &reqwest::Client,
    url: &str,
    state: &FetchState,
    flavor: Flavor,
) -> Result<FetchOutcome, ChannelError> {
    let body = match http::get(http, url, ACCEPT_FEED, Some(state)).await? {
        Got::NotModified => return Ok(FetchOutcome::not_modified(state)),
        Got::Body(b) => b,
    };
    let parsed = parse(&body.bytes, &body.url, flavor)?;
    let mut out = FetchOutcome::posts(parsed.posts, body.state(state));
    out.title = parsed.title;
    Ok(out)
}

/// Fetches a feed and returns its metadata as a spec for `config`.
pub(crate) async fn resolve_feed(
    http: &reqwest::Client,
    url: &str,
    config: ChannelConfig,
    flavor: Flavor,
) -> Result<(ChannelSpec, usize), ChannelError> {
    let body = http::get_body(http, url, ACCEPT_FEED).await?;
    let parsed = parse(&body.bytes, &body.url, flavor)?;
    Ok((
        ChannelSpec {
            config,
            fetch_url: Some(body.url.to_string()),
            title: parsed.title,
            site_url: parsed.site_url,
            icon_url: parsed.icon_url,
        },
        parsed.posts.len(),
    ))
}

/// Paths tried when a page doesn't advertise its feed.
/// `/feed/` is WordPress, `/rss/` Ghost.
const COMMON_PATHS: &[&str] = &[
    "/feed/",
    "/rss/",
    "/rss.xml",
    "/feed.xml",
    "/atom.xml",
    "/index.xml",
];

/// Resolves a plain URL: a feed → `rss`; a page advertising a feed → `rss`
/// with that feed; a page without one → `website`. With `watch_page`, the
/// user asked to watch the page itself, so a page is always `website`.
pub(crate) async fn resolve_url(
    http: &reqwest::Client,
    url: &str,
    watch_page: bool,
) -> Result<ChannelSpec, ChannelError> {
    let body = http::get_body(
        http,
        url,
        if watch_page { ACCEPT_HTML } else { ACCEPT_FEED },
    )
    .await?;
    if !body.looks_like_html() {
        let parsed = parse(&body.bytes, &body.url, Flavor::Plain)?;
        // A podcast's feed becomes a podcast channel (player, durations, chapters).
        let config = if crate::podcast::is_podcast_feed(&body.bytes, &parsed.posts) {
            ChannelConfig::Podcast(crate::podcast::PodcastConfig {
                url: body.url.to_string(),
                apple_id: None,
                spotify_id: None,
            })
        } else {
            ChannelConfig::Rss(RssConfig {
                url: body.url.to_string(),
            })
        };
        return Ok(ChannelSpec {
            config,
            fetch_url: Some(body.url.to_string()),
            title: parsed.title,
            site_url: parsed.site_url,
            icon_url: parsed.icon_url,
        });
    }
    let page = PageMeta::read(&body);
    if !watch_page {
        let mut tried = Vec::new();
        for feed_url in page.feeds.iter().cloned().chain(
            COMMON_PATHS
                .iter()
                .filter_map(|p| body.url.join(p).ok().map(|u| u.to_string())),
        ) {
            if tried.contains(&feed_url) {
                continue;
            }
            tried.push(feed_url.clone());
            let advertised = page.feeds.contains(&feed_url);
            let Ok(feed_body) = http::get_body(http, &feed_url, ACCEPT_FEED).await else {
                continue;
            };
            if feed_body.looks_like_html() {
                continue;
            }
            let Ok(parsed) = parse(&feed_body.bytes, &feed_body.url, Flavor::Plain) else {
                continue;
            };
            // A guessed path must actually be a feed with entries.
            if !advertised && parsed.posts.is_empty() {
                continue;
            }
            // A specific kind (YouTube, Reddit, …) beats the raw feed.
            let config = crate::recognize::from_feed_url(feed_body.url.as_str())
                .map(|c| c.spec.config)
                .filter(|c| !matches!(c, ChannelConfig::Rss(_) | ChannelConfig::Website(_)))
                .unwrap_or_else(|| {
                    if crate::podcast::is_podcast_feed(&feed_body.bytes, &parsed.posts) {
                        ChannelConfig::Podcast(crate::podcast::PodcastConfig {
                            url: feed_body.url.to_string(),
                            apple_id: None,
                            spotify_id: None,
                        })
                    } else {
                        ChannelConfig::Rss(RssConfig {
                            url: feed_body.url.to_string(),
                        })
                    }
                });
            return Ok(ChannelSpec {
                config,
                fetch_url: Some(feed_body.url.to_string()),
                title: parsed.title.or(page.title),
                site_url: parsed.site_url.or(Some(body.url.to_string())),
                icon_url: parsed.icon_url.or(page.icon),
            });
        }
    }
    let links = website::article_links(&body.text(), &body.url);
    if links.is_empty() {
        return Err(ChannelError::NotFound(format!(
            "{} has no feed and no article links to watch",
            body.url
        )));
    }
    Ok(ChannelSpec {
        config: ChannelConfig::Website(WebsiteConfig {
            url: body.url.to_string(),
        }),
        fetch_url: Some(body.url.to_string()),
        title: page.title,
        site_url: Some(body.url.to_string()),
        icon_url: page.icon,
    })
}

/// What a web page says about itself.
pub(crate) struct PageMeta {
    pub title: Option<String>,
    pub icon: Option<String>,
    pub feeds: Vec<String>,
    pub canonical: Option<String>,
    /// `og:image`: a channel avatar on YouTube and social sites.
    pub image: Option<String>,
}

impl PageMeta {
    pub fn read(body: &Body) -> Self {
        Self::parse(&body.text(), &body.url)
    }

    pub fn parse(html: &str, url: &Url) -> Self {
        let doc = Html::parse_document(html);
        let sel = |s: &str| Selector::parse(s).expect("valid selector");
        let attr = |s: &str, a: &str| {
            doc.select(&sel(s)).find_map(|e| {
                e.value()
                    .attr(a)
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .map(str::to_owned)
            })
        };
        let title = attr(r#"meta[property="og:site_name"]"#, "content")
            .or_else(|| attr(r#"meta[property="og:title"]"#, "content"))
            .or_else(|| {
                doc.select(&sel("title"))
                    .next()
                    .map(|t| {
                        t.text()
                            .collect::<String>()
                            .split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                    .filter(|t| !t.is_empty())
            });
        let icon = attr(r#"link[rel~="apple-touch-icon"]"#, "href")
            .or_else(|| attr(r#"link[rel~="icon"]"#, "href"))
            .and_then(|h| url.join(&h).ok())
            .or_else(|| url.join("/favicon.ico").ok())
            .map(|u| u.to_string());
        let feeds = doc
            .select(&sel(r#"link[rel~="alternate"][href]"#))
            .filter(|e| {
                e.value().attr("type").is_some_and(|t| {
                    matches!(
                        t.trim().to_ascii_lowercase().as_str(),
                        "application/rss+xml" | "application/atom+xml" | "application/feed+json"
                    )
                })
            })
            .filter_map(|e| url.join(e.value().attr("href")?.trim()).ok())
            .map(|u| u.to_string())
            .filter(|u| !u.contains("/comments/feed"))
            .collect();
        let canonical = attr(r#"link[rel="canonical"]"#, "href");
        let image = attr(r#"meta[property="og:image"]"#, "content");
        Self {
            title,
            icon,
            feeds,
            canonical,
            image,
        }
    }
}

/// Parses an RFC 3339 timestamp.
pub(crate) fn parse_time(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|d| d.with_timezone(&Utc))
}

#[cfg(test)]
mod tests {
    use super::*;

    const YT: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns:yt="http://www.youtube.com/xml/schemas/2015" xmlns:media="http://search.yahoo.com/mrss/" xmlns="http://www.w3.org/2005/Atom">
 <title>Veritasium</title>
 <link rel="alternate" href="https://www.youtube.com/channel/UCHnyfMqiRRG1u-2MsSQLbXA"/>
 <entry>
  <id>yt:video:abc123</id>
  <yt:videoId>abc123</yt:videoId>
  <title>A video</title>
  <link rel="alternate" href="https://www.youtube.com/watch?v=abc123"/>
  <author><name>Veritasium</name></author>
  <published>2026-12-01T15:00:00+00:00</published>
  <media:group>
   <media:title>A video</media:title>
   <media:content url="https://www.youtube.com/v/abc123?version=3" type="application/x-shockwave-flash" width="640" height="390"/>
   <media:thumbnail url="https://i1.ytimg.com/vi/abc123/hqdefault.jpg" width="480" height="360"/>
   <media:description>About things.</media:description>
   <media:community>
    <media:starRating count="12000" average="5.00" min="1" max="5"/>
    <media:statistics views="500000"/>
   </media:community>
  </media:group>
 </entry>
</feed>"#;

    #[test]
    fn youtube_feed_gets_likes_and_thumbnail() {
        let base = Url::parse("https://www.youtube.com/feeds/videos.xml?channel_id=x").unwrap();
        let f = parse(YT.as_bytes(), &base, Flavor::Youtube).unwrap();
        assert_eq!(f.title.as_deref(), Some("Veritasium"));
        let p = &f.posts[0];
        assert_eq!(p.url, "https://www.youtube.com/watch?v=abc123");
        assert_eq!(p.engagement, Some(12000.0));
        assert!(p.score.unwrap() > 9.0);
        assert_eq!(
            p.image.as_deref(),
            Some("https://i1.ytimg.com/vi/abc123/hqdefault.jpg")
        );
        assert_eq!(p.content_html.as_deref(), Some("<p>About things.</p>"));
        assert!(p.enclosures.is_empty());
        assert_eq!(p.author.as_deref(), Some("Veritasium"));
    }

    #[test]
    fn page_meta() {
        let html = r#"<html><head><title> My  Blog </title>
            <link rel="alternate" type="application/rss+xml" href="/feed.xml">
            <link rel="alternate" type="application/rss+xml" href="/comments/feed/">
            <link rel="icon" href="/favicon.png"></head><body></body></html>"#;
        let m = PageMeta::parse(html, &Url::parse("https://example.com/blog/").unwrap());
        assert_eq!(m.title.as_deref(), Some("My Blog"));
        assert_eq!(m.feeds, vec!["https://example.com/feed.xml"]);
        assert_eq!(m.icon.as_deref(), Some("https://example.com/favicon.png"));
    }
}
