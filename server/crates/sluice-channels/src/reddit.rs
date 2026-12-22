//! Reddit subreddits and users.
//!
//! Fetch strategy: the listing JSON (`/r/{name}/{sort}.json?limit=100&raw_json=1`,
//! `/user/{name}/submitted.json`), which carries each post's score and
//! comment count, tried on `www.reddit.com` then `old.reddit.com`; then the
//! Atom feeds (`.rss`) on both hosts, which work without scores.
//!
//! Reddit requires a descriptive User-Agent ([`crate::USER_AGENT`]), allows
//! roughly 10 unauthenticated requests a minute, and refuses some networks
//! outright (HTTP 403 "blocked by network security", or a redirect to the
//! login page). On a 429 the fetcher stops at once rather than trying other
//! URLs; when every variant is refused it returns
//! [`ChannelError::Blocked`] with a message the UI can show. The robust fix
//! is Reddit's app-only OAuth (`oauth.reddit.com` with a client id), which
//! this crate does not implement.
//!
//! With `min_score`, a poll reads the `top` listing of the past week (unless
//! the config asks for another sort): every post above the threshold in that
//! window is returned with its current score, so a post is emitted on the
//! first poll after it crosses the threshold and its score is refreshed on
//! later polls.

use serde::Deserialize;

use crate::feed::{self, Flavor};
use crate::http::{self, Got, escape_html};
use crate::{
    ChannelConfig, ChannelError, ChannelSpec, FetchOutcome, FetchState, FetchedPost, RedditConfig,
    RedditSort, RedditTarget,
};

/// The message shown when Reddit refuses this server.
pub const BLOCKED_MESSAGE: &str = "Reddit is refusing requests from this server; try again later";

#[derive(Deserialize)]
struct Listing {
    data: ListingData,
}

#[derive(Deserialize)]
struct ListingData {
    children: Vec<Child>,
}

#[derive(Deserialize)]
struct Child {
    kind: String,
    data: Post,
}

#[derive(Deserialize)]
struct Post {
    id: String,
    #[serde(default)]
    name: Option<String>,
    title: String,
    #[serde(default)]
    url: Option<String>,
    permalink: String,
    #[serde(default)]
    author: Option<String>,
    #[serde(default)]
    score: i64,
    #[serde(default)]
    created_utc: f64,
    #[serde(default)]
    selftext_html: Option<String>,
    #[serde(default)]
    is_self: bool,
    #[serde(default)]
    stickied: bool,
    #[serde(default)]
    thumbnail: Option<String>,
    #[serde(default)]
    preview: Option<Preview>,
    #[serde(default)]
    subreddit_name_prefixed: Option<String>,
}

#[derive(Deserialize)]
struct Preview {
    #[serde(default)]
    images: Vec<PreviewImage>,
}

#[derive(Deserialize)]
struct PreviewImage {
    source: PreviewSource,
}

#[derive(Deserialize)]
struct PreviewSource {
    url: String,
}

/// Parses a listing (`/r/x/hot.json`). Stickied posts are skipped (they're
/// moderator notices, pinned regardless of age); `min_score` drops posts
/// below that score.
pub fn parse_listing(
    json: &[u8],
    min_score: Option<i64>,
) -> Result<Vec<FetchedPost>, ChannelError> {
    let listing: Listing =
        serde_json::from_slice(json).map_err(|e| ChannelError::Parse(e.to_string()))?;
    Ok(listing
        .data
        .children
        .into_iter()
        .filter(|c| c.kind == "t3")
        .map(|c| c.data)
        .filter(|p| !p.stickied && min_score.is_none_or(|m| p.score >= m))
        .map(convert)
        .collect())
}

fn convert(p: Post) -> FetchedPost {
    let comments = format!("https://www.reddit.com{}", p.permalink);
    let url = match (&p.url, p.is_self) {
        (Some(u), false) if u.starts_with("http") => u.clone(),
        _ => comments.clone(),
    };
    let mut post = FetchedPost::new(
        p.name.clone().unwrap_or_else(|| format!("t3_{}", p.id)),
        url,
    );
    post.title = Some(p.title.clone());
    post.author = p.author.clone().map(|a| format!("u/{a}"));
    post.published = chrono::DateTime::from_timestamp(p.created_utc as i64, 0);
    post.comments_url = Some(comments.clone());
    post.image = p
        .preview
        .as_ref()
        .and_then(|pr| pr.images.first())
        .map(|i| i.source.url.clone())
        .or_else(|| p.thumbnail.clone().filter(|t| t.starts_with("http")));
    let mut html = p.selftext_html.clone().unwrap_or_default();
    if !p.is_self {
        html.push_str(&format!(
            r#"<p><a href="{}">{}</a></p>"#,
            escape_html(&post.url),
            escape_html(&post.url)
        ));
    }
    html.push_str(&format!(
        r#"<p><a href="{}">Comments on {}</a></p>"#,
        escape_html(&comments),
        escape_html(p.subreddit_name_prefixed.as_deref().unwrap_or("Reddit"))
    ));
    post.content_html = Some(html);
    post.with_engagement(p.score.max(0) as f64)
}

/// The sort actually polled: a threshold implies the past week's top.
fn effective_sort(c: &RedditConfig) -> RedditSort {
    if c.min_score.is_some() && c.sort == RedditSort::Hot {
        RedditSort::Top
    } else {
        c.sort
    }
}

/// Path and query for a listing, without extension: e.g. `/r/rust/top`, `t=week`.
fn listing(c: &RedditConfig) -> (String, String) {
    let sort = effective_sort(c);
    match &c.target {
        RedditTarget::Subreddit { name } => {
            let s = match sort {
                RedditSort::Hot => "hot",
                RedditSort::New => "new",
                RedditSort::Rising => "rising",
                RedditSort::Top => "top",
            };
            let t = if sort == RedditSort::Top {
                "&t=week"
            } else {
                ""
            };
            (format!("/r/{name}/{s}"), t.to_owned())
        }
        RedditTarget::User { name } => {
            let q = match sort {
                RedditSort::Top => "&sort=top&t=week",
                _ => "&sort=new",
            };
            (format!("/user/{name}/submitted"), q.to_owned())
        }
    }
}

fn site_url(c: &RedditConfig) -> String {
    match &c.target {
        RedditTarget::Subreddit { name } => format!("https://www.reddit.com/r/{name}/"),
        RedditTarget::User { name } => format!("https://www.reddit.com/user/{name}/"),
    }
}

/// URLs tried in order: JSON on both hosts, then RSS on both hosts.
pub(crate) fn urls(c: &RedditConfig) -> Vec<(String, bool)> {
    let (path, q) = listing(c);
    let mut out = Vec::new();
    for host in ["www.reddit.com", "old.reddit.com"] {
        out.push((
            format!("https://{host}{path}.json?limit=100&raw_json=1{q}"),
            true,
        ));
    }
    for host in ["www.reddit.com", "old.reddit.com"] {
        let q = q.trim_start_matches('&');
        let q = if q.is_empty() {
            String::new()
        } else {
            format!("?{q}")
        };
        out.push((format!("https://{host}{path}.rss{q}"), false));
    }
    out
}

pub(crate) fn resolve(c: &RedditConfig) -> ChannelSpec {
    let title = match &c.target {
        RedditTarget::Subreddit { name } => format!("r/{name}"),
        RedditTarget::User { name } => format!("u/{name}"),
    };
    ChannelSpec {
        fetch_url: urls(c).first().map(|(u, _)| u.clone()),
        title: Some(title),
        site_url: Some(site_url(c)),
        icon_url: None,
        config: ChannelConfig::Reddit(c.clone()),
    }
}

pub(crate) async fn fetch(
    http: &reqwest::Client,
    c: &RedditConfig,
    state: &FetchState,
) -> Result<FetchOutcome, ChannelError> {
    let mut last_error = None;
    for (url, is_json) in urls(c) {
        let accept = if is_json {
            http::ACCEPT_JSON
        } else {
            http::ACCEPT_FEED
        };
        match http::get_with(http, &url, accept, None, false).await {
            Ok(Got::Body(body)) => {
                // Login walls and block pages come back as HTML.
                if body.looks_like_html() || body.url.path().starts_with("/login") {
                    last_error = Some(ChannelError::Blocked(BLOCKED_MESSAGE.into()));
                    continue;
                }
                if is_json {
                    let posts = parse_listing(&body.bytes, c.min_score)?;
                    return Ok(FetchOutcome::posts(posts, state.clone()));
                }
                let parsed = feed::parse(&body.bytes, &body.url, Flavor::Plain)?;
                let mut out = FetchOutcome::posts(parsed.posts, state.clone());
                out.title = parsed.title;
                out.note = Some(if c.min_score.is_some() {
                    "Reddit JSON refused; using RSS, which has no scores, so min_score can't be applied".into()
                } else {
                    "Reddit JSON refused; using RSS (no scores)".into()
                });
                if c.min_score.is_some() {
                    // Without scores the threshold can't be honoured; emit nothing
                    // rather than everything.
                    out.posts.clear();
                }
                return Ok(out);
            }
            Ok(Got::NotModified) => return Ok(FetchOutcome::not_modified(state)),
            // old.reddit.com redirects anonymous clients to a login page.
            Err(ChannelError::Status { url, .. }) if url.contains("/login") => {
                last_error = Some(ChannelError::Blocked(BLOCKED_MESSAGE.into()));
            }
            Err(ChannelError::Status { status: 429, .. }) => {
                return Err(ChannelError::Blocked(format!(
                    "{BLOCKED_MESSAGE} (rate limited)"
                )));
            }
            Err(e) if e.is_blocked() => {
                last_error = Some(ChannelError::Blocked(BLOCKED_MESSAGE.into()))
            }
            // A 404 from the JSON listing means no such subreddit or user. The
            // RSS endpoint also answers 404 when it refuses a client, so after
            // a refusal a 404 there counts as one more refusal.
            Err(ChannelError::Status { status: 404, .. })
                if is_json || !last_error.as_ref().is_some_and(ChannelError::is_blocked) =>
            {
                return Err(ChannelError::NotFound(format!("{} on Reddit", site_url(c))));
            }
            Err(ChannelError::Status { status: 404, .. }) => {}
            Err(e) => last_error = Some(e),
        }
    }
    Err(last_error.unwrap_or_else(|| ChannelError::Blocked(BLOCKED_MESSAGE.into())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(min: Option<i64>) -> RedditConfig {
        RedditConfig {
            target: RedditTarget::Subreddit {
                name: "woodworking".into(),
            },
            sort: RedditSort::Hot,
            min_score: min,
        }
    }

    #[test]
    fn url_variants() {
        let u = urls(&cfg(None));
        assert_eq!(
            u[0].0,
            "https://www.reddit.com/r/woodworking/hot.json?limit=100&raw_json=1"
        );
        assert_eq!(
            u[1].0,
            "https://old.reddit.com/r/woodworking/hot.json?limit=100&raw_json=1"
        );
        assert_eq!(u[2].0, "https://www.reddit.com/r/woodworking/hot.rss");
        let u = urls(&cfg(Some(500)));
        assert_eq!(
            u[0].0,
            "https://www.reddit.com/r/woodworking/top.json?limit=100&raw_json=1&t=week"
        );
        assert_eq!(
            u[3].0,
            "https://old.reddit.com/r/woodworking/top.rss?t=week"
        );
        let user = RedditConfig {
            target: RedditTarget::User {
                name: "spez".into(),
            },
            sort: RedditSort::Hot,
            min_score: None,
        };
        assert_eq!(
            urls(&user)[0].0,
            "https://www.reddit.com/user/spez/submitted.json?limit=100&raw_json=1&sort=new"
        );
    }
}
