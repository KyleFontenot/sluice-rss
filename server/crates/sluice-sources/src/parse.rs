//! Turning RSS, Atom and JSON Feed documents into sanitised entries.

use std::sync::LazyLock;

use ammonia::{Builder, UrlRelative};
use feed_rs::model::{self, LinkTarget};
use sluice_core::time;
use sluice_store::{Enclosure, NewEntry};
use url::Url;

#[derive(Debug, Clone)]
pub struct ParsedFeed {
    pub title: Option<String>,
    pub site_url: Option<String>,
    /// The feed's own icon (Atom `icon`, JSON Feed `favicon`) or else its
    /// logo (RSS `image`, Atom `logo`, JSON Feed `icon`).
    pub icon_url: Option<String>,
    pub entries: Vec<NewEntry>,
}

#[derive(Debug, thiserror::Error)]
#[error("not a valid feed: {0}")]
pub struct ParseError(String);

/// Parses a feed document. `base` (the URL it was fetched from) resolves
/// relative links.
pub fn parse_feed(body: &[u8], base: &Url) -> Result<ParsedFeed, ParseError> {
    let feed = feed_rs::parser::Builder::new()
        .base_uri(Some(base.as_str()))
        .sanitize_content(false)
        .build()
        .parse(body)
        .map_err(|e| ParseError(e.to_string()))?;

    let site_url = feed
        .links
        .iter()
        .find(|l| l.rel.as_deref().is_none_or(|r| r == "alternate") && l.href != base.as_str())
        .and_then(|l| absolute(&l.href, base));

    let icon_url = feed
        .icon
        .iter()
        .chain(feed.logo.iter())
        .find_map(|image| absolute(&image.uri, base));

    let entries = feed
        .entries
        .into_iter()
        .map(|e| convert_entry(e, base))
        .collect();
    Ok(ParsedFeed {
        title: feed
            .title
            .map(|t| plain_text(&t.content))
            .filter(|t| !t.is_empty()),
        site_url,
        icon_url,
        entries,
    })
}

fn convert_entry(e: model::Entry, base: &Url) -> NewEntry {
    let url = e
        .links
        .iter()
        .filter(|l| l.target.is_none())
        .find(|l| l.rel.as_deref().is_none_or(|r| r == "alternate"))
        .or_else(|| e.links.iter().find(|l| l.target.is_none()))
        .and_then(|l| absolute(&l.href, base))
        .unwrap_or_default();
    let comments_url = e
        .links
        .iter()
        .find(|l| l.target == Some(LinkTarget::Comments))
        .and_then(|l| absolute(&l.href, base));

    // Resolve relative links in the content against the entry's own URL when it has one.
    let content_base = Url::parse(&url).unwrap_or_else(|_| base.clone());

    let mut html = e
        .content
        .as_ref()
        .and_then(|c| {
            let body = c.body.as_deref()?.trim();
            if body.is_empty() {
                None
            } else if c.content_type.essence().to_string().contains("html") {
                Some(body.to_owned())
            } else {
                Some(plain_to_html(body))
            }
        })
        .or_else(|| e.summary.as_ref().map(text_to_html))
        .unwrap_or_default();

    let mut enclosures = Vec::new();
    for media in &e.media {
        if html.trim().is_empty() {
            // YouTube and podcast feeds keep the description in media:group.
            if let Some(desc) = &media.description {
                html = text_to_html(desc);
            }
        }
        for content in &media.content {
            if let Some(u) = &content.url {
                enclosures.push(Enclosure {
                    url: u.to_string(),
                    mime_type: content
                        .content_type
                        .as_ref()
                        .map(ToString::to_string)
                        .unwrap_or_else(|| "application/octet-stream".into()),
                    size: content
                        .size
                        .and_then(|s| i64::try_from(s).ok())
                        .unwrap_or(0),
                });
            }
        }
    }
    // A thumbnail is the only picture YouTube entries have.
    if !html.contains("<img")
        && let Some(thumb) = e.media.iter().flat_map(|m| m.thumbnails.iter()).next()
    {
        html = format!(
            "<p><img src=\"{}\" alt=\"\"></p>{html}",
            escape_attr(&thumb.image.uri)
        );
    }

    let published = e
        .published
        .as_ref()
        .or(e.updated.as_ref())
        .and_then(|dt| chrono::DateTime::from_timestamp_millis(dt.timestamp().as_millisecond()))
        // Future dates are clock errors or scheduled posts; don't let them pin the top of the list.
        .map(|dt| dt.min(time::now()))
        .map(time::format);

    let author = e
        .authors
        .iter()
        .filter_map(|p| p.name.as_deref().map(str::trim))
        .filter(|n| !n.is_empty())
        .collect::<Vec<_>>()
        .join(", ");

    let title = e
        .title
        .as_ref()
        .map(|t| plain_text(&t.content))
        .unwrap_or_default();

    NewEntry {
        guid: e.id,
        url,
        title,
        author: (!author.is_empty()).then_some(author),
        content: sanitize(&html, &content_base),
        published_at: published,
        comments_url,
        enclosures,
        engagement: None,
        comment_count: None,
        author_avatar: None,
        author_handle: None,
        social: false,
        ingest: sluice_store::Ingest::default(),
    }
}

fn absolute(href: &str, base: &Url) -> Option<String> {
    base.join(href.trim())
        .ok()
        .filter(|u| matches!(u.scheme(), "http" | "https"))
        .map(Into::into)
}

fn text_to_html(text: &model::Text) -> String {
    if text.content_type.essence().to_string().contains("html") {
        text.content.clone()
    } else {
        plain_to_html(&text.content)
    }
}

/// Plain text to paragraphs: blank lines split paragraphs, single newlines become breaks.
fn plain_to_html(text: &str) -> String {
    text.split("\n\n")
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| format!("<p>{}</p>", escape_text(p).replace('\n', "<br>")))
        .collect()
}

fn escape_text(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn escape_attr(s: &str) -> String {
    escape_text(s).replace('"', "&quot;")
}

/// Strips markup and decodes entities: for titles, which clients show as text.
pub fn plain_text(html: &str) -> String {
    let fragment = scraper::Html::parse_fragment(html);
    let text: String = fragment.root_element().text().collect();
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

static SANITIZER_TAGS: LazyLock<Vec<&'static str>> = LazyLock::new(|| {
    vec![
        "figure",
        "figcaption",
        "picture",
        "source",
        "video",
        "audio",
        "track",
        "mark",
        "time",
    ]
});

/// Cleans untrusted feed HTML: no scripts, styles, iframes, event handlers or
/// tracking attributes; relative URLs made absolute; links open safely.
pub fn sanitize(html: &str, base: &Url) -> String {
    let mut builder = Builder::default();
    builder
        .add_tags(SANITIZER_TAGS.iter().copied())
        .add_tag_attributes("img", ["srcset", "sizes", "loading"])
        .add_tag_attributes("source", ["src", "srcset", "type", "media", "sizes"])
        .add_tag_attributes(
            "video",
            ["src", "poster", "controls", "width", "height", "preload"],
        )
        .add_tag_attributes("audio", ["src", "controls", "preload"])
        .add_tag_attributes("track", ["src", "kind", "srclang", "label"])
        .add_tag_attributes("time", ["datetime"])
        .url_relative(UrlRelative::RewriteWithBase(base.clone()))
        .link_rel(Some("noopener noreferrer"));
    builder.clean(html).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Url {
        Url::parse("https://blog.example.com/feed.xml").unwrap()
    }

    #[test]
    fn rss_with_relative_links_and_scripts() {
        let rss = br#"<?xml version="1.0"?>
<rss version="2.0"><channel>
  <title>Example &amp; Co</title><link>https://blog.example.com/</link>
  <item>
    <title>Hello &lt;b&gt;world&lt;/b&gt;</title>
    <link>/posts/hello</link>
    <guid isPermaLink="false">post-1</guid>
    <comments>https://blog.example.com/posts/hello#comments</comments>
    <pubDate>Mon, 21 Dec 2026 10:00:00 GMT</pubDate>
    <description><![CDATA[<p onclick="x()">Hi <img src="/img/a.png"><script>alert(1)</script></p>]]></description>
    <enclosure url="https://cdn.example.com/ep1.mp3" type="audio/mpeg" length="1234"/>
  </item>
</channel></rss>"#;
        let feed = parse_feed(rss, &base()).unwrap();
        assert_eq!(feed.title.as_deref(), Some("Example & Co"));
        assert_eq!(feed.site_url.as_deref(), Some("https://blog.example.com/"));
        let e = &feed.entries[0];
        assert_eq!(e.guid, "post-1");
        assert_eq!(e.title, "Hello world");
        assert_eq!(e.url, "https://blog.example.com/posts/hello");
        assert_eq!(
            e.comments_url.as_deref(),
            Some("https://blog.example.com/posts/hello#comments")
        );
        assert_eq!(e.published_at.as_deref(), Some("2026-12-21T10:00:00.000Z"));
        assert!(
            e.content.contains("https://blog.example.com/img/a.png"),
            "{}",
            e.content
        );
        assert!(!e.content.contains("script") && !e.content.contains("onclick"));
        assert_eq!(
            e.enclosures,
            vec![Enclosure {
                url: "https://cdn.example.com/ep1.mp3".into(),
                mime_type: "audio/mpeg".into(),
                size: 1234
            }]
        );
    }

    #[test]
    fn atom_entry() {
        let atom = br#"<?xml version="1.0" encoding="utf-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <title>Svelte Blog</title>
  <link href="https://svelte.dev/blog" rel="alternate"/>
  <id>urn:svelte</id><updated>2026-12-20T00:00:00Z</updated>
  <entry>
    <title type="html">Runes &amp;amp; you</title>
    <link href="https://svelte.dev/blog/runes"/>
    <id>urn:svelte:runes</id>
    <updated>2026-12-20T08:30:00+01:00</updated>
    <author><name>Rich</name></author>
    <content type="html">&lt;p&gt;Body&lt;/p&gt;</content>
  </entry>
</feed>"#;
        let feed = parse_feed(atom, &base()).unwrap();
        assert_eq!(feed.title.as_deref(), Some("Svelte Blog"));
        let e = &feed.entries[0];
        assert_eq!(
            (e.title.as_str(), e.author.as_deref()),
            ("Runes & you", Some("Rich"))
        );
        assert_eq!(e.published_at.as_deref(), Some("2026-12-20T07:30:00.000Z"));
        assert_eq!(e.content, "<p>Body</p>");
    }

    #[test]
    fn json_feed() {
        let json = br#"{"version":"https://jsonfeed.org/version/1.1","title":"J","home_page_url":"https://j.example/",
            "items":[{"id":"1","url":"https://j.example/1","title":"One","content_text":"Line one\n\nLine two"}]}"#;
        let feed = parse_feed(json, &base()).unwrap();
        let e = &feed.entries[0];
        assert_eq!(e.title, "One");
        assert!(e.content.contains("<p>Line one</p>"), "{}", e.content);
        assert!(e.published_at.is_none());
    }

    #[test]
    fn youtube_style_media_group() {
        let yt = br#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns:yt="http://www.youtube.com/xml/schemas/2015" xmlns:media="http://search.yahoo.com/mrss/" xmlns="http://www.w3.org/2005/Atom">
 <title>Channel</title>
 <entry>
  <id>yt:video:abc</id><title>Video</title>
  <link rel="alternate" href="https://www.youtube.com/watch?v=abc"/>
  <published>2026-12-01T00:00:00+00:00</published>
  <media:group>
   <media:title>Video</media:title>
   <media:thumbnail url="https://i.ytimg.com/vi/abc/hqdefault.jpg" width="480" height="360"/>
   <media:description>About woodworking</media:description>
  </media:group>
 </entry>
</feed>"#;
        let e = &parse_feed(yt, &base()).unwrap().entries[0];
        assert!(
            e.content.contains("hqdefault.jpg") && e.content.contains("About woodworking"),
            "{}",
            e.content
        );
    }

    #[test]
    fn rejects_html() {
        assert!(parse_feed(b"<!doctype html><html><body>hi</body></html>", &base()).is_err());
    }
}
