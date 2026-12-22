//! Watching a page without a feed for new article links.
//!
//! [`article_links`] is a pure function over HTML: it scores every same-site
//! link and keeps those that look like articles, in page order (the usual
//! proxy for recency). [`fetch`](crate::fetch) emits only links not seen in an
//! earlier poll, titled from the link text, with `published` = first seen.
//! The article body is left to the existing full-text extractor.
//!
//! Signals for and against a link:
//! - against: outside the site (other host, ignoring `www.`), or the page itself / the home page;
//! - against: inside `nav`, `header`, `footer`, `aside`, `form`, or an element whose
//!   class/id/role mentions nav, menu, footer, sidebar, breadcrumb,
//!   pagination, comment, share, social, widget, related, tag-cloud, skip;
//! - against: paths for tags, categories, authors, pagination, search, login,
//!   feeds, legal pages, or files (images, PDFs, archives);
//! - for: inside `article`, `main`, or a post-ish container (class mentions post,
//!   entry, article, story, card, teaser);
//! - for: inside a heading, or the heading-like `title` class;
//! - for: a date in the path (`/2024/05/…`, `/2024-05-12-…`);
//! - for: a long slug (≥ 2 hyphens or ≥ 16 characters) as the last segment;
//! - for: link text of four words or more;
//! - for (+3): the shape of a listing: a path prefix shared with two or more
//!   other candidate links (`/blog/…`, `/posts/…`), or five or more links
//!   with the same DOM position and URL shape (a table or list of essays
//!   such as `<td><a href="essay.html">`).

use std::collections::{HashMap, HashSet};

use chrono::{Duration, Utc};
use scraper::{ElementRef, Html, Selector};
use url::Url;

use crate::http::{self, ACCEPT_HTML, Got};
use crate::{ChannelError, FetchOutcome, FetchState, FetchedPost};

/// A link that looks like an article.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArticleLink {
    pub url: String,
    pub title: String,
}

/// Seen links remembered per channel.
const SEEN_CAP: usize = 1000;
/// Score a link needs to count as an article.
const THRESHOLD: i32 = 3;

const BAD_CONTAINER_WORDS: &[&str] = &[
    "nav",
    "menu",
    "footer",
    "sidebar",
    "breadcrumb",
    "pagination",
    "pager",
    "comment",
    "share",
    "social",
    "widget",
    "related",
    "tagcloud",
    "tag-cloud",
    "skip",
    "masthead",
    "site-header",
    "cookie",
    "newsletter",
    "subscribe",
];
const GOOD_CONTAINER_WORDS: &[&str] = &[
    "post",
    "entry",
    "article",
    "story",
    "card",
    "teaser",
    "h-entry",
    "blog-item",
    "archive",
];
const BAD_SEGMENTS: &[&str] = &[
    "tag",
    "tags",
    "category",
    "categories",
    "topic",
    "topics",
    "author",
    "authors",
    "page",
    "search",
    "login",
    "logout",
    "signin",
    "sign-in",
    "signup",
    "sign-up",
    "register",
    "account",
    "subscribe",
    "feed",
    "rss",
    "atom",
    "about",
    "contact",
    "privacy",
    "privacy-policy",
    "terms",
    "tos",
    "legal",
    "cookies",
    "wp-admin",
    "wp-login.php",
    "cart",
    "checkout",
    "archive",
    "archives",
    "newsletter",
    "members",
    "membership",
    "cdn-cgi",
    "share",
    "sitemap",
    "sitemap.xml",
    "settings",
    "help",
    "faq",
    "jobs",
    "careers",
    "advertise",
    "imprint",
];
const FILE_EXTENSIONS: &[&str] = &[
    ".jpg", ".jpeg", ".png", ".gif", ".webp", ".svg", ".pdf", ".zip", ".gz", ".tar", ".css", ".js",
    ".xml", ".json", ".mp3", ".mp4", ".mov", ".ico", ".txt", ".epub",
];

/// Article links on a page, in page order, deduplicated.
pub fn article_links(html: &str, page_url: &Url) -> Vec<ArticleLink> {
    let doc = Html::parse_document(html);
    let base = Selector::parse("base[href]")
        .ok()
        .and_then(|s| doc.select(&s).next())
        .and_then(|b| b.value().attr("href"))
        .and_then(|h| page_url.join(h).ok())
        .unwrap_or_else(|| page_url.clone());
    let site = site_host(page_url);
    let anchors = Selector::parse("a[href]").expect("valid selector");

    struct Found {
        url: String,
        title: String,
        score: i32,
        prefix: Option<String>,
        shape: String,
    }
    let mut found: Vec<Found> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();

    for a in doc.select(&anchors) {
        let Some(href) = a.value().attr("href") else {
            continue;
        };
        let href = href.trim();
        if href.is_empty() || href.starts_with('#') || href.starts_with("javascript:") {
            continue;
        }
        let Ok(mut url) = base.join(href) else {
            continue;
        };
        if !matches!(url.scheme(), "http" | "https") || site_host(&url) != site {
            continue;
        }
        url.set_fragment(None);
        if !path_ok(&url) || same_page(&url, page_url) {
            continue;
        }
        let Some(score) = score_link(a, &url) else {
            continue;
        };
        let title = link_text(a);
        let key = url.to_string();
        let prefix = path_prefix(&url);
        let shape = link_shape(a, &url);
        match index.get(&key) {
            Some(&i) => {
                let f = &mut found[i];
                f.score = f.score.max(score);
                // Prefer the longer, real text (an image link has none).
                if title.chars().count() > f.title.chars().count() {
                    f.title = title;
                }
            }
            None => {
                index.insert(key.clone(), found.len());
                found.push(Found {
                    url: key,
                    title,
                    score,
                    prefix,
                    shape,
                });
            }
        }
    }

    // Listing shape: several links under the same section.
    let mut prefix_counts: HashMap<&str, usize> = HashMap::new();
    for f in &found {
        if let Some(p) = &f.prefix {
            *prefix_counts.entry(p.as_str()).or_default() += 1;
        }
    }
    let shared: HashSet<String> = prefix_counts
        .into_iter()
        .filter(|(_, n)| *n >= 3)
        .map(|(p, _)| p.to_owned())
        .collect();
    let mut shape_counts: HashMap<&str, usize> = HashMap::new();
    for f in &found {
        *shape_counts.entry(f.shape.as_str()).or_default() += 1;
    }

    found
        .iter()
        .filter(|f| {
            let listing = f.prefix.as_ref().is_some_and(|p| shared.contains(p))
                || shape_counts.get(f.shape.as_str()).is_some_and(|n| *n >= 5);
            let bonus = listing as i32 * 3;
            f.score + bonus >= THRESHOLD && !f.title.is_empty()
        })
        .map(|f| ArticleLink {
            url: f.url.clone(),
            title: f.title.clone(),
        })
        .collect()
}

/// Host without `www.`.
fn site_host(url: &Url) -> String {
    url.host_str()
        .unwrap_or("")
        .trim_start_matches("www.")
        .to_ascii_lowercase()
}

fn same_page(url: &Url, page: &Url) -> bool {
    let norm = |u: &Url| format!("{}{}", site_host(u), u.path().trim_end_matches('/'));
    norm(url) == norm(page) || url.path().trim_matches('/').is_empty()
}

fn path_ok(url: &Url) -> bool {
    let path = url.path().to_ascii_lowercase();
    if FILE_EXTENSIONS.iter().any(|e| path.ends_with(e)) {
        return false;
    }
    if let Some(q) = url.query() {
        let q = q.to_ascii_lowercase();
        if q.contains("replytocom")
            || q.contains("share=")
            || q.starts_with("page=")
            || q.contains("&page=")
            || q.starts_with("s=")
        {
            return false;
        }
    }
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if segs.iter().any(|s| BAD_SEGMENTS.contains(&stem(s))) {
        return false;
    }
    // Bare pagination: /2, /p/3
    if segs
        .last()
        .is_some_and(|s| s.chars().all(|c| c.is_ascii_digit()) && s.len() < 3)
        && !has_date(&segs)
    {
        return false;
    }
    true
}

fn stem(s: &str) -> &str {
    s.trim_end_matches(".html")
        .trim_end_matches(".htm")
        .trim_end_matches(".php")
}

fn has_date(segs: &[&str]) -> bool {
    let year = |s: &str| {
        s.len() == 4 && s.starts_with(['1', '2']) && s.chars().all(|c| c.is_ascii_digit())
    };
    let small = |s: &str| (1..=2).contains(&s.len()) && s.chars().all(|c| c.is_ascii_digit());
    segs.windows(2).any(|w| year(w[0]) && small(w[1]))
        || segs.iter().any(|s| {
            // 2024-05-12-slug or 20240512
            let b = s.as_bytes();
            b.len() >= 10
                && year(&s[..4])
                && b[4] == b'-'
                && b[5..7].iter().all(u8::is_ascii_digit)
                && b[7] == b'-'
                && b[8..10].iter().all(u8::is_ascii_digit)
        })
}

/// The first path segment when the path has two or more, e.g. `/blog/` for `/blog/x`.
/// Where a link sits (its ancestors' tag names) and what its URL looks like
/// (path depth, extension): links in one listing share both.
fn link_shape(a: ElementRef<'_>, url: &Url) -> String {
    let tags: Vec<&str> = a
        .ancestors()
        .filter_map(ElementRef::wrap)
        .map(|e| e.value().name())
        .collect();
    let segs: Vec<&str> = url.path().split('/').filter(|s| !s.is_empty()).collect();
    let ext = segs
        .last()
        .and_then(|s| s.rsplit_once('.').map(|(_, e)| e))
        .unwrap_or("");
    format!(
        "{}|{}|{}|{}",
        tags.join("<"),
        segs.len(),
        ext,
        url.path().ends_with('/')
    )
}

fn path_prefix(url: &Url) -> Option<String> {
    let segs: Vec<&str> = url.path().split('/').filter(|s| !s.is_empty()).collect();
    (segs.len() >= 2).then(|| segs[0].to_ascii_lowercase())
}

/// Scores a link; `None` when it sits in navigation chrome.
fn score_link(a: ElementRef<'_>, url: &Url) -> Option<i32> {
    let mut score = 0;
    let mut in_heading = false;
    let mut in_article = false;
    let mut in_good = false;
    for node in a.ancestors() {
        let Some(el) = ElementRef::wrap(node) else {
            continue;
        };
        let v = el.value();
        let name = v.name();
        // Body classes describe the whole page ("has-sidebar"), not the link.
        if matches!(name, "body" | "html") {
            continue;
        }
        if matches!(name, "nav" | "header" | "footer" | "aside" | "form") {
            // A header inside an article is the article's own title block.
            if name == "header" && in_article_ancestor(el) {
                continue;
            }
            return None;
        }
        let attrs = format!(
            "{} {} {}",
            v.attr("class").unwrap_or(""),
            v.attr("id").unwrap_or(""),
            v.attr("role").unwrap_or("")
        )
        .to_ascii_lowercase();
        if matches!(
            v.attr("role"),
            Some("navigation" | "banner" | "contentinfo" | "complementary")
        ) {
            return None;
        }
        if attrs
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
            .any(|w| {
                BAD_CONTAINER_WORDS.iter().any(|b| {
                    w == *b || w.starts_with(&format!("{b}-")) || w.ends_with(&format!("-{b}"))
                })
            })
        {
            return None;
        }
        if matches!(name, "h1" | "h2" | "h3" | "h4") {
            in_heading = true;
        }
        if matches!(name, "article" | "main") {
            in_article = true;
        }
        if attrs
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
            .any(|w| {
                GOOD_CONTAINER_WORDS.iter().any(|g| {
                    w == *g || w.starts_with(&format!("{g}-")) || w.ends_with(&format!("-{g}"))
                })
            })
        {
            in_good = true;
        }
        if attrs
            .split_whitespace()
            .any(|w| w.ends_with("title") || w.ends_with("headline"))
        {
            in_heading = true;
        }
    }
    // A card link wrapping its own heading.
    if heading_inside(a).is_some() {
        in_heading = true;
    }
    if in_heading {
        score += 3;
    }
    if in_article {
        score += 1;
    }
    if in_good {
        score += 1;
    }
    let segs: Vec<String> = url
        .path()
        .split('/')
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    let seg_refs: Vec<&str> = segs.iter().map(String::as_str).collect();
    if has_date(&seg_refs) {
        score += 3;
    }
    if let Some(last) = seg_refs.last() {
        let slug = last.trim_end_matches(".html").trim_end_matches(".htm");
        if slug.matches('-').count() >= 2 || slug.len() >= 16 {
            score += 2;
        }
    }
    if link_text(a).split_whitespace().count() >= 4 {
        score += 1;
    }
    Some(score)
}

fn in_article_ancestor(el: ElementRef<'_>) -> bool {
    el.ancestors()
        .filter_map(ElementRef::wrap)
        .any(|e| e.value().name() == "article")
}

fn heading_inside(a: ElementRef<'_>) -> Option<ElementRef<'_>> {
    static SEL: std::sync::LazyLock<Selector> = std::sync::LazyLock::new(|| {
        Selector::parse("h1, h2, h3, h4, [class*=title], [class*=headline]")
            .expect("valid selector")
    });
    a.select(&SEL).next()
}

/// The link's title: its heading when it wraps one (a card with an
/// excerpt), else its text, else its `title`/`aria-label`.
fn link_text(a: ElementRef<'_>) -> String {
    if let Some(h) = heading_inside(a) {
        let t = h.text().collect::<Vec<_>>().join(" ");
        let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
        if !t.is_empty() {
            return t;
        }
    }
    let text: String = a.text().collect::<Vec<_>>().join(" ");
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if !text.is_empty() {
        return text;
    }
    a.value()
        .attr("title")
        .or_else(|| a.value().attr("aria-label"))
        .unwrap_or("")
        .trim()
        .to_owned()
}

/// Links in `links` not in `seen`, as posts; plus the updated seen list.
/// Page order is kept as a recency proxy: the first link gets `now`, each
/// following one a second earlier.
pub fn new_posts(links: &[ArticleLink], seen: &[String]) -> (Vec<FetchedPost>, Vec<String>) {
    let seen_set: HashSet<&str> = seen.iter().map(String::as_str).collect();
    let now = Utc::now();
    let fresh: Vec<&ArticleLink> = links
        .iter()
        .filter(|l| !seen_set.contains(l.url.as_str()))
        .collect();
    let posts = fresh
        .iter()
        .enumerate()
        .map(|(i, l)| {
            let mut p = FetchedPost::new(l.url.clone(), l.url.clone());
            p.title = Some(l.title.clone());
            p.published = Some(now - Duration::seconds(i as i64));
            p
        })
        .collect();
    let mut next: Vec<String> = fresh.iter().map(|l| l.url.clone()).collect();
    next.extend(seen.iter().cloned());
    next.truncate(SEEN_CAP);
    (posts, next)
}

pub(crate) async fn fetch(
    http: &reqwest::Client,
    url: &str,
    state: &FetchState,
) -> Result<FetchOutcome, ChannelError> {
    let body = match http::get(http, url, ACCEPT_HTML, Some(state)).await? {
        Got::NotModified => return Ok(FetchOutcome::not_modified(state)),
        Got::Body(b) => b,
    };
    let links = article_links(&body.text(), &body.url);
    let (posts, seen) = new_posts(&links, &state.seen);
    let mut next = body.state(state);
    next.seen = seen;
    let mut out = FetchOutcome::posts(posts, next);
    if links.is_empty() {
        out.note = Some("no article links found on the page".into());
    }
    Ok(out)
}
