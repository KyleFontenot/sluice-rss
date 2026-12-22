//! Finding feeds on an ordinary web page.

use scraper::{Html, Selector};
use url::Url;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub url: String,
    pub title: Option<String>,
    /// "rss", "atom" or "json".
    pub kind: &'static str,
}

/// Paths tried when a page doesn't advertise its feed.
pub const COMMON_PATHS: &[&str] = &[
    "/feed",
    "/rss",
    "/feed.xml",
    "/rss.xml",
    "/atom.xml",
    "/index.xml",
    "/feed.json",
];

/// Feeds a page advertises with `<link rel="alternate" type="...">`.
pub fn find_feed_links(html: &[u8], page_url: &Url) -> Vec<Candidate> {
    let doc = Html::parse_document(&String::from_utf8_lossy(html));
    let selector = Selector::parse(r#"link[rel~="alternate"][href], link[rel~="ALTERNATE"][href]"#)
        .expect("valid selector");
    // <base href> changes how relative links resolve.
    let base = Selector::parse("base[href]")
        .ok()
        .and_then(|s| doc.select(&s).next())
        .and_then(|b| b.value().attr("href"))
        .and_then(|h| page_url.join(h).ok())
        .unwrap_or_else(|| page_url.clone());

    let mut found: Vec<Candidate> = Vec::new();
    for link in doc.select(&selector) {
        let el = link.value();
        let kind = match el
            .attr("type")
            .map(|t| t.trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("application/rss+xml") => "rss",
            Some("application/atom+xml") => "atom",
            Some("application/feed+json" | "application/json") => "json",
            _ => continue,
        };
        let Some(url) = el.attr("href").and_then(|h| base.join(h.trim()).ok()) else {
            continue;
        };
        if !matches!(url.scheme(), "http" | "https") {
            continue;
        }
        let url = url.to_string();
        // Comment feeds are rarely what anyone wants.
        if url.contains("/comments/feed") {
            continue;
        }
        if found.iter().all(|c| c.url != url) {
            found.push(Candidate {
                url,
                title: el
                    .attr("title")
                    .map(str::to_owned)
                    .filter(|t| !t.trim().is_empty()),
                kind,
            });
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_advertised_feeds() {
        let html = br#"<!doctype html><html><head>
            <link rel="alternate" type="application/rss+xml" title="Posts" href="/feed.xml">
            <link rel="alternate" type="application/atom+xml" href="https://other.example/atom">
            <link rel="alternate" type="application/rss+xml" href="/comments/feed/">
            <link rel="alternate" hreflang="fr" href="/fr/">
            <link rel="stylesheet" type="text/css" href="/style.css">
        </head></html>"#;
        let page = Url::parse("https://blog.example.com/about").unwrap();
        let found = find_feed_links(html, &page);
        assert_eq!(
            found,
            vec![
                Candidate {
                    url: "https://blog.example.com/feed.xml".into(),
                    title: Some("Posts".into()),
                    kind: "rss"
                },
                Candidate {
                    url: "https://other.example/atom".into(),
                    title: None,
                    kind: "atom"
                },
            ]
        );
    }
}
