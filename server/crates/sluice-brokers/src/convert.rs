//! Broker posts as Sluice posts: [`FetchedPost`]s whose `extra` carries
//! what clients render (see docs/API.md, "Entry extras"):
//!
//! - `instagram_post`: `{type, id, shortcode, username, display_name,
//!   verified, product_type, is_reel, media: [{type, url, video_url, width,
//!   height, duration}], likes, comments, views, hashtags, mentions,
//!   tagged_users, pinned, duration, sound}`
//! - `tiktok_video`: `{type, id, username, display_name, verified, cover,
//!   video_url, duration, views, likes, comments, shares, saves, sound:
//!   {title, author}, pinned, hashtags}`
//! - `reddit_post`: `{type, id, subreddit, subscribers, flair, score,
//!   upvote_ratio, num_comments, permalink, link_url, domain, selftext,
//!   media: [...]}`
//!
//! Media URLs here are the broker's (often signed, expiring within a day);
//! the engine replaces them with Sluice's own copies at ingest.

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sluice_channels::FetchedPost;

use crate::model::{InstagramPost, Media, RedditPost, TiktokVideo};

fn post(guid: String, url: String) -> FetchedPost {
    FetchedPost {
        guid,
        url,
        title: None,
        author: None,
        content_html: None,
        published: None,
        engagement: None,
        score: None,
        comments: None,
        comments_url: None,
        enclosures: Vec::new(),
        image: None,
        author_avatar: None,
        author_handle: None,
        origin: None,
        extra: None,
    }
}

fn engagement(p: &mut FetchedPost, n: Option<f64>) {
    if let Some(n) = n.filter(|n| n.is_finite()) {
        p.engagement = Some(n);
        p.score = Some(sluice_channels::score::normalize(n));
    }
}

fn time(secs: Option<i64>) -> Option<DateTime<Utc>> {
    secs.filter(|s| *s > 0)
        .and_then(|s| DateTime::from_timestamp(s, 0))
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// A caption as HTML: escaped, `#tags` and `@mentions` linked through
/// `tag_url` and `user_url`, line breaks kept.
pub fn caption_html(
    caption: &str,
    tag_url: impl Fn(&str) -> String,
    user_url: impl Fn(&str) -> String,
) -> String {
    let mut out = String::with_capacity(caption.len() + 32);
    let chars: Vec<char> = caption.chars().collect();
    let mut i = 0;
    let word = |c: char| c.is_alphanumeric() || c == '_' || c == '.';
    while i < chars.len() {
        let c = chars[i];
        let prev_ok = i == 0 || !word(chars[i - 1]);
        if (c == '#' || c == '@') && prev_ok && i + 1 < chars.len() && word(chars[i + 1]) {
            let mut j = i + 1;
            while j < chars.len() && word(chars[j]) {
                j += 1;
            }
            // A trailing dot ends a sentence, not a handle.
            while j > i + 1 && chars[j - 1] == '.' {
                j -= 1;
            }
            let name: String = chars[i + 1..j].iter().collect();
            let href = if c == '#' {
                tag_url(&name)
            } else {
                user_url(&name)
            };
            out.push_str(&format!(
                "<a href=\"{}\">{c}{}</a>",
                escape(&href),
                escape(&name)
            ));
            i = j;
            continue;
        }
        match c {
            '\n' => out.push_str("<br>"),
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            other => out.push(other),
        }
        i += 1;
    }
    if out.is_empty() {
        out
    } else {
        format!("<p>{out}</p>")
    }
}

fn media_json(m: &Media) -> Value {
    json!({
        "type": match m.kind.as_str() {
            "video" | "gif" => m.kind.as_str(),
            _ => "photo",
        },
        "url": m.url,
        "video_url": m.video_url,
        "width": m.width,
        "height": m.height,
        "duration": m.duration_seconds,
    })
}

fn http_only(u: Option<&str>) -> Option<String> {
    u.filter(|u| u.starts_with("https://") || u.starts_with("http://"))
        .map(str::to_owned)
}

/// Instagram posts of `handle`'s account.
pub fn instagram(posts: &[InstagramPost], handle: &str) -> Vec<FetchedPost> {
    posts
        .iter()
        .filter(|p| !p.id.is_empty())
        .map(|p| {
            let username = p.username.clone().unwrap_or_else(|| handle.to_owned());
            let url = http_only(p.url.as_deref()).unwrap_or_else(|| match &p.shortcode {
                Some(code) => format!("https://www.instagram.com/p/{code}/"),
                None => format!("https://www.instagram.com/{username}/"),
            });
            let mut out = post(format!("instagram:{}", p.id), url.clone());
            out.author = p
                .display_name
                .clone()
                .filter(|n| !n.trim().is_empty())
                .or_else(|| Some(username.clone()));
            out.author_handle = Some(format!("@{username}"));
            out.author_avatar = http_only(p.avatar_url.as_deref());
            out.content_html = p.caption.as_deref().map(|c| {
                caption_html(
                    c,
                    |t| format!("https://www.instagram.com/explore/tags/{t}/"),
                    |u| format!("https://www.instagram.com/{u}/"),
                )
            });
            out.published = time(p.created_utc);
            engagement(&mut out, p.likes.map(|n| n as f64));
            out.comments = p.comments;
            out.comments_url = Some(url);
            let is_reel = matches!(p.product_type.as_deref(), Some("clips" | "reel" | "reels"));
            let sound = (p.sound_title.is_some() || p.sound_author.is_some())
                .then(|| json!({"title": p.sound_title, "author": p.sound_author}));
            out.extra = Some(json!({
                "type": "instagram_post",
                "id": p.id,
                "shortcode": p.shortcode,
                "username": username,
                "display_name": p.display_name,
                "verified": p.verified.unwrap_or(false),
                "product_type": p.product_type,
                "is_reel": is_reel,
                "media": p.media.iter().map(media_json).collect::<Vec<_>>(),
                "likes": p.likes,
                "comments": p.comments,
                "views": p.views,
                "hashtags": p.hashtags,
                "mentions": p.mentions,
                "tagged_users": p.tagged_users,
                "pinned": p.is_pinned.unwrap_or(false),
                "duration": p.duration_seconds,
                "alt_text": p.alt_text,
                "sound": sound,
            }));
            out
        })
        .collect()
}

/// TikTok videos of `handle`'s account.
pub fn tiktok(videos: &[TiktokVideo], handle: &str) -> Vec<FetchedPost> {
    videos
        .iter()
        .filter(|v| !v.id.is_empty())
        .map(|v| {
            let username = v
                .author_handle
                .clone()
                .unwrap_or_else(|| handle.to_owned())
                .trim_start_matches('@')
                .to_owned();
            let url = http_only(v.url.as_deref())
                .unwrap_or_else(|| format!("https://www.tiktok.com/@{username}/video/{}", v.id));
            let mut out = post(format!("tiktok:{}", v.id), url.clone());
            out.author = v
                .author_name
                .clone()
                .filter(|n| !n.trim().is_empty())
                .or_else(|| Some(username.clone()));
            out.author_handle = Some(format!("@{username}"));
            out.author_avatar = http_only(v.author_image.as_deref());
            out.content_html = v.caption.as_deref().map(|c| {
                caption_html(
                    c,
                    |t| format!("https://www.tiktok.com/tag/{t}"),
                    |u| format!("https://www.tiktok.com/@{u}"),
                )
            });
            out.published = time(v.created_utc);
            engagement(&mut out, v.likes.map(|n| n as f64));
            out.comments = v.comments;
            out.comments_url = Some(url);
            out.extra = Some(json!({
                "type": "tiktok_video",
                "id": v.id,
                "username": username,
                "display_name": v.author_name,
                "verified": v.author_verified.unwrap_or(false),
                "cover": http_only(v.image.as_deref()),
                "video_url": http_only(v.video_url.as_deref()),
                "duration": v.duration_seconds,
                "views": v.views,
                "likes": v.likes,
                "comments": v.comments,
                "shares": v.shares,
                "saves": v.saves,
                "sound": {"title": v.sound_title, "author": v.sound_author},
                "pinned": v.is_pinned.unwrap_or(false),
                "hashtags": v.hashtags,
            }));
            out
        })
        .collect()
}

/// Hosts whose links are the post's own media or the post itself.
fn is_reddit_media(url: &str) -> bool {
    let host = url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
        .unwrap_or_default();
    let host = host.trim_start_matches("www.");
    matches!(
        host,
        "i.redd.it" | "v.redd.it" | "preview.redd.it" | "reddit.com" | "old.reddit.com" | "redd.it"
    ) || host.ends_with(".reddit.com")
}

fn image_like(url: &str) -> bool {
    let path = url
        .split(['?', '#'])
        .next()
        .unwrap_or(url)
        .to_ascii_lowercase();
    [".jpg", ".jpeg", ".png", ".gif", ".webp"]
        .iter()
        .any(|e| path.ends_with(e))
}

fn markdown(md: &str) -> String {
    let parser = pulldown_cmark::Parser::new_ext(
        md,
        pulldown_cmark::Options::ENABLE_STRIKETHROUGH | pulldown_cmark::Options::ENABLE_TABLES,
    );
    let mut html = String::new();
    pulldown_cmark::html::push_html(&mut html, parser);
    html
}

/// Reddit posts. `min_score` drops posts below it; NSFW posts are dropped
/// (as Lemmy channels do by default).
pub fn reddit(posts: &[RedditPost], min_score: Option<i64>) -> Vec<FetchedPost> {
    posts
        .iter()
        .filter(|p| !p.id.is_empty() && !p.nsfw.unwrap_or(false))
        .filter(|p| min_score.is_none_or(|m| p.score.unwrap_or(0) >= m))
        .map(|p| {
            let id = p.id.trim_start_matches("t3_");
            let subreddit = p.subreddit.clone().unwrap_or_default();
            let permalink = p
                .permalink
                .clone()
                .map(|l| {
                    if l.starts_with("http") {
                        l
                    } else {
                        format!("https://www.reddit.com{l}")
                    }
                })
                .unwrap_or_else(|| {
                    format!("https://www.reddit.com/r/{subreddit}/comments/{id}/")
                });
            let destination = http_only(p.url.as_deref());
            let link_url = destination
                .clone()
                .filter(|u| !is_reddit_media(u) && !image_like(u));
            let mut media: Vec<Value> = p.media.iter().map(media_json).collect();
            if media.is_empty()
                && let Some(u) = destination.as_deref().filter(|u| image_like(u))
            {
                media.push(json!({"type": "photo", "url": u}));
            }
            let mut out = post(
                format!("t3_{id}"),
                link_url.clone().unwrap_or_else(|| permalink.clone()),
            );
            out.title = Some(p.title.clone());
            out.author = p.author.as_ref().map(|a| format!("u/{a}"));
            out.author_avatar = http_only(p.author_avatar.as_deref());
            out.published = time(p.created_utc);
            out.comments = p.num_comments;
            out.comments_url = Some(permalink.clone());
            engagement(&mut out, p.score.map(|s| s.max(0) as f64));
            let mut html = p.selftext.as_deref().map(markdown).unwrap_or_default();
            if let Some(link) = &link_url {
                html.push_str(&format!(
                    r#"<p><a href="{}">{}</a></p>"#,
                    escape(link),
                    escape(link)
                ));
            }
            html.push_str(&format!(
                r#"<p><a href="{}">Comments on r/{}</a></p>"#,
                escape(&permalink),
                escape(&subreddit)
            ));
            out.content_html = Some(html);
            let selftext: Option<String> = p
                .selftext
                .as_deref()
                .map(|s| s.chars().take(20_000).collect());
            out.extra = Some(json!({
                "type": "reddit_post",
                "id": id,
                "subreddit": subreddit,
                "subscribers": p.subreddit_subscribers,
                "flair": p.flair,
                "score": p.score,
                "upvote_ratio": p.upvote_ratio,
                "num_comments": p.num_comments,
                "permalink": permalink,
                "link_url": link_url,
                "domain": link_url.as_deref().and_then(|u| url::Url::parse(u).ok()).and_then(|u| u.host_str().map(|h| h.trim_start_matches("www.").to_owned())),
                "selftext": selftext,
                "media": media,
            }));
            out
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captions_link_tags_and_mentions() {
        let html = caption_html(
            "Pillars of Creation 🌌 #JWST with @esa.\nmail a@b.c <3",
            |t| format!("https://x/t/{t}"),
            |u| format!("https://x/u/{u}"),
        );
        assert!(
            html.contains(r#"<a href="https://x/t/JWST">#JWST</a>"#),
            "{html}"
        );
        assert!(
            html.contains(r#"<a href="https://x/u/esa">@esa</a>."#),
            "{html}"
        );
        // An address isn't a mention.
        assert!(html.contains("a@b.c"), "{html}");
        assert!(html.contains("<br>") && html.contains("&lt;3"), "{html}");
    }
}
