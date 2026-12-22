//! Full-article extraction for feeds that only send a teaser.

use url::Url;

use crate::parse;

/// Extracts the article from a web page as sanitised HTML: the elements
/// matching `selector` when given, else the main content as found by a port
/// of Firefox's Readability. `None` when nothing usable is found.
pub fn extract_article(html: &str, page_url: &Url, selector: Option<&str>) -> Option<String> {
    let raw = match selector.map(str::trim).filter(|s| !s.is_empty()) {
        Some(sel) => {
            let selector = scraper::Selector::parse(sel).ok()?;
            let doc = scraper::Html::parse_document(html);
            let parts: Vec<String> = doc.select(&selector).map(|el| el.html()).collect();
            if parts.is_empty() {
                return None;
            }
            parts.join("\n")
        }
        None => {
            let mut reader =
                dom_smoothie::Readability::new(html, Some(page_url.as_str()), None).ok()?;
            reader.parse().ok()?.content.to_string()
        }
    };
    let clean = parse::sanitize(&raw, page_url);
    (word_count(&clean) > 0).then_some(clean)
}

/// Words of visible text in an HTML fragment.
pub fn word_count(html: &str) -> usize {
    parse::plain_text(html).split_whitespace().count()
}

/// Whether a CSS selector parses.
pub fn valid_selector(selector: &str) -> bool {
    scraper::Selector::parse(selector).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"<!doctype html><html><head><title>Dovetails</title></head><body>
        <nav><a href="/">Home</a> <a href="/shop">Shop</a></nav>
        <article class="post"><h1>Cutting dovetails by hand</h1>
        <p>Dovetail joints are the classic way to join drawer sides. This guide walks through
        marking, sawing and chopping, with tips on keeping the saw on the line and paring to
        a crisp baseline. Practice on pine before moving to hardwood.</p>
        <p>Mark the tails first with a marking gauge set to the thickness of the pin board.
        Then lay out the angles with a dovetail marker, one in six for softwood or one in
        eight for hardwood, and saw on the waste side of each line.</p>
        <p>Chop the waste with a chisel from both faces, then transfer the tails to the pin
        board with a sharp knife. <script>alert(1)</script><img src="/img/joint.jpg"></p>
        </article><footer>Copyright</footer></body></html>"#;

    #[test]
    fn readability_finds_the_article() {
        let url = Url::parse("https://wood.example.com/dovetails").unwrap();
        let html = extract_article(PAGE, &url, None).unwrap();
        assert!(html.contains("marking gauge"));
        assert!(!html.contains("<script"));
        assert!(!html.contains("Shop"));
        assert!(html.contains("https://wood.example.com/img/joint.jpg"));
    }

    #[test]
    fn selector_override() {
        let url = Url::parse("https://wood.example.com/dovetails").unwrap();
        let html = extract_article(PAGE, &url, Some("footer")).unwrap();
        assert_eq!(parse::plain_text(&html), "Copyright");
        assert_eq!(extract_article(PAGE, &url, Some(".missing")), None);
        assert!(!valid_selector("[[["));
    }
}
