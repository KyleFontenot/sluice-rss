//! Keyword watches: one query, watched across the sources the user picks.
//!
//! | source          | endpoint (no account needed)                                             |
//! |-----------------|--------------------------------------------------------------------------|
//! | `news`          | Google News search RSS `news.google.com/rss/search?q=…` (Google's terms allow personal, non-commercial use of its feeds) |
//! | `bing`          | Bing News search RSS `bing.com/news/search?q=…&format=rss` (Microsoft: "for your personal, non-commercial use" in an RSS aggregator) |
//! | `hackernews`    | Algolia `hn.algolia.com/api/v1/search_by_date?query=…&tags=story`, last 7 days, optional points threshold |
//! | `arxiv`         | `export.arxiv.org/api/query` (Atom), newest submissions, optional categories; arXiv asks for at most one request every 3 s, which one poll is |
//! | `stackexchange` | `api.stackexchange.com/2.3/search/advanced` (300 keyless requests a day per IP), optional tags, any site |
//! | `lemmy`         | `/api/v3/search?type_=Posts&sort=New` on an instance (lemmy.world by default) |
//! | `mastodon`      | the hashtag timeline of the query as a tag (`/api/v1/timelines/tag/…`): status search needs an account |
//! | `bluesky`       | `api.bsky.app/xrpc/app.bsky.feed.searchPosts` (answers anonymously as of 2026-12; `public.api.bsky.app` refuses search) |
//!
//! Each poll queries every chosen source concurrently. A source that fails
//! is skipped (the outcome's `note` names it) unless every source fails.
//! Results are merged: the same address (ignoring `www.`, tracking
//! parameters and trailing slashes) or the same headline from several
//! sources becomes one post whose `extra.sources` lists them all. Posts
//! whose title or text contains an excluded word are dropped.
//!
//! Every post carries `extra = {"type": "keyword", "query", "sources": [...]}`.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use url::Url;

use crate::http::{self, enc, escape_html, html_to_text};
use crate::{
    ChannelConfig, ChannelError, ChannelSpec, FetchOutcome, FetchState, FetchedPost, bluesky, feed,
    hackernews, lemmy, mastodon, xmlbits,
};

/// One query watched across sources.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeywordConfig {
    /// What to look for, as you'd type it in a search box. Quotes make a
    /// phrase where the source supports them (news, Hacker News, arXiv).
    pub query: String,
    /// Where to look; defaults to news and Hacker News.
    #[serde(default = "default_sources")]
    pub sources: Vec<KeywordSource>,
    /// Drop posts whose title or text contains any of these words.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude: Vec<String>,
    /// Hacker News: only stories with at least this many points.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hn_min_points: Option<i64>,
    /// arXiv categories (`cs.CL`, `astro-ph.GA`); empty means all.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub arxiv_categories: Vec<String>,
    /// Stack Exchange site (`stackoverflow`, `superuser`, `math`...);
    /// `stackoverflow` when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stackexchange_site: Option<String>,
    /// Stack Exchange: only questions with all of these tags.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stackexchange_tags: Vec<String>,
    /// Lemmy instance searched; `lemmy.world` when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lemmy_instance: Option<String>,
    /// Mastodon instance whose hashtag timeline is read; `mastodon.social`
    /// when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mastodon_instance: Option<String>,
    /// News language and region as `en-US`, `de-DE`, `fr-FR`...; `en-US`
    /// when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub news_locale: Option<String>,
}

impl KeywordConfig {
    pub fn new(query: impl Into<String>) -> Self {
        Self {
            query: query.into(),
            sources: default_sources(),
            exclude: Vec::new(),
            hn_min_points: None,
            arxiv_categories: Vec::new(),
            stackexchange_site: None,
            stackexchange_tags: Vec::new(),
            lemmy_instance: None,
            mastodon_instance: None,
            news_locale: None,
        }
    }
}

fn default_sources() -> Vec<KeywordSource> {
    vec![KeywordSource::News, KeywordSource::Hackernews]
}

/// A place a keyword is looked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeywordSource {
    /// Google News search.
    News,
    /// Bing News search.
    Bing,
    Hackernews,
    Arxiv,
    Stackexchange,
    Lemmy,
    Mastodon,
    Bluesky,
}

impl KeywordSource {
    pub const ALL: [KeywordSource; 8] = [
        Self::News,
        Self::Bing,
        Self::Hackernews,
        Self::Arxiv,
        Self::Stackexchange,
        Self::Lemmy,
        Self::Mastodon,
        Self::Bluesky,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::News => "news",
            Self::Bing => "bing",
            Self::Hackernews => "hackernews",
            Self::Arxiv => "arxiv",
            Self::Stackexchange => "stackexchange",
            Self::Lemmy => "lemmy",
            Self::Mastodon => "mastodon",
            Self::Bluesky => "bluesky",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::News => "Google News",
            Self::Bing => "Bing News",
            Self::Hackernews => "Hacker News",
            Self::Arxiv => "arXiv",
            Self::Stackexchange => "Stack Exchange",
            Self::Lemmy => "Lemmy",
            Self::Mastodon => "Mastodon",
            Self::Bluesky => "Bluesky",
        }
    }
}

const DEFAULT_LEMMY: &str = "lemmy.world";
const DEFAULT_MASTODON: &str = "mastodon.social";
/// Hacker News and news results older than this are left out.
const WINDOW_DAYS: i64 = 7;
/// Posts kept per poll, newest first.
const MAX_POSTS: usize = 60;

/// The query, trimmed; an error when empty.
fn query(c: &KeywordConfig) -> Result<&str, ChannelError> {
    let q = c.query.trim();
    if q.is_empty() {
        return Err(ChannelError::InvalidConfig(
            "a keyword watch needs a query".into(),
        ));
    }
    Ok(q)
}

/// The channel's title: `"sqlite" in the news, Hacker News`.
pub(crate) fn title(c: &KeywordConfig) -> String {
    let names: Vec<&str> = c.sources.iter().map(|s| s.label()).collect();
    // A quoted phrase keeps its own quotes, curled: "solar power" → “solar power”.
    let q = c
        .query
        .trim()
        .trim_matches(|ch| matches!(ch, '"' | '“' | '”'));
    match names.as_slice() {
        [] => format!("“{q}”"),
        [one] => format!("“{q}” on {one}"),
        _ if names.len() > 3 => format!("“{q}” in {} sources", names.len()),
        _ => format!("“{q}” on {}", names.join(", ")),
    }
}

fn locale(c: &KeywordConfig) -> (String, String) {
    let raw = c.news_locale.as_deref().unwrap_or("en-US");
    let (lang, region) = raw.split_once(['-', '_']).unwrap_or((raw, "US"));
    let clean = |s: &str| -> String { s.chars().filter(char::is_ascii_alphabetic).collect() };
    let (lang, region) = (clean(lang).to_lowercase(), clean(region).to_uppercase());
    if lang.is_empty() || region.is_empty() {
        ("en".into(), "US".into())
    } else {
        (lang, region)
    }
}

/// The URL each source is read from (relative to `now`, unix seconds).
pub(crate) fn source_url(c: &KeywordConfig, source: KeywordSource, now: i64) -> String {
    let q = c.query.trim();
    match source {
        KeywordSource::News => {
            let (lang, region) = locale(c);
            format!(
                "https://news.google.com/rss/search?q={}&hl={lang}-{region}&gl={region}&ceid={region}:{lang}",
                enc(&format!("{q} when:{WINDOW_DAYS}d"))
            )
        }
        KeywordSource::Bing => {
            let (lang, region) = locale(c);
            format!(
                "https://www.bing.com/news/search?q={}&format=rss&setlang={lang}-{region}",
                enc(q)
            )
        }
        KeywordSource::Hackernews => {
            let mut filters = vec![format!("created_at_i>{}", now - WINDOW_DAYS * 86_400)];
            if let Some(m) = c.hn_min_points {
                filters.push(format!("points>={m}"));
            }
            format!(
                "https://hn.algolia.com/api/v1/search_by_date?query={}&tags=story&hitsPerPage=50&numericFilters={}",
                enc(q),
                enc(&filters.join(","))
            )
        }
        KeywordSource::Arxiv => {
            // all:"two words" for a phrase, all:word for one word.
            let terms = if q.contains(' ') && !q.starts_with('"') {
                format!("all:\"{q}\"")
            } else {
                format!("all:{q}")
            };
            let cats: Vec<String> = c
                .arxiv_categories
                .iter()
                .map(|s| s.trim())
                .filter(|s| {
                    !s.is_empty()
                        && s.chars()
                            .all(|ch| ch.is_ascii_alphanumeric() || ch == '.' || ch == '-')
                })
                .map(|s| format!("cat:{s}"))
                .collect();
            let search = if cats.is_empty() {
                terms
            } else {
                format!("{terms} AND ({})", cats.join(" OR "))
            };
            format!(
                "https://export.arxiv.org/api/query?search_query={}&sortBy=submittedDate&sortOrder=descending&max_results=30",
                enc(&search)
            )
        }
        KeywordSource::Stackexchange => {
            let site = c
                .stackexchange_site
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("stackoverflow");
            let mut url = format!(
                "https://api.stackexchange.com/2.3/search/advanced?order=desc&sort=creation&q={}&site={}&pagesize=30&filter=withbody",
                enc(q),
                enc(site)
            );
            if !c.stackexchange_tags.is_empty() {
                url.push_str("&tagged=");
                url.push_str(&enc(&c.stackexchange_tags.join(";")));
            }
            url
        }
        KeywordSource::Lemmy => {
            let instance = c.lemmy_instance.as_deref().unwrap_or(DEFAULT_LEMMY);
            format!(
                "https://{instance}/api/v3/search?q={}&type_=Posts&sort=New&listing_type=All&limit=30",
                enc(q)
            )
        }
        KeywordSource::Mastodon => {
            let instance = c.mastodon_instance.as_deref().unwrap_or(DEFAULT_MASTODON);
            format!(
                "https://{instance}/api/v1/timelines/tag/{}?limit=40",
                enc(&as_hashtag(q))
            )
        }
        KeywordSource::Bluesky => bluesky::search_query_url(q, 50),
    }
}

/// The query as a hashtag: letters and digits only (`"rust lang"` → `rustlang`).
pub fn as_hashtag(query: &str) -> String {
    query
        .chars()
        .filter(|c| c.is_alphanumeric() || *c == '_')
        .collect::<String>()
        .to_lowercase()
}

pub(crate) fn resolve(c: &KeywordConfig) -> Result<ChannelSpec, ChannelError> {
    query(c)?;
    if c.sources.is_empty() {
        return Err(ChannelError::InvalidConfig(
            "a keyword watch needs at least one source".into(),
        ));
    }
    for instance in [&c.lemmy_instance, &c.mastodon_instance]
        .into_iter()
        .flatten()
    {
        if !crate::recognize::valid_host(instance) {
            return Err(ChannelError::InvalidConfig(format!(
                "{instance:?} is not a server name"
            )));
        }
    }
    let first = c.sources[0];
    Ok(ChannelSpec {
        fetch_url: Some(source_url(c, first, chrono::Utc::now().timestamp())),
        title: Some(title(c)),
        site_url: Some(site_url(c)),
        icon_url: None,
        config: ChannelConfig::Keyword(c.clone()),
    })
}

/// A page showing the same search (Google News, or the first source's).
pub(crate) fn site_url(c: &KeywordConfig) -> String {
    let q = enc(c.query.trim());
    match c.sources.first() {
        Some(KeywordSource::Hackernews) => {
            format!("https://hn.algolia.com/?query={q}&sort=byDate&type=story")
        }
        Some(KeywordSource::Arxiv) => {
            format!(
                "https://arxiv.org/search/?query={q}&searchtype=all&order=-announced_date_first"
            )
        }
        Some(KeywordSource::Bing) => format!("https://www.bing.com/news/search?q={q}"),
        Some(KeywordSource::Stackexchange) => {
            let site = c.stackexchange_site.as_deref().unwrap_or("stackoverflow");
            let host = if site.contains('.') {
                site.to_owned()
            } else {
                format!("{site}.com")
            };
            format!("https://{host}/search?q={q}&tab=newest")
        }
        Some(KeywordSource::Lemmy) => format!(
            "https://{}/search?q={q}&type=Posts&sort=New",
            c.lemmy_instance.as_deref().unwrap_or(DEFAULT_LEMMY)
        ),
        Some(KeywordSource::Mastodon) => format!(
            "https://{}/tags/{}",
            c.mastodon_instance.as_deref().unwrap_or(DEFAULT_MASTODON),
            as_hashtag(&c.query)
        ),
        Some(KeywordSource::Bluesky) => format!("https://bsky.app/search?q={q}"),
        _ => format!("https://news.google.com/search?q={q}"),
    }
}

/// Parses one source's response into posts tagged with that source.
pub fn parse_source(
    source: KeywordSource,
    c: &KeywordConfig,
    body: &[u8],
    base: &str,
) -> Result<Vec<FetchedPost>, ChannelError> {
    let base_url = Url::parse(base).map_err(|e| ChannelError::InvalidUrl(e.to_string()))?;
    let mut posts = match source {
        KeywordSource::News => news_items(body, &base_url, NewsFlavor::Google)?,
        KeywordSource::Bing => news_items(body, &base_url, NewsFlavor::Bing)?,
        KeywordSource::Hackernews => hackernews::parse_hits(body, c.hn_min_points)?,
        KeywordSource::Arxiv => arxiv(body, &base_url)?,
        KeywordSource::Stackexchange => stackexchange(body)?,
        KeywordSource::Lemmy => {
            let instance = base_url.host_str().unwrap_or(DEFAULT_LEMMY).to_owned();
            lemmy::parse_posts(
                body,
                &instance,
                lemmy::Filter {
                    min_score: None,
                    include_nsfw: false,
                },
            )?
        }
        KeywordSource::Mastodon => mastodon::parse_statuses(body, None)?,
        KeywordSource::Bluesky => bluesky::parse_feed(body, None)?,
    };
    for p in &mut posts {
        // Social posts have no headline: the start of the text stands in,
        // so the watch reads like a list of results.
        if p.title.as_deref().is_none_or(|t| t.trim().is_empty()) {
            let text = p
                .content_html
                .as_deref()
                .map(html_to_text)
                .unwrap_or_default();
            p.title = Some(shorten(&text, 110)).filter(|t| !t.is_empty());
        }
        p.extra = Some(json!({
            "type": "keyword",
            "query": c.query.trim(),
            "sources": [source.as_str()],
        }));
    }
    Ok(posts)
}

#[derive(Clone, Copy, PartialEq)]
enum NewsFlavor {
    Google,
    Bing,
}

/// Google News and Bing News search feeds: the outlet becomes the author.
/// Google titles end in ` - Outlet`; Bing links go through a click
/// tracker whose `url` parameter is the article.
fn news_items(
    body: &[u8],
    base: &Url,
    flavor: NewsFlavor,
) -> Result<Vec<FetchedPost>, ChannelError> {
    let parsed = feed::parse(body, base, feed::Flavor::Plain)?;
    let xml = String::from_utf8_lossy(body);
    let raw = xmlbits::items(&xml);
    let mut out = Vec::new();
    for (i, mut post) in parsed.posts.into_iter().enumerate() {
        let item = raw.get(i).copied().unwrap_or("");
        let outlet = match flavor {
            NewsFlavor::Google => xmlbits::text(item, "source"),
            NewsFlavor::Bing => xmlbits::text(item, "News:Source"),
        };
        if flavor == NewsFlavor::Bing {
            if let Some(real) = Url::parse(&post.url).ok().and_then(|u| {
                u.query_pairs()
                    .find(|(k, _)| k == "url")
                    .map(|(_, v)| v.into_owned())
            }) && real.starts_with("http")
            {
                post.url = real;
            }
            post.image =
                xmlbits::text(item, "News:Image").map(|u| u.replacen("http://", "https://", 1));
        }
        if let (Some(title), Some(outlet)) = (&post.title, &outlet)
            && let Some(stripped) = title.strip_suffix(&format!(" - {outlet}"))
        {
            post.title = Some(stripped.trim().to_owned());
        }
        let summary = match flavor {
            // Google's description is the headline again as a link.
            NewsFlavor::Google => String::new(),
            NewsFlavor::Bing => post
                .content_html
                .as_deref()
                .map(html_to_text)
                .unwrap_or_default(),
        };
        let mut html = String::new();
        if !summary.is_empty() {
            html.push_str(&format!("<p>{}</p>", escape_html(&summary)));
        }
        if let Some(o) = &outlet {
            html.push_str(&format!(
                r#"<p><a href="{}">Read at {}</a></p>"#,
                escape_html(&post.url),
                escape_html(o)
            ));
        }
        post.content_html = Some(html);
        post.author = outlet;
        // The feed's guid is the search engine's; the address is the story.
        post.guid = post.url.clone();
        out.push(post);
    }
    Ok(out)
}

/// arXiv's Atom answer: the abstract as text, authors joined.
fn arxiv(body: &[u8], base: &Url) -> Result<Vec<FetchedPost>, ChannelError> {
    let parsed = feed::parse(body, base, feed::Flavor::Plain)?;
    let xml = String::from_utf8_lossy(body);
    let raw = xmlbits::items(&xml);
    Ok(parsed
        .posts
        .into_iter()
        .enumerate()
        .map(|(i, mut p)| {
            let entry = raw.get(i).copied().unwrap_or("");
            // Every <name> inside the entry's <author> elements.
            let authors: Vec<String> = entry
                .split("<author>")
                .skip(1)
                .filter_map(|a| xmlbits::text(a, "name"))
                .collect();
            if authors.len() > 1 {
                p.author = Some(if authors.len() > 4 {
                    format!("{} et al.", authors[..3].join(", "))
                } else {
                    authors.join(", ")
                });
            }
            if let Some(title) = &p.title {
                p.title = Some(title.split_whitespace().collect::<Vec<_>>().join(" "));
            }
            let abstract_text = p
                .content_html
                .as_deref()
                .map(html_to_text)
                .unwrap_or_default();
            let mut html = format!("<p>{}</p>", escape_html(&abstract_text));
            let pdf = p.url.replacen("/abs/", "/pdf/", 1);
            if pdf != p.url {
                html.push_str(&format!(
                    r#"<p><a href="{}">PDF</a></p>"#,
                    escape_html(&pdf)
                ));
            }
            p.content_html = Some(html);
            p
        })
        .collect())
}

/// Stack Exchange `search/advanced` with `filter=withbody`.
fn stackexchange(body: &[u8]) -> Result<Vec<FetchedPost>, ChannelError> {
    let doc: Value =
        serde_json::from_slice(body).map_err(|e| ChannelError::Parse(e.to_string()))?;
    if let Some(msg) = doc.get("error_message").and_then(Value::as_str) {
        return Err(ChannelError::Blocked(format!("Stack Exchange: {msg}")));
    }
    let items = doc
        .get("items")
        .and_then(Value::as_array)
        .ok_or_else(|| ChannelError::Parse("no items in Stack Exchange answer".into()))?;
    Ok(items
        .iter()
        .filter_map(|q| {
            let link = q.get("link")?.as_str()?;
            let id = q.get("question_id").and_then(Value::as_i64)?;
            let mut post = FetchedPost::new(format!("se:{id}"), link);
            post.title = q
                .get("title")
                .and_then(Value::as_str)
                .map(xmlbits::decode)
                .map(|t| xmlbits::decode(&t));
            post.author = q
                .pointer("/owner/display_name")
                .and_then(Value::as_str)
                .map(xmlbits::decode);
            post.author_avatar = q
                .pointer("/owner/profile_image")
                .and_then(Value::as_str)
                .filter(|u| u.starts_with("https://"))
                .map(str::to_owned);
            post.published = q
                .get("creation_date")
                .and_then(Value::as_i64)
                .and_then(|t| chrono::DateTime::from_timestamp(t, 0));
            post.comments = q.get("answer_count").and_then(Value::as_u64);
            post.comments_url = Some(link.to_owned());
            let tags: Vec<&str> = q
                .get("tags")
                .and_then(Value::as_array)
                .map(|t| t.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            let mut html = q
                .get("body")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            if !tags.is_empty() {
                html.push_str(&format!("<p>Tags: {}</p>", escape_html(&tags.join(", "))));
            }
            post.content_html = Some(html);
            let score = q.get("score").and_then(Value::as_i64).unwrap_or(0);
            Some(post.with_engagement(score as f64))
        })
        .collect())
}

fn shorten(text: &str, max: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let cut: String = text.chars().take(max).collect();
    let cut = cut
        .rsplit_once(' ')
        .map(|(a, _)| a)
        .filter(|a| a.len() > max / 2)
        .unwrap_or(&cut);
    format!("{}…", cut.trim_end_matches([',', '.', ';', ':']))
}

/// The address a post is matched by across sources: scheme, `www.`,
/// tracking parameters, fragment and trailing slash ignored.
pub fn match_key(url: &str) -> String {
    let Ok(mut u) = Url::parse(url) else {
        return url.trim().to_lowercase();
    };
    u.set_fragment(None);
    let kept: Vec<(String, String)> = u
        .query_pairs()
        .filter(|(k, _)| {
            let k = k.to_ascii_lowercase();
            !(k.starts_with("utm_")
                || matches!(
                    k.as_str(),
                    "ref" | "fbclid" | "gclid" | "mc_cid" | "mc_eid" | "ocid"
                ))
        })
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    if kept.is_empty() {
        u.set_query(None);
    } else {
        u.query_pairs_mut().clear().extend_pairs(kept);
    }
    let host = u
        .host_str()
        .unwrap_or("")
        .trim_start_matches("www.")
        .to_lowercase();
    let path = u.path().trim_end_matches('/');
    match u.query() {
        Some(q) => format!("{host}{path}?{q}"),
        None => format!("{host}{path}"),
    }
}

fn title_key(title: &str) -> Option<String> {
    let key: String = title
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect();
    // Short titles ("Update", "Help") would merge unrelated posts.
    (key.chars().count() >= 24).then_some(key)
}

/// Merges posts from every source: one post per address or headline, with
/// the sources that found it; excluded words dropped; newest first.
pub fn merge(c: &KeywordConfig, batches: Vec<Vec<FetchedPost>>) -> Vec<FetchedPost> {
    let exclude: Vec<String> = c
        .exclude
        .iter()
        .map(|w| w.trim().to_lowercase())
        .filter(|w| !w.is_empty())
        .collect();
    let mut out: Vec<FetchedPost> = Vec::new();
    let mut by_url: HashMap<String, usize> = HashMap::new();
    let mut by_title: HashMap<String, usize> = HashMap::new();
    for post in batches.into_iter().flatten() {
        if !exclude.is_empty() {
            let haystack = format!(
                "{} {}",
                post.title.as_deref().unwrap_or(""),
                post.content_html
                    .as_deref()
                    .map(html_to_text)
                    .unwrap_or_default()
            )
            .to_lowercase();
            if exclude.iter().any(|w| contains_word(&haystack, w)) {
                continue;
            }
        }
        let url_key = match_key(&post.url);
        let t_key = post.title.as_deref().and_then(title_key);
        let existing = by_url
            .get(&url_key)
            .or_else(|| t_key.as_ref().and_then(|k| by_title.get(k)))
            .copied();
        match existing {
            Some(i) => absorb(&mut out[i], post),
            None => {
                let i = out.len();
                by_url.insert(url_key.clone(), i);
                if let Some(k) = t_key {
                    by_title.entry(k).or_insert(i);
                }
                let mut post = post;
                post.guid = format!("kw:{url_key}");
                out.push(post);
            }
        }
    }
    out.sort_by_key(|p| std::cmp::Reverse(p.published));
    fair_share(out, MAX_POSTS)
}

/// Keeps at most `max` posts, newest first, without letting a busy source
/// (Bluesky posts by the minute) crowd out a slow one (arXiv by the day):
/// each source first gets an equal share, then the newest fill the rest.
fn fair_share(posts: Vec<FetchedPost>, max: usize) -> Vec<FetchedPost> {
    if posts.len() <= max {
        return posts;
    }
    let source = |p: &FetchedPost| -> String {
        p.extra
            .as_ref()
            .and_then(|e| e.pointer("/sources/0"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_owned()
    };
    let sources: std::collections::HashSet<String> = posts.iter().map(source).collect();
    let share = (max / sources.len().max(1)).max(1);
    let mut taken: HashMap<String, usize> = HashMap::new();
    let mut keep = vec![false; posts.len()];
    let mut kept = 0;
    for (i, p) in posts.iter().enumerate() {
        let n = taken.entry(source(p)).or_default();
        if *n < share && kept < max {
            *n += 1;
            keep[i] = true;
            kept += 1;
        }
    }
    for k in &mut keep {
        if kept >= max {
            break;
        }
        if !*k {
            *k = true;
            kept += 1;
        }
    }
    posts
        .into_iter()
        .zip(keep)
        .filter_map(|(p, k)| k.then_some(p))
        .collect()
}

/// Whether `word` occurs in `haystack` on word boundaries (both lowercase).
fn contains_word(haystack: &str, word: &str) -> bool {
    let mut from = 0;
    while let Some(i) = haystack[from..].find(word) {
        let at = from + i;
        let before = haystack[..at].chars().next_back();
        let after = haystack[at + word.len()..].chars().next();
        if before.is_none_or(|c| !c.is_alphanumeric()) && after.is_none_or(|c| !c.is_alphanumeric())
        {
            return true;
        }
        from = at + word.len();
    }
    false
}

/// Folds a duplicate into the post already kept: its sources, and the
/// scores, comments and image the first lacked.
fn absorb(kept: &mut FetchedPost, other: FetchedPost) {
    let other_sources: Vec<Value> = other
        .extra
        .as_ref()
        .and_then(|e| e.get("sources"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if let Some(sources) = kept
        .extra
        .as_mut()
        .and_then(|e| e.get_mut("sources"))
        .and_then(Value::as_array_mut)
    {
        for s in other_sources {
            if !sources.contains(&s) {
                sources.push(s);
            }
        }
    }
    if other.engagement.unwrap_or(0.0) > kept.engagement.unwrap_or(0.0) {
        kept.engagement = other.engagement;
        kept.score = other.score;
    }
    if kept.comments_url.is_none() || kept.comments.is_none() && other.comments.is_some() {
        kept.comments_url = other.comments_url.or(kept.comments_url.take());
        kept.comments = other.comments.or(kept.comments);
    }
    if kept.image.is_none() {
        kept.image = other.image;
    }
    if kept.published.is_none()
        || other
            .published
            .is_some_and(|o| kept.published.is_some_and(|k| o < k))
    {
        kept.published = other.published.or(kept.published);
    }
}

pub(crate) async fn fetch(
    http: &reqwest::Client,
    c: &KeywordConfig,
) -> Result<FetchOutcome, ChannelError> {
    query(c)?;
    let now = chrono::Utc::now().timestamp();
    let mut sources = c.sources.clone();
    sources.dedup();
    let requests = sources.iter().map(|&source| {
        let url = source_url(c, source, now);
        async move {
            let accept = match source {
                KeywordSource::News | KeywordSource::Bing | KeywordSource::Arxiv => {
                    http::ACCEPT_FEED
                }
                _ => http::ACCEPT_JSON,
            };
            let body = http::get_with(http, &url, accept, None, source != KeywordSource::Arxiv)
                .await
                .and_then(|got| match got {
                    http::Got::Body(b) => Ok(b),
                    http::Got::NotModified => Err(ChannelError::Status {
                        status: 304,
                        url: url.clone(),
                    }),
                });
            let parsed = body.and_then(|b| parse_source(source, c, &b.bytes, b.url.as_str()));
            (source, parsed)
        }
    });
    let results = join_all(requests).await;
    let mut batches = Vec::new();
    let mut failed = Vec::new();
    let mut first_error = None;
    for (source, result) in results {
        match result {
            Ok(posts) => batches.push(posts),
            Err(e) => {
                failed.push(format!("{} ({e})", source.label()));
                first_error.get_or_insert(e);
            }
        }
    }
    if batches.is_empty()
        && let Some(e) = first_error
    {
        return Err(e);
    }
    let mut outcome = FetchOutcome::posts(merge(c, batches), FetchState::default());
    if !failed.is_empty() {
        outcome.note = Some(format!("Not checked this time: {}", failed.join("; ")));
    }
    Ok(outcome)
}

/// Runs futures concurrently and returns their outputs in order.
pub(crate) async fn join_all<F: std::future::Future>(
    futures: impl Iterator<Item = F>,
) -> Vec<F::Output> {
    let mut set = Vec::new();
    for f in futures {
        set.push(Box::pin(f));
    }
    let mut out: Vec<Option<F::Output>> = (0..set.len()).map(|_| None).collect();
    std::future::poll_fn(|cx| {
        let mut pending = false;
        for (i, f) in set.iter_mut().enumerate() {
            if out[i].is_some() {
                continue;
            }
            match f.as_mut().poll(cx) {
                std::task::Poll::Ready(v) => out[i] = Some(v),
                std::task::Poll::Pending => pending = true,
            }
        }
        if pending {
            std::task::Poll::Pending
        } else {
            std::task::Poll::Ready(())
        }
    })
    .await;
    out.into_iter()
        .map(|o| o.expect("every future finished"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_ignore_tracking_and_www() {
        assert_eq!(
            match_key("https://www.Example.com/a/b/?utm_source=x&id=3#top"),
            "example.com/a/b?id=3"
        );
        assert_eq!(
            match_key("http://example.com/a"),
            match_key("https://example.com/a/")
        );
    }

    #[test]
    fn words() {
        assert!(contains_word("a crypto coin", "crypto"));
        assert!(!contains_word("cryptography", "crypto"));
        assert_eq!(as_hashtag("Rust lang!"), "rustlang");
    }

    #[test]
    fn titles() {
        let mut c = KeywordConfig::new("sqlite");
        assert_eq!(title(&c), "“sqlite” on Google News, Hacker News");
        c.sources = vec![KeywordSource::Arxiv];
        assert_eq!(title(&c), "“sqlite” on arXiv");
        c.query = "\"solar power\"".into();
        assert_eq!(title(&c), "“solar power” on arXiv");
    }
}
