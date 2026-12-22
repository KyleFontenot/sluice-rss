//! Finding and checking feed icons.

use scraper::{Html, Selector};
use url::Url;

/// Largest icon accepted.
pub const MAX_ICON_BYTES: usize = 256 * 1024;
/// How much of a site's home page is read looking for icon links.
pub const MAX_PAGE_BYTES: usize = 512 * 1024;
/// Icons are looked for again after this many days.
pub const RECHECK_DAYS: i64 = 30;

/// Image types Sluice stores.
pub const ACCEPTED_TYPES: &[&str] = &[
    "image/png",
    "image/jpeg",
    "image/gif",
    "image/x-icon",
    "image/vnd.microsoft.icon",
    "image/svg+xml",
    "image/webp",
];

/// Icons a page links to (`rel="icon"`, `"shortcut icon"`,
/// `"apple-touch-icon"`), best first: largest declared size, Apple touch
/// icons ahead of others of the same size.
pub fn find_icon_links(html: &[u8], page_url: &Url) -> Vec<String> {
    let doc = Html::parse_document(&String::from_utf8_lossy(html));
    let selector = Selector::parse("link[rel][href]").expect("valid selector");
    let base = Selector::parse("base[href]")
        .ok()
        .and_then(|s| doc.select(&s).next())
        .and_then(|b| b.value().attr("href"))
        .and_then(|h| page_url.join(h.trim()).ok())
        .unwrap_or_else(|| page_url.clone());

    // (size, apple, document order, url)
    let mut found: Vec<(u32, bool, usize, String)> = Vec::new();
    for (index, link) in doc.select(&selector).enumerate() {
        let el = link.value();
        let rel = el.attr("rel").unwrap_or_default().to_ascii_lowercase();
        let tokens: Vec<&str> = rel.split_ascii_whitespace().collect();
        let apple = tokens
            .iter()
            .any(|t| matches!(*t, "apple-touch-icon" | "apple-touch-icon-precomposed"));
        if !apple && !tokens.contains(&"icon") {
            continue;
        }
        let declared_type = el.attr("type").map(|t| t.trim().to_ascii_lowercase());
        if let Some(t) = &declared_type
            && !t.is_empty()
            && !ACCEPTED_TYPES.contains(&t.as_str())
        {
            continue;
        }
        let href = el.attr("href").unwrap_or_default().trim();
        if href.is_empty() || href.starts_with("data:") {
            continue;
        }
        let Some(url) = base.join(href).ok() else {
            continue;
        };
        if !matches!(url.scheme(), "http" | "https") {
            continue;
        }
        let svg = declared_type.as_deref() == Some("image/svg+xml")
            || url.path().to_ascii_lowercase().ends_with(".svg");
        let size = el.attr("sizes").and_then(largest_size).unwrap_or(if apple {
            180
        } else if svg {
            // Scales to anything, but not every client draws SVG.
            64
        } else {
            16
        });
        let url = url.to_string();
        if !found.iter().any(|f| f.3 == url) {
            found.push((size, apple, index, url));
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)).then(a.2.cmp(&b.2)));
    found.into_iter().map(|f| f.3).collect()
}

/// The largest dimension in a `sizes` attribute ("16x16 32x32", "any").
fn largest_size(sizes: &str) -> Option<u32> {
    sizes
        .split_ascii_whitespace()
        .filter_map(|s| {
            if s.eq_ignore_ascii_case("any") {
                return Some(512);
            }
            let (w, h) = s
                .to_ascii_lowercase()
                .split_once('x')
                .map(|(w, h)| (w.parse::<u32>().ok(), h.parse::<u32>().ok()))?;
            Some(w?.max(h?))
        })
        .max()
}

/// The image type of a downloaded icon, or `None` when it isn't one Sluice
/// accepts. The bytes decide; the declared type only matters for SVG, which
/// has no magic number, and to turn away HTML error pages.
pub fn icon_type(content_type: Option<&str>, body: &[u8]) -> Option<&'static str> {
    if body.is_empty() || body.len() > MAX_ICON_BYTES {
        return None;
    }
    if body.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("image/png");
    }
    if body.starts_with(b"\xff\xd8\xff") {
        return Some("image/jpeg");
    }
    if body.starts_with(b"GIF87a") || body.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    if body.starts_with(b"\x00\x00\x01\x00") {
        return Some("image/x-icon");
    }
    if body.len() >= 12 && &body[..4] == b"RIFF" && &body[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    let declared = content_type
        .and_then(|ct| ct.split(';').next())
        .map(|ct| ct.trim().to_ascii_lowercase())
        .unwrap_or_default();
    if declared == "text/html" {
        return None;
    }
    let head = String::from_utf8_lossy(&body[..body.len().min(1024)]).to_ascii_lowercase();
    let head = head.trim_start_matches('\u{feff}').trim_start();
    let svg = head.starts_with("<svg")
        || ((head.starts_with("<?xml") || head.starts_with("<!doctype svg"))
            && head.contains("<svg"));
    (svg && !head.contains("<html")).then_some("image/svg+xml")
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";

    #[test]
    fn icon_links_best_first() {
        let html = br##"<html><head>
            <link rel="stylesheet" href="/style.css">
            <link rel="shortcut icon" href="/favicon.ico">
            <link rel="icon" type="image/png" sizes="32x32" href="/icon-32.png">
            <link rel="icon" sizes="16x16 96x96" href="icon-96.png">
            <link rel="apple-touch-icon" href="https://cdn.example/touch.png">
            <link rel="icon" type="image/svg+xml" href="/icon.svg">
            <link rel="mask-icon" href="/mask.svg" color="#000">
            <link rel="icon" type="image/avif" href="/icon.avif">
            <link rel="ICON" href="data:image/png;base64,AAAA">
            <link rel="alternate" type="application/rss+xml" href="/feed.xml">
        </head><body></body></html>"##;
        let page = Url::parse("https://blog.example/posts/").unwrap();
        assert_eq!(
            find_icon_links(html, &page),
            vec![
                "https://cdn.example/touch.png",
                "https://blog.example/posts/icon-96.png",
                "https://blog.example/icon.svg",
                "https://blog.example/icon-32.png",
                "https://blog.example/favicon.ico",
            ]
        );
    }

    #[test]
    fn icon_links_respect_base_and_sizes() {
        let html = br#"<head><base href="https://static.example/a/">
            <link rel="apple-touch-icon" sizes="120x120" href="small.png">
            <link rel="apple-touch-icon" sizes="180x180" href="big.png">
            <link rel="icon" sizes="any" href="any.svg"></head>"#;
        let page = Url::parse("https://blog.example/").unwrap();
        assert_eq!(
            find_icon_links(html, &page),
            vec![
                "https://static.example/a/any.svg",
                "https://static.example/a/big.png",
                "https://static.example/a/small.png",
            ]
        );
        assert!(find_icon_links(b"<p>no head</p>", &page).is_empty());
    }

    #[test]
    fn icon_types_are_sniffed() {
        assert_eq!(icon_type(Some("image/png"), PNG), Some("image/png"));
        // The bytes win over a wrong or generic declared type.
        assert_eq!(
            icon_type(Some("application/octet-stream"), b"\0\0\x01\0\x01\0"),
            Some("image/x-icon")
        );
        assert_eq!(icon_type(None, b"GIF89a...."), Some("image/gif"));
        assert_eq!(icon_type(None, b"\xff\xd8\xff\xe0"), Some("image/jpeg"));
        assert_eq!(icon_type(None, b"RIFF\0\0\0\0WEBPVP8 "), Some("image/webp"));
        assert_eq!(
            icon_type(
                Some("image/svg+xml"),
                br#"<?xml version="1.0"?><svg xmlns="http://www.w3.org/2000/svg"/>"#
            ),
            Some("image/svg+xml")
        );
    }

    #[test]
    fn non_images_and_oversized_icons_are_rejected() {
        assert_eq!(icon_type(Some("image/png"), b""), None);
        assert_eq!(
            icon_type(Some("text/html"), b"<!doctype html><html>Not found</html>"),
            None
        );
        // An HTML error page claiming to be an image is still HTML.
        assert_eq!(
            icon_type(Some("image/x-icon"), b"<html><body>oops</body></html>"),
            None
        );
        assert_eq!(icon_type(Some("text/html"), b"<svg></svg>"), None);
        assert_eq!(icon_type(Some("image/bmp"), b"BM\0\0"), None);
        let mut big = PNG.to_vec();
        big.resize(MAX_ICON_BYTES + 1, 0);
        assert_eq!(icon_type(Some("image/png"), &big), None);
    }
}
