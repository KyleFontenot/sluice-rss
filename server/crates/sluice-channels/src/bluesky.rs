//! Bluesky accounts and hashtags, through the public AppView (no account).
//!
//! - account: `resolve` reads `app.bsky.actor.getProfile` (handle → DID,
//!   name, avatar); `fetch` reads
//!   `public.api.bsky.app/xrpc/app.bsky.feed.getAuthorFeed?actor={did}&filter=posts_no_replies`
//!   and skips reposts. It carries like/repost/quote counts for scores, which
//!   the RSS feed (`bsky.app/profile/{did}/rss`) lacks.
//! - hashtag: `app.bsky.feed.searchPosts?q=%23tag&sort=latest`. As of
//!   2026-12 this answers anonymously on `api.bsky.app` but **403s on
//!   `public.api.bsky.app`**; Bluesky documents search as possibly requiring
//!   auth, so hashtag channels may stop working without notice — `resolve`
//!   checks it and says so.
//!
//! Posts have no titles: clients show the author (name, handle, avatar) and
//! the text.

use serde::Deserialize;
use serde_json::Value;

use crate::feed::parse_time;
use crate::http::{self, enc, escape_html, text_to_html};
use crate::{
    BlueskyConfig, BlueskyTarget, ChannelConfig, ChannelError, ChannelSpec, FetchOutcome,
    FetchState, FetchedPost,
};

const PUBLIC_API: &str = "https://public.api.bsky.app/xrpc";
/// Search is refused on the public (cached) AppView but answered here.
const SEARCH_API: &str = "https://api.bsky.app/xrpc";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Profile {
    did: String,
    handle: String,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    avatar: Option<String>,
}

/// Parses `getAuthorFeed` (`{"feed": [{post, reason?}]}`) or `searchPosts`
/// (`{"posts": [...]}`). Reposts are skipped; `min_score` filters on
/// likes + 2 × (reposts + quotes).
pub fn parse_feed(json: &[u8], min_score: Option<i64>) -> Result<Vec<FetchedPost>, ChannelError> {
    let doc: Value =
        serde_json::from_slice(json).map_err(|e| ChannelError::Parse(e.to_string()))?;
    let posts: Vec<&Value> = if let Some(feed) = doc.get("feed").and_then(Value::as_array) {
        feed.iter()
            .filter(|item| {
                item.pointer("/reason/$type")
                    .and_then(Value::as_str)
                    .is_none_or(|t| !t.contains("reasonRepost"))
            })
            .filter_map(|item| item.get("post"))
            .collect()
    } else if let Some(posts) = doc.get("posts").and_then(Value::as_array) {
        posts.iter().collect()
    } else {
        return Err(ChannelError::Parse(
            "neither feed nor posts in response".into(),
        ));
    };
    Ok(posts
        .into_iter()
        .filter_map(|p| {
            let post = convert(p)?;
            let e = post.engagement.unwrap_or(0.0);
            min_score.is_none_or(|m| e >= m as f64).then_some(post)
        })
        .collect())
}

fn convert(p: &Value) -> Option<FetchedPost> {
    let s = |ptr: &str| p.pointer(ptr).and_then(Value::as_str);
    let n = |ptr: &str| p.pointer(ptr).and_then(Value::as_u64).unwrap_or(0) as f64;
    let uri = s("/uri")?;
    let did = s("/author/did")?;
    let rkey = uri.rsplit('/').next()?;
    let url = format!("https://bsky.app/profile/{did}/post/{rkey}");
    let text = s("/record/text").unwrap_or("");

    let mut post = FetchedPost::new(uri, url.clone());
    post.author_handle = s("/author/handle")
        .filter(|h| !h.is_empty() && *h != "handle.invalid")
        .map(|h| format!("@{h}"));
    post.author_avatar = s("/author/avatar")
        .filter(|a| a.starts_with("http"))
        .map(str::to_owned);
    post.author = s("/author/displayName")
        .filter(|n| !n.trim().is_empty())
        .or(s("/author/handle"))
        .map(str::to_owned);
    post.published = s("/record/createdAt")
        .or(s("/indexedAt"))
        .and_then(parse_time);
    post.comments_url = Some(url);

    let mut html = text_to_html(text);
    // Embeds: images, an external link card, a video, or media with a quote.
    let embed = p
        .get("embed")
        .map(|e| e.get("media").unwrap_or(e))
        .cloned()
        .unwrap_or(Value::Null);
    if let Some(images) = embed.get("images").and_then(Value::as_array) {
        for img in images {
            if let Some(full) = img.get("fullsize").and_then(Value::as_str) {
                let alt = img.get("alt").and_then(Value::as_str).unwrap_or("");
                html.push_str(&format!(
                    r#"<p><img src="{}" alt="{}"></p>"#,
                    escape_html(full),
                    escape_html(alt)
                ));
            }
        }
        post.image = images
            .first()
            .and_then(|i| i.get("thumb").or(i.get("fullsize")))
            .and_then(Value::as_str)
            .map(str::to_owned);
    }
    if let Some(ext) = embed.get("external") {
        if let Some(u) = ext.get("uri").and_then(Value::as_str) {
            let title = ext
                .get("title")
                .and_then(Value::as_str)
                .filter(|t| !t.is_empty())
                .unwrap_or(u);
            html.push_str(&format!(
                r#"<p><a href="{}">{}</a></p>"#,
                escape_html(u),
                escape_html(title)
            ));
        }
        if post.image.is_none() {
            post.image = ext.get("thumb").and_then(Value::as_str).map(str::to_owned);
        }
    }
    if post.image.is_none() {
        post.image = embed
            .get("thumbnail")
            .and_then(Value::as_str)
            .map(str::to_owned);
    }
    post.content_html = Some(html);
    let engagement = n("/likeCount") + 2.0 * (n("/repostCount") + n("/quoteCount"));
    Some(post.with_engagement(engagement))
}

pub(crate) fn author_feed_url(actor: &str) -> String {
    format!(
        "{PUBLIC_API}/app.bsky.feed.getAuthorFeed?actor={}&filter=posts_no_replies&limit=50",
        enc(actor)
    )
}

pub(crate) fn search_url(tag: &str, limit: u32) -> String {
    format!(
        "{SEARCH_API}/app.bsky.feed.searchPosts?q={}&sort=latest&limit={limit}",
        enc(&format!("#{tag}"))
    )
}

pub(crate) fn hashtag_title(tag: &str) -> String {
    format!("#{tag} on Bluesky")
}

/// Hashtag channels fetch this many posts.
pub(crate) const HASHTAG_LIMIT: u32 = 50;

pub(crate) async fn resolve(
    http: &reqwest::Client,
    c: &BlueskyConfig,
) -> Result<ChannelSpec, ChannelError> {
    match &c.target {
        BlueskyTarget::Account { actor, .. } => {
            let url = format!(
                "{PUBLIC_API}/app.bsky.actor.getProfile?actor={}",
                enc(actor)
            );
            let profile: Profile = http::get_json(http, &url).await.map_err(|e| match e {
                ChannelError::Status { status: 400, .. } => {
                    ChannelError::NotFound(format!("no Bluesky account {actor}"))
                }
                e => e,
            })?;
            let config = BlueskyConfig {
                target: BlueskyTarget::Account {
                    actor: profile.did.clone(),
                    handle: Some(profile.handle.clone()),
                },
                min_score: c.min_score,
            };
            Ok(ChannelSpec {
                fetch_url: Some(author_feed_url(&profile.did)),
                title: Some(
                    profile
                        .display_name
                        .filter(|n| !n.trim().is_empty())
                        .unwrap_or_else(|| format!("@{}", profile.handle)),
                ),
                site_url: Some(format!("https://bsky.app/profile/{}", profile.handle)),
                icon_url: profile.avatar,
                config: ChannelConfig::Bluesky(config),
            })
        }
        BlueskyTarget::Hashtag { tag } => {
            let url = search_url(tag, 1);
            match http::get_body(http, &url, http::ACCEPT_JSON).await {
                Ok(_) => {}
                Err(e) if e.is_blocked() => {
                    return Err(ChannelError::Blocked(
                        "Bluesky hashtag search needs a signed-in account from this server".into(),
                    ));
                }
                Err(e) => return Err(e),
            }
            Ok(ChannelSpec {
                fetch_url: Some(search_url(tag, HASHTAG_LIMIT)),
                title: Some(hashtag_title(tag)),
                site_url: Some(format!("https://bsky.app/hashtag/{tag}")),
                icon_url: None,
                config: ChannelConfig::Bluesky(c.clone()),
            })
        }
    }
}

pub(crate) async fn fetch(
    http: &reqwest::Client,
    c: &BlueskyConfig,
) -> Result<FetchOutcome, ChannelError> {
    let url = match &c.target {
        BlueskyTarget::Account { actor, .. } => author_feed_url(actor),
        BlueskyTarget::Hashtag { tag } => search_url(tag, HASHTAG_LIMIT),
    };
    let body = http::get_body(http, &url, http::ACCEPT_JSON).await?;
    let posts = parse_feed(&body.bytes, c.min_score)?;
    Ok(FetchOutcome::posts(posts, FetchState::default()))
}
