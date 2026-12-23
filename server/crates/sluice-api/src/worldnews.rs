//! World news: the outlet catalogue (`GET /worldnews/outlets`) and the
//! `story` object of story entries.

use std::collections::HashMap;

use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;
use sluice_channels::worldnews::{self, WorldnewsConfig};
use sluice_core::time;
use sluice_store::Entry;

use crate::AppState;
use crate::error::ApiResult;
use crate::native::NativeUser;

/// A story counts as developing while it was updated within this long.
const DEVELOPING_HOURS: i64 = 12;

pub fn router() -> Router<AppState> {
    Router::new().route("/worldnews/outlets", get(outlets))
}

#[derive(Serialize)]
struct OutletsJson {
    outlets: &'static [worldnews::Outlet],
    regions: [&'static str; 3],
    defaults: WorldnewsConfig,
}

/// The outlets a world news channel can read, and the default settings.
async fn outlets(_user: NativeUser) -> Json<OutletsJson> {
    Json(OutletsJson {
        outlets: worldnews::catalogue(),
        regions: worldnews::REGIONS,
        defaults: WorldnewsConfig::default(),
    })
}

/// One outlet's article in a story.
#[derive(Serialize, Clone)]
pub(crate) struct StoryOutletJson {
    /// The outlet's name.
    name: String,
    /// Catalogue id (`custom-N` for a custom feed).
    outlet_id: String,
    /// The outlet's article.
    url: String,
    /// Its headline.
    title: String,
    published_at: String,
    /// The feed region it came from.
    region: String,
    /// The same article stored as an entry of another channel (open it in
    /// the reader); null when there is none.
    entry_id: Option<i64>,
}

#[derive(Serialize, Clone)]
pub(crate) struct StoryJson {
    id: i64,
    /// Every article, oldest first.
    outlets: Vec<StoryOutletJson>,
    /// Distinct outlets.
    outlets_count: i64,
    /// Updated because more outlets reported, within the last 12 hours.
    developing: bool,
    /// Times more outlets reported after the entry was created.
    update_count: i64,
    /// The first and the newest article.
    first_seen_at: String,
    updated_at: String,
    regions: Vec<String>,
    importance: f64,
    /// `content` is an AI synthesis of every outlet's coverage.
    summarized: bool,
}

/// The `story` of each story entry among `entries`, by entry id.
pub(crate) async fn stories_json(
    state: &AppState,
    entries: &[Entry],
) -> ApiResult<HashMap<i64, StoryJson>> {
    let ids: Vec<i64> = entries
        .iter()
        .filter(|e| e.guid.starts_with("story:"))
        .map(|e| e.id)
        .collect();
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let stories = state.store.stories_by_entry(&ids).await?;
    let mut configs: HashMap<i64, WorldnewsConfig> = HashMap::new();
    let mut out = HashMap::new();
    let now = time::now();
    for (entry_id, (story, members)) in stories {
        let config = match configs.get(&story.channel_id) {
            Some(c) => c.clone(),
            None => {
                let c = state
                    .store
                    .channel(story.user_id, story.channel_id)
                    .await
                    .ok()
                    .and_then(|ch| ch.config)
                    .and_then(|json| serde_json::from_str::<WorldnewsConfig>(&json).ok())
                    .unwrap_or_default();
                configs.insert(story.channel_id, c.clone());
                c
            }
        };
        let canonical: Vec<Option<String>> = members
            .iter()
            .map(|m| sluice_sources::dedup::canonical_url(&m.url))
            .collect();
        let keys: Vec<&str> = canonical.iter().flatten().map(String::as_str).collect();
        let stored = state
            .store
            .entries_by_canonical_url(story.user_id, story.channel_id, &keys)
            .await?;
        let outlets = members
            .iter()
            .zip(&canonical)
            .map(|(m, c)| StoryOutletJson {
                name: sluice_sources::worldnews::outlet_name(&config, &m.outlet),
                outlet_id: m.outlet.clone(),
                url: m.url.clone(),
                title: m.title.clone(),
                published_at: m.published_at.clone(),
                region: m.region.clone(),
                entry_id: c.as_ref().and_then(|c| stored.get(c).copied()),
            })
            .collect();
        let developing = story.update_count > 0
            && time::parse(&story.updated_at)
                .is_some_and(|t| now - t < chrono::Duration::hours(DEVELOPING_HOURS));
        out.insert(
            entry_id,
            StoryJson {
                id: story.id,
                outlets,
                outlets_count: story.outlets_count,
                developing,
                update_count: story.update_count,
                regions: story.regions(),
                first_seen_at: story.first_seen_at,
                updated_at: story.updated_at,
                importance: story.importance,
                summarized: story.ai_summary.is_some() && config.summarize,
            },
        );
    }
    Ok(out)
}
