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

/// A whole page read for saving: its article plus what it says about itself.
#[derive(Debug, Clone, Default)]
pub struct Page {
    pub title: String,
    pub byline: Option<String>,
    pub published: Option<String>,
    /// Sanitised article HTML, when one was found.
    pub content: Option<String>,
}

/// Reads a page saved by URL. Never fails: a page with no recognisable
/// article still gets a title (the `<title>`, else the URL).
pub fn read_page(html: &str, page_url: &Url) -> Page {
    let mut page = Page::default();
    if let Ok(mut reader) = dom_smoothie::Readability::new(html, Some(page_url.as_str()), None)
        && let Ok(article) = reader.parse()
    {
        let clean = parse::sanitize(&article.content, page_url);
        if word_count(&clean) > 0 {
            page.content = Some(clean);
        }
        page.title = article.title.trim().to_owned();
        page.byline = article
            .byline
            .map(|b| b.trim().to_owned())
            .filter(|b| !b.is_empty());
        page.published = article
            .published_time
            .as_deref()
            .and_then(sluice_core::time::parse)
            .map(sluice_core::time::format);
    }
    if page.title.is_empty() {
        let doc = scraper::Html::parse_document(html);
        if let Ok(sel) = scraper::Selector::parse("title") {
            page.title = doc
                .select(&sel)
                .next()
                .map(|t| t.text().collect::<String>().trim().to_owned())
                .unwrap_or_default();
        }
    }
    if page.title.is_empty() {
        page.title = page_url.to_string();
    }
    page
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
    fn read_page_gets_title_and_article() {
        let url = Url::parse("https://wood.example.com/dovetails").unwrap();
        let page = read_page(PAGE, &url);
        assert!(page.title.contains("Dovetails") || page.title.contains("dovetails"));
        assert!(page.content.unwrap().contains("marking gauge"));
        let bare = read_page("<html><body></body></html>", &url);
        assert_eq!(bare.title, "https://wood.example.com/dovetails");
        assert!(bare.content.is_none());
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
