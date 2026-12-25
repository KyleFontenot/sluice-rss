//! Thin content: entries whose text is next to nothing. Link aggregators
//! (Lobsters, Hacker News, Lemmy and Reddit link posts) send an item that points to an
//! article elsewhere with only a "Comments" link as its description; many
//! feeds send a one-line teaser. Those entries get their article fetched
//! automatically, whatever the channel's full-text setting says.
//!
//! Social posts (Mastodon, Bluesky, Reddit) are short by nature and are
//! their own content: they only count as thin when they are essentially
//! just a link, and then the post is kept with the article added below it.

use std::sync::LazyLock;

use regex::Regex;
use scraper::{Html, Node};
use sluice_store::Enclosure;
use url::Url;

/// Visible text (without aggregator boilerplate) below this many characters
/// makes an article-style entry thin.
pub const THIN_TEXT_CHARS: usize = 280;
/// A social post with less text of its own than this (links not counted)
/// that links to an article is thin.
pub const SOCIAL_TEXT_CHARS: usize = 40;

/// How a channel's entries are judged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Style {
    /// Entries are (or point to) articles: feeds, aggregators, watched sites.
    Article,
    /// Entries are posts that are their own content (Mastodon, Bluesky, Reddit).
    Social,
    /// Never thin: video channels and release notes, whose short text is
    /// the whole point.
    Never,
}

/// The style for a channel of `channel_type` fetched from `feed_url`. Plain
/// feeds published by social services (a Bluesky or Mastodon account's RSS,
/// a subreddit's feed) are judged as social posts; YouTube feeds never thin.
pub fn style_for(channel_type: &str, feed_url: &str) -> Style {
    match channel_type {
        "mastodon" | "bluesky" | "reddit" => return Style::Social,
        // Lemmy is an aggregator: a link post's text is a teaser at most.
        "lemmy" | "hackernews" => return Style::Article,
        // Posts read through a data provider carry their media and caption.
        "instagram" | "tiktok" => return Style::Never,
        // Newsletters carry the whole post (the point of receiving them by email).
        "youtube" | "github" | "newsletter" => return Style::Never,
        // Content channels carry what they are about in their data: a
        // picture, an episode, a rating, Wikipedia's own text.
        "wikipedia" | "apod" | "podcast" | "letterboxd" => return Style::Never,
        "rss" => {}
        _ => return Style::Article,
    }
    let Ok(url) = Url::parse(feed_url) else {
        return Style::Article;
    };
    let host = site_host(&url);
    let path = url.path();
    if host == "youtube.com" {
        Style::Never
    } else if host == "bsky.app"
        || host == "reddit.com"
        || (path.ends_with(".rss") && (path.contains("/@") || path.starts_with("/tags/")))
    {
        Style::Social
    } else {
        Style::Article
    }
}

/// What Sluice concluded about one entry.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Verdict {
    /// The entry's text is next to nothing.
    pub thin: bool,
    /// The article worth fetching for a thin entry; `None` when there is
    /// nothing to fetch (a video, an image, a PDF, a discussion page).
    pub article_url: Option<String>,
    /// Keep the entry's own text above the article (social posts).
    pub keep_post: bool,
    /// The discussion page the content links to, when it links to exactly
    /// one and the entry has no comments link of its own.
    pub comments_url: Option<String>,
}

/// Judges an entry: `url` and `comments_url` as stored, `html` its
/// sanitised content.
pub fn assess(
    style: Style,
    url: &str,
    comments_url: Option<&str>,
    html: &str,
    enclosures: &[Enclosure],
) -> Verdict {
    let a = analyze(html);
    let found_comments = match comments_url {
        Some(_) => None,
        None => {
            let mut distinct: Vec<&str> = a
                .links
                .iter()
                .filter(|l| is_discussion_url(&l.href))
                .map(|l| l.href.as_str())
                .collect();
            distinct.sort_unstable();
            distinct.dedup();
            (distinct.len() == 1).then(|| distinct[0].to_owned())
        }
    };
    let comments = comments_url.map(str::to_owned).or(found_comments.clone());
    let mut verdict = Verdict {
        comments_url: found_comments,
        ..Verdict::default()
    };
    match style {
        Style::Never => {}
        Style::Article => {
            let av = enclosures
                .iter()
                .any(|e| e.mime_type.starts_with("audio/") || e.mime_type.starts_with("video/"));
            let media = a.av || a.images >= 2 || av;
            verdict.thin = a.text_chars < THIN_TEXT_CHARS && !media;
            if verdict.thin {
                verdict.article_url = Some(url)
                    .filter(|u| fetchable(u) && Some(*u) != comments.as_deref())
                    .map(str::to_owned);
            }
        }
        Style::Social => {
            let post_host = comments
                .as_deref()
                .or(Some(url))
                .and_then(|u| Url::parse(u).ok())
                .map(|u| site_host(&u));
            let external = |href: &str| {
                let Ok(u) = Url::parse(href) else {
                    return false;
                };
                matches!(u.scheme(), "http" | "https")
                    && Some(site_host(&u)) != post_host
                    && !is_discussion_url(href)
                    && !is_media_file(&u)
            };
            let linked = if external(url) {
                Some(url.to_owned())
            } else {
                a.links
                    .iter()
                    .filter(|l| {
                        let t = l.text.trim_start();
                        !t.starts_with('@') && !t.starts_with('#')
                    })
                    .find(|l| external(&l.href))
                    .map(|l| l.href.clone())
            };
            verdict.thin = a.own_text_chars < SOCIAL_TEXT_CHARS && linked.is_some();
            if verdict.thin {
                verdict.article_url = linked.filter(|u| fetchable(u));
                verdict.keep_post = true;
            }
        }
    }
    verdict
}

/// A link in the content.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Link {
    href: String,
    text: String,
}

/// Measurements of an HTML fragment.
#[derive(Debug, Default)]
struct Analysis {
    /// Visible characters, leaving out aggregator boilerplate (comments
    /// links, "Article URL:" labels, links whose text is just an address).
    text_chars: usize,
    /// Visible characters outside any link (and outside boilerplate labels).
    own_text_chars: usize,
    images: usize,
    /// Video or audio elements.
    av: bool,
    /// Aggregator boilerplate was found.
    boilerplate: bool,
    links: Vec<Link>,
}

static LABELS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:article|comments)\s+url\s*:|\bpoints\s*:\s*\d+|#\s*comments\s*:\s*\d+")
        .expect("static regex")
});

static BOILERPLATE_TEXT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?ix)^(?:
            comments? | discuss(?:ion)? | article(?:\s+url)? | comments\s+url | points? | link
            | \d+\s+(?:points?|comments?)(?:\s*,\s*\d+\s+comments?)?
        )$",
    )
    .expect("static regex")
});

/// Whether a link with this text and target is aggregator boilerplate.
fn is_boilerplate_link(text: &str, href: &str) -> bool {
    let t = text
        .trim()
        .trim_matches(|c| matches!(c, '[' | ']' | '(' | ')'))
        .trim();
    is_discussion_url(href) || BOILERPLATE_TEXT.is_match(t)
}

/// Whether link text is just an address.
fn is_url_text(text: &str, href: &str) -> bool {
    let t = text.trim();
    t.starts_with("http://") || t.starts_with("https://") || t == href
}

fn analyze(html: &str) -> Analysis {
    let fragment = Html::parse_fragment(html);
    let mut a = Analysis::default();
    let mut counted = String::new();
    let mut own = String::new();
    for node in fragment.root_element().descendants() {
        match node.value() {
            Node::Element(el) => match el.name() {
                "img" => a.images += 1,
                "video" | "audio" => a.av = true,
                "a" => {
                    if let Some(href) = el.attr("href") {
                        let text: String = node
                            .descendants()
                            .filter_map(|n| n.value().as_text().map(|t| t.to_string()))
                            .collect();
                        a.links.push(Link {
                            href: href.to_owned(),
                            text,
                        });
                    }
                }
                _ => {}
            },
            Node::Text(text) => {
                let link = node
                    .ancestors()
                    .find(|n| n.value().as_element().is_some_and(|e| e.name() == "a"));
                match link {
                    None => {
                        counted.push_str(text);
                        counted.push(' ');
                        own.push_str(text);
                        own.push(' ');
                    }
                    Some(link) => {
                        let el = link.value().as_element().expect("element");
                        let href = el.attr("href").unwrap_or("");
                        let link_text: String = link
                            .descendants()
                            .filter_map(|n| n.value().as_text().map(|t| t.to_string()))
                            .collect();
                        if is_boilerplate_link(&link_text, href) {
                            a.boilerplate = true;
                        } else if !is_url_text(&link_text, href) {
                            counted.push_str(text);
                            counted.push(' ');
                        }
                    }
                }
            }
            _ => {}
        }
    }
    if LABELS.is_match(&counted) {
        a.boilerplate = true;
    }
    let measure = |s: &str| {
        let cleaned = LABELS.replace_all(s, " ");
        cleaned
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .count()
    };
    a.text_chars = measure(&counted);
    a.own_text_chars = measure(&own);
    a
}

static PARAGRAPH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?is)<p\b[^>]*>(.*?)</p>").expect("static regex"));

/// The content without aggregator boilerplate: paragraphs that hold only a
/// "Comments" link, "Article URL: … Points: 12" lines and the like. Content
/// that is nothing but boilerplate becomes empty.
pub fn strip_boilerplate(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let suspicious = ["comment", "discuss", "point", "article url", "[link]"]
        .iter()
        .any(|w| lower.contains(w));
    if !suspicious {
        return html.to_owned();
    }
    let only_boilerplate = |fragment: &str| {
        let a = analyze(fragment);
        a.boilerplate && a.text_chars == 0 && a.images == 0 && !a.av
    };
    if only_boilerplate(html) {
        return String::new();
    }
    let stripped = PARAGRAPH.replace_all(html, |caps: &regex::Captures<'_>| {
        if only_boilerplate(&caps[1]) {
            String::new()
        } else {
            caps[0].to_owned()
        }
    });
    stripped.trim().to_owned()
}

/// The host without `www.`, `old.`, `m.`... so a site's variants compare equal.
fn site_host(url: &Url) -> String {
    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    for prefix in ["www.", "old.", "new.", "np.", "m.", "mobile."] {
        if let Some(rest) = host.strip_prefix(prefix) {
            return rest.to_owned();
        }
    }
    host
}

/// Whether `href` is a discussion page on a link aggregator: a Lobsters
/// story, a Hacker News item, a Reddit comments page.
pub fn is_discussion_url(href: &str) -> bool {
    let Ok(url) = Url::parse(href) else {
        return false;
    };
    let path = url.path();
    match site_host(&url).as_str() {
        "lobste.rs" => path.starts_with("/s/"),
        "news.ycombinator.com" => path == "/item" && url.query_pairs().any(|(k, _)| k == "id"),
        "reddit.com" => path.contains("/comments/"),
        _ => false,
    }
}

/// Whether the address names a file rather than a page (by its extension).
fn is_media_file(url: &Url) -> bool {
    let path = url.path().to_ascii_lowercase();
    let ext = path.rsplit_once('.').map_or("", |(_, e)| e);
    matches!(
        ext,
        "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "webp"
            | "avif"
            | "svg"
            | "pdf"
            | "mp4"
            | "m4v"
            | "webm"
            | "mov"
            | "mp3"
            | "m4a"
            | "ogg"
            | "opus"
            | "wav"
            | "zip"
    )
}

/// Whether the address is a video (YouTube, Vimeo...).
pub fn is_video_url(href: &str) -> bool {
    let Ok(url) = Url::parse(href) else {
        return false;
    };
    matches!(
        site_host(&url).as_str(),
        "youtube.com"
            | "youtu.be"
            | "music.youtube.com"
            | "vimeo.com"
            | "player.vimeo.com"
            | "v.redd.it"
    )
}

/// Whether an article can be extracted from the address: a web page, not
/// a video, an image, a PDF or a discussion page.
pub fn fetchable(href: &str) -> bool {
    let Ok(url) = Url::parse(href) else {
        return false;
    };
    let image_host = matches!(
        site_host(&url).as_str(),
        "i.redd.it" | "i.imgur.com" | "preview.redd.it"
    );
    matches!(url.scheme(), "http" | "https")
        && url.host().is_some()
        && !is_video_url(href)
        && !is_media_file(&url)
        && !image_host
        && !is_discussion_url(href)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOBSTERS: &str = r#"<p><a href="https://lobste.rs/s/ykqvgb/spritely_goblins_v0_19_0" rel="noopener noreferrer">Comments</a></p>"#;
    const LOBSTERS_URL: &str = "https://spritely.institute/news/goblins-v0-19-0.html";

    fn article(url: &str, comments: Option<&str>, html: &str) -> Verdict {
        assess(Style::Article, url, comments, html, &[])
    }

    fn social(url: &str, comments: Option<&str>, html: &str) -> Verdict {
        assess(Style::Social, url, comments, html, &[])
    }

    #[test]
    fn lobsters_item_is_thin_and_gives_its_comments_link() {
        let v = article(LOBSTERS_URL, None, LOBSTERS);
        assert!(v.thin);
        assert_eq!(v.article_url.as_deref(), Some(LOBSTERS_URL));
        assert_eq!(
            v.comments_url.as_deref(),
            Some("https://lobste.rs/s/ykqvgb/spritely_goblins_v0_19_0")
        );
        assert!(!v.keep_post);
        // The feed's own comments link wins: nothing to fill in.
        let v = article(LOBSTERS_URL, Some("https://lobste.rs/s/x/y"), LOBSTERS);
        assert!(v.thin);
        assert_eq!(v.comments_url, None);
        assert_eq!(strip_boilerplate(LOBSTERS), "");
    }

    #[test]
    fn lobsters_text_post_keeps_its_text() {
        let text = "I have been building a small text editor in Rust and wondered how others handle undo trees. ".repeat(4);
        let html = format!("<p>{text}</p>{LOBSTERS}");
        let v = article("https://lobste.rs/s/ykqvgb/x", None, &html);
        assert!(!v.thin);
        let stripped = strip_boilerplate(&html);
        assert!(stripped.contains("undo trees") && !stripped.contains("Comments"));
        // Short, but the item is its own discussion page: nothing to fetch.
        let v = article(
            "https://lobste.rs/s/ykqvgb/x",
            Some("https://lobste.rs/s/ykqvgb/x"),
            &format!("<p>What editor?</p>{LOBSTERS}"),
        );
        assert!(v.thin);
        assert_eq!(v.article_url, None);
    }

    #[test]
    fn hnrss_items() {
        let link = r#"<p>Article URL: <a href="https://example.com/post">https://example.com/post</a></p>
<p>Comments URL: <a href="https://news.ycombinator.com/item?id=42">https://news.ycombinator.com/item?id=42</a></p>
<p>Points: 120</p>
<p># Comments: 45</p>"#;
        let v = article("https://example.com/post", None, link);
        assert!(v.thin);
        assert_eq!(v.article_url.as_deref(), Some("https://example.com/post"));
        assert_eq!(
            v.comments_url.as_deref(),
            Some("https://news.ycombinator.com/item?id=42")
        );
        assert_eq!(strip_boilerplate(link), "");

        // Ask HN: the text is the post; the item is the discussion.
        let ask = format!(
            "<p>{}</p>{}",
            "How do you keep a homelab maintainable over the years without it eating every weekend? ".repeat(4),
            link.replace("https://example.com/post", "https://news.ycombinator.com/item?id=42")
        );
        let v = article("https://news.ycombinator.com/item?id=42", None, &ask);
        assert!(!v.thin);
        let stripped = strip_boilerplate(&ask);
        assert!(stripped.contains("homelab") && !stripped.contains("Points"));
    }

    #[test]
    fn hacker_news_channel_posts() {
        let html = r#"<p><a href="https://news.ycombinator.com/item?id=7">120 points, 45 comments</a></p>"#;
        let v = article(
            "https://example.com/story",
            Some("https://news.ycombinator.com/item?id=7"),
            html,
        );
        assert!(v.thin);
        assert_eq!(v.article_url.as_deref(), Some("https://example.com/story"));
        assert_eq!(strip_boilerplate(html), "");
    }

    #[test]
    fn lemmy_link_and_text_posts() {
        // As sluice-channels writes them: the link, then the post's score.
        let page = "https://lemmy.ca/post/75727908";
        let link_post = format!(
            r#"<p><a href="https://blog.example.com/a">https://blog.example.com/a</a></p><p><a href="{page}">42 points, 7 comments</a></p>"#
        );
        let v = article("https://blog.example.com/a", Some(page), &link_post);
        assert!(v.thin && !v.keep_post);
        assert_eq!(v.article_url.as_deref(), Some("https://blog.example.com/a"));
        assert!(!strip_boilerplate(&link_post).contains("points"));
        // A short text post is its own page: nothing to fetch.
        let text = format!(r#"<p>Any tips?</p><p><a href="{page}">3 points, 1 comments</a></p>"#);
        let v = article(page, Some(page), &text);
        assert_eq!(v.article_url, None);
    }

    #[test]
    fn reddit_link_and_self_posts() {
        let comments = "https://www.reddit.com/r/rust/comments/abc/title/";
        let link_post = format!(
            r#"<p><img src="https://preview.redd.it/x.jpg" alt=""></p><p><a href="https://blog.example.com/a">https://blog.example.com/a</a></p><p><a href="{comments}">Comments on r/rust</a></p>"#
        );
        let v = social("https://blog.example.com/a", Some(comments), &link_post);
        assert!(v.thin && v.keep_post);
        assert_eq!(v.article_url.as_deref(), Some("https://blog.example.com/a"));
        let stripped = strip_boilerplate(&link_post);
        assert!(stripped.contains("blog.example.com/a") && !stripped.contains("Comments on"));

        let self_post = format!(
            "<p>I rewrote our build in Rust and it went from minutes to seconds; here is what I learned along the way.</p><p><a href=\"{comments}\">Comments on r/rust</a></p>"
        );
        assert!(!social(comments, Some(comments), &self_post).thin);
        // A self post that is only a link out is thin.
        let just_link = format!(
            "<p><a href=\"https://example.org/paper\">https://example.org/paper</a></p><p><a href=\"{comments}\">Comments on r/rust</a></p>"
        );
        let v = social(comments, Some(comments), &just_link);
        assert!(v.thin);
        assert_eq!(v.article_url.as_deref(), Some("https://example.org/paper"));

        // Reddit's own RSS: "submitted by /u/x [link] [comments]".
        let rss = format!(
            r#"<table><tr><td>submitted by <a href="https://www.reddit.com/user/x">/u/x</a> <br><span><a href="https://example.net/post">[link]</a></span> <span><a href="{comments}">[comments]</a></span></td></tr></table>"#
        );
        let v = social(comments, None, &rss);
        assert!(v.thin);
        assert_eq!(v.article_url.as_deref(), Some("https://example.net/post"));
        assert_eq!(v.comments_url.as_deref(), Some(comments));
    }

    #[test]
    fn mastodon_toots() {
        let toot = "https://mastodon.social/@ada/1";
        let short = r#"<p>Hello from the train! Snow everywhere.</p>"#;
        assert!(!social(toot, Some(toot), short).thin);
        let mentions = r#"<p><span class="h-card"><a href="https://mastodon.social/@bob" class="u-url mention">@<span>bob</span></a></span> <a href="https://mastodon.social/tags/rust" class="mention hashtag">#<span>rust</span></a> yes</p>"#;
        assert!(!social(toot, Some(toot), mentions).thin);
        let only_link =
            r#"<p>Good read: <a href="https://example.com/essay">example.com/essay</a></p>"#;
        let v = social(toot, Some(toot), only_link);
        assert!(v.thin && v.keep_post);
        assert_eq!(v.article_url.as_deref(), Some("https://example.com/essay"));
        let commentary = r#"<p>This essay finally explains why our deploys kept failing on Fridays, and it is not what you think: <a href="https://example.com/essay">example.com/essay</a></p>"#;
        assert!(!social(toot, Some(toot), commentary).thin);
        // A video link is thin but there's nothing to extract.
        let video =
            r#"<p><a href="https://www.youtube.com/watch?v=abc">youtube.com/watch?v=abc</a></p>"#;
        let v = social(toot, Some(toot), video);
        assert!(v.thin);
        assert_eq!(v.article_url, None);
        // Media attachments are not links out.
        let image = r#"<p>lol</p><p><a href="https://files.mastodon.social/x.mp4">https://files.mastodon.social/x.mp4</a></p>"#;
        assert!(!social(toot, Some(toot), image).thin);
    }

    #[test]
    fn teasers_and_articles() {
        let teaser = format!("<p>{}</p>", "A short teaser. ".repeat(12).trim());
        assert!(teaser.len() > 190);
        assert!(article("https://blog.example.com/p", None, &teaser).thin);
        let long = format!("<p>{}</p>", "Plenty of words in a real post. ".repeat(65));
        assert!(!article("https://blog.example.com/p", None, &long).thin);
        // A podcast episode or a gallery isn't thin.
        let podcast = [Enclosure {
            url: "https://cdn.example.com/ep.mp3".into(),
            mime_type: "audio/mpeg".into(),
            size: 1,
        }];
        assert!(
            !assess(
                Style::Article,
                "https://pod.example.com/1",
                None,
                &teaser,
                &podcast
            )
            .thin
        );
        let gallery = r#"<p><img src="https://a/1.jpg"><img src="https://a/2.jpg"></p>"#;
        assert!(!article("https://pics.example.com/1", None, gallery).thin);
        // A video link is thin, with nothing to extract.
        let v = article("https://youtu.be/abc", None, "");
        assert!(v.thin);
        assert_eq!(v.article_url, None);
        // Video channels never are.
        assert!(
            !assess(
                Style::Never,
                "https://www.youtube.com/watch?v=a",
                None,
                "",
                &[]
            )
            .thin
        );
    }

    #[test]
    fn styles() {
        assert_eq!(style_for("rss", "https://lobste.rs/rss"), Style::Article);
        assert_eq!(
            style_for("hackernews", "https://news.ycombinator.com/#x"),
            Style::Article
        );
        assert_eq!(style_for("mastodon", "https://x/#m"), Style::Social);
        assert_eq!(style_for("reddit", "https://x/#r"), Style::Social);
        assert_eq!(
            style_for("lemmy", "https://lemmy.ca/c/woodworking#lemmy:x"),
            Style::Article
        );
        assert_eq!(
            style_for("rss", "https://bsky.app/profile/did:plc:abc/rss"),
            Style::Social
        );
        assert_eq!(
            style_for("rss", "https://mastodon.social/@ada.rss"),
            Style::Social
        );
        assert_eq!(
            style_for("rss", "https://www.reddit.com/r/rust/.rss"),
            Style::Social
        );
        assert_eq!(
            style_for(
                "rss",
                "https://www.youtube.com/feeds/videos.xml?channel_id=x"
            ),
            Style::Never
        );
        assert_eq!(
            style_for("youtube", "https://www.youtube.com/#y"),
            Style::Never
        );
        // Content channels are what their data says; a keyword watch's
        // news items are links to articles.
        for t in ["wikipedia", "apod", "podcast", "letterboxd"] {
            assert_eq!(style_for(t, "https://example.com/"), Style::Never, "{t}");
        }
        assert_eq!(
            style_for("keyword", "https://news.google.com/search?q=x"),
            Style::Article
        );
    }

    #[test]
    fn discussion_urls() {
        assert!(is_discussion_url("https://lobste.rs/s/abc/title"));
        assert!(!is_discussion_url("https://lobste.rs/t/rust"));
        assert!(is_discussion_url("https://news.ycombinator.com/item?id=1"));
        assert!(!is_discussion_url("https://news.ycombinator.com/news"));
        assert!(is_discussion_url(
            "https://old.reddit.com/r/rust/comments/x/y/"
        ));
        assert!(!fetchable("https://example.com/paper.pdf"));
        assert!(!fetchable("https://vimeo.com/123"));
        assert!(!fetchable("https://i.redd.it/x.png"));
        assert!(fetchable("https://example.com/post"));
    }

    #[test]
    fn plain_content_is_left_alone() {
        let html = "<p>Nothing to see</p>";
        assert_eq!(strip_boilerplate(html), html);
        let with_comment_word = "<p>A comment about points of order.</p>";
        assert_eq!(strip_boilerplate(with_comment_word), with_comment_word);
    }
}
