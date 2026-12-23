//! Wikipedia: the daily features, or one article's substantive revisions.
//!
//! **Daily** (`target.type = "daily"`): one request a poll to the REST feed
//! `https://{lang}.wikipedia.org/api/rest_v1/feed/featured/{YYYY}/{MM}/{DD}`
//! (today, UTC), which carries the featured article (`tfa`, English and a
//! few other editions), the picture of the day (`image`), "In the news"
//! (`news`), "On this day" (`onthisday`) and "Did you know" (`dyk`). Each
//! chosen section becomes one post per day (guid `wikipedia:{lang}:{section}:{date}`),
//! refreshed while the day lasts; a section the edition doesn't publish is
//! skipped.
//!
//! **Article** (`target.type = "article"`): the MediaWiki action API's
//! revision list (`prop=revisions`, 30 newest) for the page. A revision
//! becomes a post when it is not marked minor, its author isn't in the
//! `bot` group (`list=users`), it isn't a revert or reverted
//! (`mw-reverted`, `mw-rollback`, `mw-undo`, `mw-manual-revert` tags) and it
//! changes at least `min_bytes` (default 200) bytes. Each new one gets a
//! diff summary from `action=compare` (the added and removed text, a few
//! lines each); revisions already looked at are remembered in the fetch
//! state so every poll costs two requests plus one per new revision.
//!
//! Posts carry `extra` with `type` `wikipedia_onthisday`,
//! `wikipedia_featured`, `wikipedia_picture`, `wikipedia_news`,
//! `wikipedia_dyk` or `wikipedia_revision` (see docs/API.md).

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::http::{self, enc, escape_html, html_to_text};
use crate::{ChannelConfig, ChannelError, ChannelSpec, FetchOutcome, FetchState, FetchedPost};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WikipediaConfig {
    /// The edition's language code: `en`, `de`, `fr`, `simple`...
    #[serde(default = "english")]
    pub lang: String,
    pub target: WikipediaTarget,
}

fn english() -> String {
    "en".into()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WikipediaTarget {
    /// The daily features; `sections` empty means on this day only.
    Daily {
        #[serde(default)]
        sections: Vec<WikiSection>,
    },
    /// One article's substantive revisions.
    Article {
        /// The page title as in its address (`Rust_(programming_language)`)
        /// or with spaces.
        title: String,
        /// Smallest change, in bytes either way, worth a post (default 200).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        min_bytes: Option<i64>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WikiSection {
    Onthisday,
    Featured,
    Picture,
    News,
    /// Did you know…
    Dyk,
}

impl WikiSection {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Onthisday => "onthisday",
            Self::Featured => "featured",
            Self::Picture => "picture",
            Self::News => "news",
            Self::Dyk => "dyk",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Onthisday => "On this day",
            Self::Featured => "Featured article",
            Self::Picture => "Picture of the day",
            Self::News => "In the news",
            Self::Dyk => "Did you know",
        }
    }
}

const DEFAULT_MIN_BYTES: i64 = 200;
/// Revisions remembered as already looked at.
const SEEN_MAX: usize = 200;
/// New revisions diffed per poll; older ones wait for the next.
const DIFFS_PER_POLL: usize = 5;

fn lang(c: &WikipediaConfig) -> Result<&str, ChannelError> {
    let l = c.lang.trim();
    let ok =
        !l.is_empty() && l.len() <= 20 && l.chars().all(|ch| ch.is_ascii_lowercase() || ch == '-');
    if ok {
        Ok(l)
    } else {
        Err(ChannelError::InvalidConfig(format!(
            "{l:?} is not a Wikipedia language code"
        )))
    }
}

fn sections(c: &WikipediaConfig) -> Vec<WikiSection> {
    match &c.target {
        WikipediaTarget::Daily { sections } if sections.is_empty() => vec![WikiSection::Onthisday],
        WikipediaTarget::Daily { sections } => sections.clone(),
        WikipediaTarget::Article { .. } => Vec::new(),
    }
}

/// `Rust (programming language)`
fn display_title(title: &str) -> String {
    title.replace('_', " ").trim().to_owned()
}

fn page_url(lang: &str, title: &str) -> String {
    format!(
        "https://{lang}.wikipedia.org/wiki/{}",
        title.trim().replace(' ', "_")
    )
}

/// The title Sluice gives the channel.
pub(crate) fn title(c: &WikipediaConfig) -> String {
    let lang = c.lang.trim();
    let edition = if lang == "en" {
        String::new()
    } else {
        format!(" ({lang})")
    };
    match &c.target {
        WikipediaTarget::Article { title, .. } => {
            format!("Wikipedia{edition}: changes to {}", display_title(title))
        }
        WikipediaTarget::Daily { .. } => {
            let s = sections(c);
            match s.as_slice() {
                [one] => format!("Wikipedia{edition}: {}", one.label()),
                _ => format!("Wikipedia{edition} today"),
            }
        }
    }
}

pub(crate) fn featured_url(lang: &str, date: chrono::NaiveDate) -> String {
    format!(
        "https://{lang}.wikipedia.org/api/rest_v1/feed/featured/{}",
        date.format("%Y/%m/%d")
    )
}

fn api(lang: &str) -> String {
    format!("https://{lang}.wikipedia.org/w/api.php")
}

pub(crate) fn revisions_url(lang: &str, title: &str) -> String {
    format!(
        "{}?action=query&prop=revisions&titles={}&rvprop=ids%7Ctimestamp%7Cuser%7Ccomment%7Csize%7Cflags%7Ctags&rvlimit=30&format=json&formatversion=2&redirects=1",
        api(lang),
        enc(&display_title(title))
    )
}

pub(crate) fn fetch_url(c: &WikipediaConfig) -> Option<String> {
    let lang = lang(c).ok()?;
    Some(match &c.target {
        WikipediaTarget::Daily { .. } => featured_url(lang, chrono::Utc::now().date_naive()),
        WikipediaTarget::Article { title, .. } => revisions_url(lang, title),
    })
}

pub(crate) async fn resolve(
    http: &reqwest::Client,
    c: &WikipediaConfig,
) -> Result<ChannelSpec, ChannelError> {
    let l = lang(c)?;
    match &c.target {
        WikipediaTarget::Daily { .. } => Ok(ChannelSpec {
            fetch_url: fetch_url(c),
            title: Some(title(c)),
            site_url: Some(format!("https://{l}.wikipedia.org/wiki/")),
            icon_url: Some(format!(
                "https://{l}.wikipedia.org/static/favicon/wikipedia.ico"
            )),
            config: ChannelConfig::Wikipedia(c.clone()),
        }),
        WikipediaTarget::Article {
            title: t,
            min_bytes,
        } => {
            if t.trim().is_empty() {
                return Err(ChannelError::InvalidConfig(
                    "an article title is needed".into(),
                ));
            }
            // The page must exist; its normalised title (redirects followed) is kept.
            let body = http::get_body(http, &revisions_url(l, t), http::ACCEPT_JSON).await?;
            let page = parse_revisions(&body.bytes)?;
            let config = WikipediaConfig {
                lang: l.to_owned(),
                target: WikipediaTarget::Article {
                    title: page.title.replace(' ', "_"),
                    min_bytes: *min_bytes,
                },
            };
            Ok(ChannelSpec {
                fetch_url: fetch_url(&config),
                title: Some(title(&config)),
                site_url: Some(page_url(l, &page.title)),
                icon_url: Some(format!(
                    "https://{l}.wikipedia.org/static/favicon/wikipedia.ico"
                )),
                config: ChannelConfig::Wikipedia(config),
            })
        }
    }
}

pub(crate) async fn fetch(
    http: &reqwest::Client,
    c: &WikipediaConfig,
    state: &FetchState,
) -> Result<FetchOutcome, ChannelError> {
    let l = lang(c)?;
    match &c.target {
        WikipediaTarget::Daily { .. } => {
            let today = chrono::Utc::now().date_naive();
            let body = http::get_body(http, &featured_url(l, today), http::ACCEPT_JSON).await?;
            let posts = parse_featured(&body.bytes, l, today, &sections(c))?;
            Ok(FetchOutcome::posts(posts, FetchState::default()))
        }
        WikipediaTarget::Article { title, min_bytes } => {
            fetch_article(
                http,
                l,
                title,
                min_bytes.unwrap_or(DEFAULT_MIN_BYTES),
                state,
            )
            .await
        }
    }
}

// ---- daily features -------------------------------------------------------------

fn s<'a>(v: &'a Value, ptr: &str) -> Option<&'a str> {
    v.pointer(ptr)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
}

/// Turns the REST feed's relative links (`./Title`) into absolute ones.
fn absolutize(html: &str, lang: &str) -> String {
    html.replace(
        "href=\"./",
        &format!("href=\"https://{lang}.wikipedia.org/wiki/"),
    )
    .replace("href=\"//", "href=\"https://")
}

fn page_json(p: &Value) -> Value {
    json!({
        "title": s(p, "/titles/normalized").or(s(p, "/normalizedtitle")).or(s(p, "/title")).map(display_title),
        "url": s(p, "/content_urls/desktop/page"),
        "description": s(p, "/description"),
        "thumbnail": s(p, "/thumbnail/source"),
    })
}

/// Parses the featured feed into one post per chosen section.
pub fn parse_featured(
    json: &[u8],
    lang: &str,
    date: chrono::NaiveDate,
    sections: &[WikiSection],
) -> Result<Vec<FetchedPost>, ChannelError> {
    let doc: Value =
        serde_json::from_slice(json).map_err(|e| ChannelError::Parse(e.to_string()))?;
    let day = date.format("%Y-%m-%d").to_string();
    let published = date.and_hms_opt(0, 0, 0).map(|d| d.and_utc());
    let pretty = date.format("%B %-d").to_string();
    let mut posts = Vec::new();
    for &section in sections {
        let guid = format!("wikipedia:{lang}:{}:{day}", section.as_str());
        let post = match section {
            WikiSection::Onthisday => {
                let Some(events) = doc
                    .get("onthisday")
                    .and_then(Value::as_array)
                    .filter(|e| !e.is_empty())
                else {
                    continue;
                };
                let mut sorted: Vec<&Value> = events.iter().collect();
                sorted.sort_by_key(|e| {
                    std::cmp::Reverse(e.get("year").and_then(Value::as_i64).unwrap_or(0))
                });
                let items: Vec<Value> = sorted
                    .iter()
                    .map(|e| {
                        json!({
                            "year": e.get("year").and_then(Value::as_i64),
                            "text": s(e, "/text"),
                            "pages": e.get("pages").and_then(Value::as_array)
                                .map(|p| p.iter().take(3).map(page_json).collect::<Vec<_>>())
                                .unwrap_or_default(),
                        })
                    })
                    .collect();
                let mut html = String::from("<ul>");
                for e in &items {
                    let text = e["text"].as_str().unwrap_or("");
                    let link = e["pages"].get(0).and_then(|p| p["url"].as_str());
                    let text = match link {
                        Some(u) => {
                            format!(r#"<a href="{}">{}</a>"#, escape_html(u), escape_html(text))
                        }
                        None => escape_html(text),
                    };
                    html.push_str(&format!(
                        "<li><b>{}</b> – {text}</li>",
                        e["year"]
                            .as_i64()
                            .map(|y| y.to_string())
                            .unwrap_or_default()
                    ));
                }
                html.push_str("</ul>");
                let image = items
                    .iter()
                    .find_map(|e| e["pages"].get(0).and_then(|p| p["thumbnail"].as_str()))
                    .map(str::to_owned);
                let mut post = FetchedPost::new(
                    guid,
                    format!(
                        "https://{lang}.wikipedia.org/wiki/{}",
                        date.format("%B_%-d")
                    ),
                );
                post.title = Some(format!("On this day: {pretty}"));
                post.content_html = Some(html);
                post.image = image;
                post.extra = Some(json!({
                    "type": "wikipedia_onthisday", "lang": lang, "date": day, "events": items,
                }));
                post
            }
            WikiSection::Featured => {
                let Some(tfa) = doc.get("tfa") else { continue };
                let name = s(tfa, "/titles/normalized")
                    .or(s(tfa, "/normalizedtitle"))
                    .map(display_title);
                let Some(url) = s(tfa, "/content_urls/desktop/page") else {
                    continue;
                };
                let mut post = FetchedPost::new(guid, url);
                post.title = name.clone();
                post.content_html = s(tfa, "/extract_html")
                    .map(str::to_owned)
                    .or_else(|| s(tfa, "/extract").map(|t| format!("<p>{}</p>", escape_html(t))));
                post.image = s(tfa, "/originalimage/source")
                    .or(s(tfa, "/thumbnail/source"))
                    .map(str::to_owned);
                post.extra = Some(json!({
                    "type": "wikipedia_featured", "lang": lang, "date": day,
                    "title": name, "description": s(tfa, "/description"),
                    "extract": s(tfa, "/extract"),
                    "image": s(tfa, "/thumbnail/source"),
                }));
                post
            }
            WikiSection::Picture => {
                let Some(img) = doc.get("image") else {
                    continue;
                };
                let Some(file_page) = s(img, "/file_page") else {
                    continue;
                };
                let caption = s(img, "/description/text").map(str::to_owned);
                let title = s(img, "/title")
                    .map(|t| t.trim_start_matches("File:"))
                    .map(|t| t.rsplit_once('.').map_or(t, |(a, _)| a).replace('_', " "));
                let mut post = FetchedPost::new(guid, file_page);
                post.title = caption
                    .as_deref()
                    .filter(|c| c.chars().count() <= 120)
                    .map(str::to_owned)
                    .or(title.clone());
                let thumb = s(img, "/thumbnail/source");
                let mut html = String::new();
                if let Some(t) = thumb {
                    html.push_str(&format!(
                        r#"<p><img src="{}" alt="{}"></p>"#,
                        escape_html(t),
                        escape_html(caption.as_deref().unwrap_or(""))
                    ));
                }
                if let Some(d) = s(img, "/description/html") {
                    html.push_str(&format!("<p>{}</p>", absolutize(d, lang)));
                }
                let artist = s(img, "/artist/text").map(str::to_owned);
                let license = s(img, "/license/type");
                let credit: Vec<String> = [artist.clone(), license.map(str::to_owned)]
                    .into_iter()
                    .flatten()
                    .collect();
                if !credit.is_empty() {
                    html.push_str(&format!(
                        "<p><small>{}</small></p>",
                        escape_html(&credit.join(" · "))
                    ));
                }
                post.author = artist.clone();
                post.content_html = Some(html);
                post.image = thumb.map(str::to_owned);
                post.extra = Some(json!({
                    "type": "wikipedia_picture", "lang": lang, "date": day,
                    "title": title, "caption": caption,
                    "image": thumb, "full": s(img, "/image/source"),
                    "width": img.pointer("/image/width"), "height": img.pointer("/image/height"),
                    "artist": artist, "credit": s(img, "/credit/text"),
                    "license": license, "license_url": s(img, "/license/url"),
                }));
                post
            }
            WikiSection::News => {
                let Some(news) = doc
                    .get("news")
                    .and_then(Value::as_array)
                    .filter(|n| !n.is_empty())
                else {
                    continue;
                };
                let stories: Vec<Value> = news
                    .iter()
                    .map(|n| {
                        let html = s(n, "/story")
                            .map(|h| absolutize(h, lang))
                            .unwrap_or_default();
                        json!({
                            "html": html,
                            "text": html_to_text(&html),
                            "links": n.get("links").and_then(Value::as_array)
                                .map(|l| l.iter().take(3).map(page_json).collect::<Vec<_>>())
                                .unwrap_or_default(),
                        })
                    })
                    .collect();
                let html: String = stories
                    .iter()
                    .map(|st| format!("<li>{}</li>", st["html"].as_str().unwrap_or("")))
                    .collect();
                let mut post = FetchedPost::new(
                    guid,
                    format!("https://{lang}.wikipedia.org/wiki/Portal:Current_events"),
                );
                post.title = Some(format!("In the news: {pretty}"));
                post.content_html = Some(format!("<ul>{html}</ul>"));
                post.image = stories
                    .iter()
                    .find_map(|st| st["links"].get(0).and_then(|p| p["thumbnail"].as_str()))
                    .map(str::to_owned);
                post.extra = Some(json!({
                    "type": "wikipedia_news", "lang": lang, "date": day, "stories": stories,
                }));
                post
            }
            WikiSection::Dyk => {
                let Some(facts) = doc
                    .get("dyk")
                    .and_then(Value::as_array)
                    .filter(|n| !n.is_empty())
                else {
                    continue;
                };
                let items: Vec<Value> = facts
                    .iter()
                    .map(|f| {
                        let html = s(f, "/html")
                            .map(|h| absolutize(h, lang))
                            .unwrap_or_default();
                        json!({ "html": html, "text": s(f, "/text") })
                    })
                    .collect();
                let html: String = items
                    .iter()
                    .map(|f| format!("<li>{}</li>", f["html"].as_str().unwrap_or("")))
                    .collect();
                let mut post = FetchedPost::new(
                    guid,
                    format!("https://{lang}.wikipedia.org/wiki/Wikipedia:Recent_additions"),
                );
                post.title = Some(format!("Did you know: {pretty}"));
                post.content_html = Some(format!("<ul>{html}</ul>"));
                post.extra = Some(json!({
                    "type": "wikipedia_dyk", "lang": lang, "date": day, "facts": items,
                }));
                post
            }
        };
        let mut post = post;
        post.published = published;
        post.author = post.author.or_else(|| Some("Wikipedia".into()));
        posts.push(post);
    }
    Ok(posts)
}

// ---- watching an article --------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct Revision {
    pub revid: i64,
    #[serde(default)]
    pub parentid: i64,
    #[serde(default)]
    pub minor: bool,
    #[serde(default)]
    pub user: Option<String>,
    pub timestamp: String,
    #[serde(default)]
    pub size: i64,
    #[serde(default)]
    pub comment: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Debug)]
pub struct PageRevisions {
    pub title: String,
    /// Newest first.
    pub revisions: Vec<Revision>,
}

pub fn parse_revisions(json: &[u8]) -> Result<PageRevisions, ChannelError> {
    let doc: Value =
        serde_json::from_slice(json).map_err(|e| ChannelError::Parse(e.to_string()))?;
    let page = doc
        .pointer("/query/pages/0")
        .ok_or_else(|| ChannelError::Parse("no page in response".into()))?;
    let title = page
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    if page.get("missing").is_some() || page.get("invalid").is_some() {
        return Err(ChannelError::NotFound(format!(
            "no Wikipedia article {title:?}"
        )));
    }
    let revisions: Vec<Revision> = page
        .get("revisions")
        .cloned()
        .map(serde_json::from_value)
        .transpose()
        .map_err(|e| ChannelError::Parse(e.to_string()))?
        .unwrap_or_default();
    Ok(PageRevisions { title, revisions })
}

/// Users of `list=users` in the `bot` group.
pub fn parse_bots(json: &[u8]) -> Vec<String> {
    let Ok(doc) = serde_json::from_slice::<Value>(json) else {
        return Vec::new();
    };
    doc.pointer("/query/users")
        .and_then(Value::as_array)
        .map(|users| {
            users
                .iter()
                .filter(|u| {
                    u.get("groups")
                        .and_then(Value::as_array)
                        .is_some_and(|g| g.iter().any(|x| x.as_str() == Some("bot")))
                })
                .filter_map(|u| u.get("name").and_then(Value::as_str).map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

const REVERT_TAGS: &[&str] = &["mw-reverted", "mw-rollback", "mw-undo", "mw-manual-revert"];

/// The revisions worth a post, newest first, with their size change.
pub fn substantive<'a>(
    page: &'a PageRevisions,
    bots: &[String],
    min_bytes: i64,
) -> Vec<(&'a Revision, i64)> {
    page.revisions
        .iter()
        .enumerate()
        .filter_map(|(i, r)| {
            // The size before is the next (older) revision's; the oldest
            // listed has none and is left out.
            let before = page
                .revisions
                .get(i + 1)
                .filter(|p| p.revid == r.parentid)?;
            let delta = r.size - before.size;
            let bot = r.user.as_ref().is_some_and(|u| bots.contains(u))
                || r.tags.iter().any(|t| t == "bot");
            let revert = r.tags.iter().any(|t| REVERT_TAGS.contains(&t.as_str()));
            (!r.minor && !bot && !revert && delta.abs() >= min_bytes).then_some((r, delta))
        })
        .collect()
}

/// What `action=compare` says changed: added and removed lines as text.
pub fn parse_compare(json: &[u8]) -> (Vec<String>, Vec<String>) {
    let Ok(doc) = serde_json::from_slice::<Value>(json) else {
        return (Vec::new(), Vec::new());
    };
    let body = doc
        .pointer("/compare/body")
        .and_then(Value::as_str)
        .unwrap_or("");
    // Rows outside a table would be dropped by the HTML parser.
    let frag = scraper::Html::parse_fragment(&format!("<table>{body}</table>"));
    let pick = |class: &str| -> Vec<String> {
        let sel = scraper::Selector::parse(&format!("td.{class}")).expect("static selector");
        frag.select(&sel)
            .map(|td| td.text().collect::<String>())
            .map(|t| t.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|t| !t.is_empty())
            .collect()
    };
    (pick("diff-addedline"), pick("diff-deletedline"))
}

/// Wikitext lines as readable text: templates and references dropped,
/// `[[links|labels]]` as their labels, shortened.
fn readable(line: &str) -> String {
    let mut out = String::new();
    let mut depth_tpl = 0usize;
    let mut chars = line.chars().peekable();
    let mut in_ref = false;
    while let Some(c) = chars.next() {
        if c == '{' && chars.peek() == Some(&'{') {
            chars.next();
            depth_tpl += 1;
            continue;
        }
        if c == '}' && chars.peek() == Some(&'}') && depth_tpl > 0 {
            chars.next();
            depth_tpl -= 1;
            continue;
        }
        if depth_tpl > 0 {
            continue;
        }
        if c == '<' {
            let tag: String = chars.clone().take_while(|ch| *ch != '>').collect();
            for _ in 0..=tag.len() {
                chars.next();
            }
            if tag.starts_with("ref") && !tag.ends_with('/') {
                in_ref = true;
            } else if tag.starts_with("/ref") {
                in_ref = false;
            }
            continue;
        }
        if in_ref {
            continue;
        }
        out.push(c);
    }
    // [[a|b]] → b, [[a]] → a
    let mut text = String::new();
    let mut rest = out.as_str();
    while let Some(i) = rest.find("[[") {
        text.push_str(&rest[..i]);
        let after = &rest[i + 2..];
        let Some(end) = after.find("]]") else {
            text.push_str(after);
            rest = "";
            break;
        };
        let inner = &after[..end];
        text.push_str(inner.rsplit('|').next().unwrap_or(inner));
        rest = &after[end + 2..];
    }
    text.push_str(rest);
    let text = text.replace("'''", "").replace("''", "");
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() > 300 {
        format!("{}…", text.chars().take(300).collect::<String>())
    } else {
        text
    }
}

/// The section a revision comment names (`/* History */ …`).
fn section_of(comment: &str) -> Option<String> {
    let start = comment.find("/*")?;
    let end = comment[start + 2..].find("*/")?;
    Some(comment[start + 2..start + 2 + end].trim().to_owned()).filter(|s| !s.is_empty())
}

/// One revision as a post.
pub fn revision_post(
    lang: &str,
    title: &str,
    rev: &Revision,
    delta: i64,
    added: &[String],
    removed: &[String],
) -> FetchedPost {
    let name = display_title(title);
    let diff_url = format!(
        "https://{lang}.wikipedia.org/w/index.php?title={}&diff={}&oldid={}",
        enc(&title.replace(' ', "_")),
        rev.revid,
        rev.parentid
    );
    let comment = rev.comment.as_deref().unwrap_or("").trim();
    let section = section_of(comment);
    let summary = comment
        .rsplit("*/")
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let added: Vec<String> = added
        .iter()
        .map(|l| readable(l))
        .filter(|l| !l.is_empty())
        .take(4)
        .collect();
    let removed: Vec<String> = removed
        .iter()
        .map(|l| readable(l))
        .filter(|l| !l.is_empty())
        .take(3)
        .collect();
    let mut post = FetchedPost::new(
        format!("wikipedia:{lang}:rev:{}", rev.revid),
        diff_url.clone(),
    );
    let sign = if delta >= 0 { "+" } else { "−" };
    post.title = Some(match (&section, summary) {
        (Some(sec), _) => format!("{name}: {sec} ({sign}{} bytes)", delta.abs()),
        (None, Some(s)) if s.chars().count() <= 80 => format!("{name}: {s}"),
        _ => format!("{name} edited ({sign}{} bytes)", delta.abs()),
    });
    post.author = rev.user.clone();
    post.published = crate::feed::parse_time(&rev.timestamp);
    let mut html = String::new();
    if let Some(s) = summary {
        html.push_str(&format!("<p><i>{}</i></p>", escape_html(s)));
    }
    if !added.is_empty() {
        html.push_str("<p><b>Added</b></p><ul>");
        for l in &added {
            html.push_str(&format!("<li>{}</li>", escape_html(l)));
        }
        html.push_str("</ul>");
    }
    if !removed.is_empty() {
        html.push_str("<p><b>Removed</b></p><ul>");
        for l in &removed {
            html.push_str(&format!("<li><s>{}</s></li>", escape_html(l)));
        }
        html.push_str("</ul>");
    }
    html.push_str(&format!(
        r#"<p><a href="{}">See the whole change</a> · <a href="{}">Read the article</a></p>"#,
        escape_html(&diff_url),
        escape_html(&page_url(lang, title))
    ));
    post.content_html = Some(html);
    post.comments_url = Some(page_url(lang, title));
    post.extra = Some(json!({
        "type": "wikipedia_revision", "lang": lang, "article": name,
        "article_url": page_url(lang, title),
        "revid": rev.revid, "parentid": rev.parentid, "user": rev.user,
        "delta": delta, "comment": summary, "section": section,
        "added": added, "removed": removed, "diff_url": diff_url,
    }));
    post
}

async fn fetch_article(
    http: &reqwest::Client,
    lang: &str,
    title: &str,
    min_bytes: i64,
    state: &FetchState,
) -> Result<FetchOutcome, ChannelError> {
    let body = http::get_body(http, &revisions_url(lang, title), http::ACCEPT_JSON).await?;
    let page = parse_revisions(&body.bytes)?;
    let mut users: Vec<&str> = page
        .revisions
        .iter()
        .filter_map(|r| r.user.as_deref())
        .collect();
    users.sort_unstable();
    users.dedup();
    let bots = if users.is_empty() {
        Vec::new()
    } else {
        let url = format!(
            "{}?action=query&list=users&ususers={}&usprop=groups&format=json&formatversion=2",
            api(lang),
            enc(&users.join("|"))
        );
        match http::get_body(http, &url, http::ACCEPT_JSON).await {
            Ok(b) => parse_bots(&b.bytes),
            Err(_) => Vec::new(),
        }
    };
    let mut seen = state.seen.clone();
    let mut posts = Vec::new();
    for (rev, delta) in substantive(&page, &bots, min_bytes) {
        let key = rev.revid.to_string();
        if seen.contains(&key) {
            continue;
        }
        if posts.len() >= DIFFS_PER_POLL {
            break;
        }
        let url = format!(
            "{}?action=compare&fromrev={}&torev={}&prop=diff&format=json&formatversion=2",
            api(lang),
            rev.parentid,
            rev.revid
        );
        let (added, removed) = match http::get_body(http, &url, http::ACCEPT_JSON).await {
            Ok(b) => parse_compare(&b.bytes),
            Err(_) => (Vec::new(), Vec::new()),
        };
        posts.push(revision_post(
            lang,
            &page.title,
            rev,
            delta,
            &added,
            &removed,
        ));
        seen.insert(0, key);
    }
    seen.truncate(SEEN_MAX);
    let mut outcome = FetchOutcome::posts(
        posts,
        FetchState {
            seen,
            ..FetchState::default()
        },
    );
    outcome.title = None;
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wikitext_reads() {
        assert_eq!(
            readable(
                "The '''[[SQLite|database]]''' engine{{cn|date=x}}.<ref>{{Cite web |a=b}}</ref> Done"
            ),
            "The database engine. Done"
        );
        assert_eq!(section_of("/* History */ fix").as_deref(), Some("History"));
    }

    #[test]
    fn titles() {
        let c = WikipediaConfig {
            lang: "en".into(),
            target: WikipediaTarget::Daily { sections: vec![] },
        };
        assert_eq!(title(&c), "Wikipedia: On this day");
        let c = WikipediaConfig {
            lang: "de".into(),
            target: WikipediaTarget::Article {
                title: "Rust_(Programmiersprache)".into(),
                min_bytes: None,
            },
        };
        assert_eq!(
            title(&c),
            "Wikipedia (de): changes to Rust (Programmiersprache)"
        );
    }
}
