//! Diaries and reviews: Letterboxd members, and Goodreads (gone).
//!
//! **Letterboxd**: `https://letterboxd.com/{username}/rss/` (public, no
//! account), the member's diary entries, reviews and lists. Diary entries
//! and reviews carry `letterboxd:filmTitle`, `filmYear`, `memberRating`
//! (0.5–5), `memberLike`, `rewatch`, `watchedDate` and `tmdb:movieId`; the
//! description is the poster and the review (or "Watched on …"). Posts
//! carry `extra = {"type": "review", "service": "letterboxd", "work",
//! "year", "rating", "liked", "rewatch", "watched", "poster", "has_review",
//! "tmdb_id"}`; lists `{"type": "review", "service": "letterboxd", "list": true}`.
//!
//! **Goodreads** removed its RSS feeds: `goodreads.com/review/list_rss/{id}`
//! and `/user/updates_rss/{id}` answer 404 for every account (checked
//! 2026-12-22, with and without a browser's User-Agent), and its API closed
//! to new keys in 2020. Goodreads addresses are recognised so the add box
//! can say so ([`GOODREADS_UNSUPPORTED`]); they never resolve.

use serde::{Deserialize, Serialize};
use serde_json::json;
use url::Url;

use crate::http::{self, ACCEPT_FEED, Got};
use crate::{
    ChannelConfig, ChannelError, ChannelSpec, FetchOutcome, FetchState, FetchedPost, feed, xmlbits,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LetterboxdConfig {
    pub username: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoodreadsConfig {
    /// The numeric user id in `goodreads.com/user/show/{id}-name`.
    pub user_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shelf: Option<String>,
}

pub const GOODREADS_UNSUPPORTED: &str = "Goodreads removed its RSS feeds (shelf and update feeds answer “page not found” as of December 2026) and closed its API, so Sluice can’t follow Goodreads shelves. If you keep your reading on StoryGraph or BookWyrm, their profile feeds work as ordinary feeds";

pub(crate) fn letterboxd_feed(username: &str) -> String {
    format!(
        "https://letterboxd.com/{}/rss/",
        username.trim().to_lowercase()
    )
}

pub fn is_letterboxd_name(s: &str) -> bool {
    (2..=40).contains(&s.len()) && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

pub(crate) async fn resolve_letterboxd(
    http: &reqwest::Client,
    c: &LetterboxdConfig,
) -> Result<ChannelSpec, ChannelError> {
    {
        if !is_letterboxd_name(&c.username) {
            return Err(ChannelError::InvalidConfig(format!(
                "{:?} is not a Letterboxd username",
                c.username
            )));
        }
        let url = letterboxd_feed(&c.username);
        let body = http::get_body(http, &url, ACCEPT_FEED)
            .await
            .map_err(|e| match e {
                ChannelError::Status { status: 404, .. } => {
                    ChannelError::NotFound(format!("no Letterboxd member {}", c.username))
                }
                e => e,
            })?;
        let (title, _) = parse_letterboxd(&body.bytes, &body.url)?;
        Ok(ChannelSpec {
            fetch_url: Some(url),
            title: title
                .map(|t| t.trim_start_matches("Letterboxd - ").to_owned())
                .map(|n| format!("{n} on Letterboxd")),
            site_url: Some(format!(
                "https://letterboxd.com/{}/",
                c.username.to_lowercase()
            )),
            icon_url: Some("https://s.ltrbxd.com/static/img/icons/touch-icon-192x192.png".into()),
            config: ChannelConfig::Letterboxd(LetterboxdConfig {
                username: c.username.to_lowercase(),
            }),
        })
    }
}

/// "★★★½" for 3.5.
pub fn stars(rating: f64) -> String {
    let full = rating.floor() as usize;
    let half = rating - rating.floor() >= 0.5;
    format!("{}{}", "★".repeat(full.min(5)), if half { "½" } else { "" })
}

/// Parses a Letterboxd member feed: the feed's title and the posts.
pub fn parse_letterboxd(
    bytes: &[u8],
    base: &Url,
) -> Result<(Option<String>, Vec<FetchedPost>), ChannelError> {
    let parsed = feed::parse(bytes, base, feed::Flavor::Plain)?;
    let xml = String::from_utf8_lossy(bytes);
    let raw = xmlbits::items(&xml);
    let posts = parsed
        .posts
        .into_iter()
        .enumerate()
        .map(|(i, mut post)| {
            let item = raw.get(i).copied().unwrap_or("");
            let film = xmlbits::text(item, "letterboxd:filmTitle");
            let description = xmlbits::text(item, "description").unwrap_or_default();
            let poster = first_img(&description);
            // The description without the poster paragraph.
            let body = match &poster {
                Some(p) => description
                    .replacen(&format!("<p><img src=\"{p}\"/></p>"), "", 1)
                    .trim()
                    .to_owned(),
                None => description.trim().to_owned(),
            };
            let Some(film) = film else {
                // A list.
                post.content_html = Some(body);
                post.image = poster.clone();
                post.extra = Some(json!({
                    "type": "review", "service": "letterboxd", "list": true, "poster": poster,
                }));
                return post;
            };
            let year =
                xmlbits::text(item, "letterboxd:filmYear").and_then(|y| y.parse::<i64>().ok());
            let rating =
                xmlbits::text(item, "letterboxd:memberRating").and_then(|r| r.parse::<f64>().ok());
            let yes = |name: &str| xmlbits::text(item, name).map(|v| v.eq_ignore_ascii_case("yes"));
            let liked = yes("letterboxd:memberLike");
            let rewatch = yes("letterboxd:rewatch");
            let watched = xmlbits::text(item, "letterboxd:watchedDate");
            let has_review = post.guid.starts_with("letterboxd-review-")
                && !crate::http::html_to_text(&body).starts_with("Watched on ");
            let mut html = String::new();
            if let Some(r) = rating {
                html.push_str(&format!(
                    "<p><b>{}</b>{}</p>",
                    stars(r),
                    if liked == Some(true) { " ♥" } else { "" }
                ));
            }
            html.push_str(&body);
            post.content_html = Some(html);
            post.title = Some(match year {
                Some(y) => format!("{film} ({y})"),
                None => film.clone(),
            });
            post.image = poster.clone();
            post.extra = Some(json!({
                "type": "review",
                "service": "letterboxd",
                "work": film,
                "year": year,
                "rating": rating,
                "liked": liked,
                "rewatch": rewatch,
                "watched": watched,
                "poster": poster,
                "has_review": has_review,
                "tmdb_id": xmlbits::text(item, "tmdb:movieId"),
            }));
            post
        })
        .collect();
    Ok((parsed.title, posts))
}

fn first_img(html: &str) -> Option<String> {
    let at = html.find("<img src=\"")? + "<img src=\"".len();
    let end = html[at..].find('"')? + at;
    Some(xmlbits::decode(&html[at..end])).filter(|s| s.starts_with("http"))
}

pub(crate) async fn fetch_letterboxd(
    http: &reqwest::Client,
    c: &LetterboxdConfig,
    state: &FetchState,
) -> Result<FetchOutcome, ChannelError> {
    let url = letterboxd_feed(&c.username);
    let body = match http::get(http, &url, ACCEPT_FEED, Some(state)).await? {
        Got::NotModified => return Ok(FetchOutcome::not_modified(state)),
        Got::Body(b) => b,
    };
    let (_, posts) = parse_letterboxd(&body.bytes, &body.url)?;
    Ok(FetchOutcome::posts(posts, body.state(state)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn star_strings() {
        assert_eq!(stars(3.5), "★★★½");
        assert_eq!(stars(5.0), "★★★★★");
        assert_eq!(stars(0.5), "½");
        assert!(is_letterboxd_name("dave"));
        assert!(!is_letterboxd_name("film/dune"));
    }
}
