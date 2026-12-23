//! Hacker News lists, through the Algolia search API (no account needed).
//!
//! | list    | without `min_score`                  | with `min_score` N                                    |
//! |---------|--------------------------------------|-------------------------------------------------------|
//! | front   | `search?tags=front_page`             | `search?tags=story`, created in the last 48 h, points ≥ N |
//! | newest  | `search_by_date?tags=story`          | `search_by_date?tags=story`, last 24 h, points ≥ N     |
//! | best    | `search?tags=story`, last 72 h       | same, points ≥ N                                      |
//! | show    | `search_by_date?tags=show_hn`, last 72 h | same, points ≥ N                                  |
//! | ask     | `search_by_date?tags=ask_hn`, last 72 h  | same, points ≥ N                                  |
//!
//! Every poll returns every story in its window with current points, so a
//! story is emitted on the first poll after it crosses the threshold and its
//! score is refreshed after that ("front page with N points" is approximated
//! by "any story that reached N points within 48 h", like hnrss.org's
//! `points=` feeds; the `front_page` tag only covers the current page).
//! "best" has no Algolia equivalent; it is the highest-scoring stories of
//! the last three days.

use serde::Deserialize;

use crate::http::{self, escape_html};
use crate::recognize::hn_title;
use crate::{
    ChannelConfig, ChannelError, ChannelSpec, FetchOutcome, FetchState, FetchedPost,
    HackernewsConfig, HnList,
};

const ALGOLIA: &str = "https://hn.algolia.com/api/v1";

#[derive(Deserialize)]
struct SearchResponse {
    hits: Vec<Hit>,
}

#[derive(Deserialize)]
struct Hit {
    #[serde(rename = "objectID")]
    id: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    author: Option<String>,
    #[serde(default)]
    points: Option<i64>,
    #[serde(default)]
    num_comments: Option<i64>,
    #[serde(default)]
    story_text: Option<String>,
    #[serde(default)]
    created_at_i: Option<i64>,
}

/// Parses Algolia search hits; `min_score` drops stories with fewer points.
pub fn parse_hits(json: &[u8], min_score: Option<i64>) -> Result<Vec<FetchedPost>, ChannelError> {
    let response: SearchResponse =
        serde_json::from_slice(json).map_err(|e| ChannelError::Parse(e.to_string()))?;
    Ok(response
        .hits
        .into_iter()
        .filter_map(|h| {
            let title = h.title.filter(|t| !t.trim().is_empty())?;
            let points = h.points.unwrap_or(0);
            if min_score.is_some_and(|m| points < m) {
                return None;
            }
            let item = format!("https://news.ycombinator.com/item?id={}", h.id);
            let url = h
                .url
                .filter(|u| !u.trim().is_empty())
                .unwrap_or_else(|| item.clone());
            let mut post = FetchedPost::new(format!("hn:{}", h.id), url);
            post.title = Some(title);
            post.author = h.author;
            post.published = h
                .created_at_i
                .and_then(|t| chrono::DateTime::from_timestamp(t, 0));
            post.comments_url = Some(item.clone());
            post.comments = h.num_comments.and_then(|n| u64::try_from(n).ok());
            let mut html = h.story_text.unwrap_or_default();
            html.push_str(&format!(
                r#"<p><a href="{}">{} points, {} comments</a></p>"#,
                escape_html(&item),
                points,
                h.num_comments.unwrap_or(0)
            ));
            post.content_html = Some(html);
            Some(post.with_engagement(points as f64))
        })
        .collect())
}

/// The Algolia URL for a list, relative to `now` (unix seconds).
pub(crate) fn search_url(c: &HackernewsConfig, now: i64) -> String {
    let (endpoint, tags, window_hours) = match (c.list, c.min_score.is_some()) {
        (HnList::Front, false) => ("search", "front_page", None),
        (HnList::Front, true) => ("search", "story", Some(48)),
        (HnList::Newest, false) => ("search_by_date", "story", None),
        (HnList::Newest, true) => ("search_by_date", "story", Some(24)),
        (HnList::Best, _) => ("search", "story", Some(72)),
        (HnList::Show, _) => ("search_by_date", "show_hn", Some(72)),
        (HnList::Ask, _) => ("search_by_date", "ask_hn", Some(72)),
    };
    let mut filters = Vec::new();
    if let Some(h) = window_hours {
        filters.push(format!("created_at_i>{}", now - h * 3600));
    }
    if let Some(m) = c.min_score {
        filters.push(format!("points>={m}"));
    }
    let mut url = format!("{ALGOLIA}/{endpoint}?tags={tags}&hitsPerPage=100");
    if !filters.is_empty() {
        url.push_str("&numericFilters=");
        url.push_str(&http::enc(&filters.join(",")));
    }
    url
}

fn site_url(list: HnList) -> &'static str {
    match list {
        HnList::Front => "https://news.ycombinator.com/",
        HnList::Newest => "https://news.ycombinator.com/newest",
        HnList::Best => "https://news.ycombinator.com/best",
        HnList::Show => "https://news.ycombinator.com/show",
        HnList::Ask => "https://news.ycombinator.com/ask",
    }
}

pub(crate) fn resolve(c: &HackernewsConfig) -> ChannelSpec {
    ChannelSpec {
        fetch_url: Some(search_url(c, chrono::Utc::now().timestamp())),
        title: Some(hn_title(c)),
        site_url: Some(site_url(c.list).to_owned()),
        icon_url: Some("https://news.ycombinator.com/favicon.ico".into()),
        config: ChannelConfig::Hackernews(c.clone()),
    }
}

pub(crate) async fn fetch(
    http: &reqwest::Client,
    c: &HackernewsConfig,
) -> Result<FetchOutcome, ChannelError> {
    let url = search_url(c, chrono::Utc::now().timestamp());
    let body = http::get_body(http, &url, http::ACCEPT_JSON).await?;
    let mut posts = parse_hits(&body.bytes, c.min_score)?;
    if c.list == HnList::Best {
        posts.sort_by(|a, b| {
            b.engagement
                .partial_cmp(&a.engagement)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
    }
    Ok(FetchOutcome::posts(posts, FetchState::default()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        let front = HackernewsConfig {
            list: HnList::Front,
            min_score: None,
        };
        assert_eq!(
            search_url(&front, 1_000_000),
            "https://hn.algolia.com/api/v1/search?tags=front_page&hitsPerPage=100"
        );
        let front100 = HackernewsConfig {
            list: HnList::Front,
            min_score: Some(100),
        };
        assert_eq!(
            search_url(&front100, 1_000_000),
            "https://hn.algolia.com/api/v1/search?tags=story&hitsPerPage=100&numericFilters=created_at_i%3E827200%2Cpoints%3E%3D100"
        );
        let show = HackernewsConfig {
            list: HnList::Show,
            min_score: None,
        };
        assert!(search_url(&show, 1_000_000).contains("search_by_date?tags=show_hn"));
    }
}
