//! Hacker News source: top stories in a time window (Algolia search API)
//! and their discussions (Algolia items, in the order the Firebase API ranks
//! them). Neither needs an account.

use std::collections::HashMap;

use serde::Deserialize;
use sluice_sources::fetch::Fetched;
use sluice_sources::parse::plain_text;
use sluice_sources::{FetchError, Fetcher, extract};

const ALGOLIA: &str = "https://hn.algolia.com/api/v1";
const FIREBASE: &str = "https://hacker-news.firebaseio.com/v0";
/// Characters of discussion text sent to the model per story.
const DISCUSSION_CHARS: usize = 5000;
/// Characters of article text sent to the model per story.
const ARTICLE_CHARS: usize = 6000;

#[derive(Debug, Clone, PartialEq)]
pub struct Story {
    pub id: String,
    pub title: String,
    /// The linked article; `None` for Ask HN and other text posts.
    pub url: Option<String>,
    pub points: i64,
    pub num_comments: i64,
    /// Text of a text post, as plain text.
    pub text: Option<String>,
}

impl Story {
    pub fn hn_url(&self) -> String {
        format!("https://news.ycombinator.com/item?id={}", self.id)
    }
}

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
    points: Option<i64>,
    #[serde(default)]
    num_comments: Option<i64>,
    #[serde(default)]
    story_text: Option<String>,
}

#[derive(Deserialize)]
struct Item {
    id: serde_json::Value,
    #[serde(default)]
    author: Option<String>,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    children: Vec<Item>,
}

#[derive(Deserialize)]
struct FirebaseItem {
    #[serde(default)]
    kids: Vec<i64>,
}

async fn get_json<T: for<'de> Deserialize<'de>>(
    fetcher: &Fetcher,
    url: &str,
) -> Result<T, FetchError> {
    match fetcher.get(url, None, None).await? {
        Fetched::Body(r) => {
            serde_json::from_slice(&r.body).map_err(|e| FetchError::Network(e.to_string()))
        }
        Fetched::NotModified => Err(FetchError::Status(304)),
    }
}

/// Stories posted in the last `window_hours` with at least `min_points`,
/// highest score first.
pub async fn top_stories(
    fetcher: &Fetcher,
    window_hours: i64,
    min_points: i64,
    limit: usize,
) -> Result<Vec<Story>, FetchError> {
    let since = chrono::Utc::now().timestamp() - window_hours * 3600;
    let url = format!(
        "{ALGOLIA}/search?tags=story&hitsPerPage=100&numericFilters=created_at_i%3E{since},points%3E{}",
        (min_points - 1).max(0)
    );
    let response: SearchResponse = get_json(fetcher, &url).await?;
    let mut stories: Vec<Story> = response
        .hits
        .into_iter()
        .filter_map(|h| {
            Some(Story {
                id: h.id,
                title: h.title.filter(|t| !t.trim().is_empty())?,
                url: h.url.filter(|u| !u.trim().is_empty()),
                points: h.points.unwrap_or(0),
                num_comments: h.num_comments.unwrap_or(0),
                text: h
                    .story_text
                    .map(|t| plain_text(&t))
                    .filter(|t| !t.trim().is_empty()),
            })
        })
        .collect();
    stories.sort_by_key(|s| std::cmp::Reverse(s.points));
    stories.truncate(limit);
    Ok(stories)
}

fn id_string(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// The top of a story's discussion as plain text: the highest-ranked
/// top-level comments, each with its first reply.
pub async fn discussion(fetcher: &Fetcher, story_id: &str) -> Result<String, FetchError> {
    let tree: Item = get_json(fetcher, &format!("{ALGOLIA}/items/{story_id}")).await?;
    // Ranking comes from Firebase; without it, keep Algolia's order.
    let ranked: Vec<String> =
        get_json::<FirebaseItem>(fetcher, &format!("{FIREBASE}/item/{story_id}.json"))
            .await
            .map(|f| f.kids.iter().map(i64::to_string).collect())
            .unwrap_or_default();
    let mut by_id: HashMap<String, &Item> = tree
        .children
        .iter()
        .map(|c| (id_string(&c.id), c))
        .collect();
    let mut ordered: Vec<&Item> = ranked.iter().filter_map(|id| by_id.remove(id)).collect();
    ordered.extend(
        tree.children
            .iter()
            .filter(|c| by_id.contains_key(&id_string(&c.id))),
    );

    let mut out = String::new();
    for comment in ordered {
        let Some(text) = comment.text.as_deref().map(plain_text) else {
            continue;
        };
        if text.trim().is_empty() {
            continue;
        }
        let line: String = text.chars().take(600).collect();
        out.push_str(&format!(
            "- {}: {}\n",
            comment.author.as_deref().unwrap_or("someone"),
            line.trim()
        ));
        if let Some(reply) = comment
            .children
            .iter()
            .find_map(|r| r.text.as_deref().map(plain_text))
        {
            let reply: String = reply.chars().take(300).collect();
            out.push_str(&format!("  - reply: {}\n", reply.trim()));
        }
        if out.len() > DISCUSSION_CHARS {
            break;
        }
    }
    Ok(out)
}

/// The linked article as plain text, when it can be fetched and read.
pub async fn article(fetcher: &Fetcher, url: &str) -> Option<String> {
    let page_url = url::Url::parse(url).ok()?;
    let Ok(Fetched::Body(r)) = fetcher.get(page_url.as_str(), None, None).await else {
        return None;
    };
    if !r.looks_like_html() {
        return None;
    }
    let html = String::from_utf8_lossy(&r.body);
    let content = extract::extract_article(&html, &r.url, None)?;
    let text: String = plain_text(&content).chars().take(ARTICLE_CHARS).collect();
    (!text.trim().is_empty()).then_some(text)
}
