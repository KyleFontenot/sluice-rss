//! Content channels' extras: playback positions (podcasts and any entry
//! with audio or video) and podcast chapters.
//!
//! - `GET /playback?limit=&include_finished=`: recent places, newest first.
//! - `PUT /entries/{id}/playback` `{position, duration?, finished?}`.
//! - `DELETE /entries/{id}/playback`.
//! - `GET /entries/{id}/chapters`: the episode's Podcasting 2.0 chapters,
//!   fetched from its `extra.chapters_url` (cached for an hour).

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use sluice_channels::podcast::Chapter;

use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::native::NativeUser;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/playback", get(recent))
        .route(
            "/entries/{id}/playback",
            put(set_playback).delete(clear_playback),
        )
        .route("/entries/{id}/chapters", get(chapters))
}

#[derive(Deserialize)]
struct RecentQuery {
    #[serde(default)]
    limit: Option<i64>,
    #[serde(default)]
    include_finished: Option<bool>,
}

async fn recent(
    State(state): State<AppState>,
    user: NativeUser,
    Query(q): Query<RecentQuery>,
) -> ApiResult<Json<Value>> {
    let rows = state
        .store
        .recent_playback(
            user.id(),
            q.limit.unwrap_or(20),
            q.include_finished.unwrap_or(false),
        )
        .await?;
    Ok(Json(json!({ "playback": rows })))
}

#[derive(Deserialize)]
struct PlaybackBody {
    position: f64,
    #[serde(default)]
    duration: Option<f64>,
    #[serde(default)]
    finished: Option<bool>,
}

async fn set_playback(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
    Json(body): Json<PlaybackBody>,
) -> ApiResult<Json<Value>> {
    if !body.position.is_finite() || body.position < 0.0 || body.position > 1e7 {
        return Err(ApiError::bad_request(
            "position must be seconds from the start",
        ));
    }
    // Within the last few seconds counts as listened to the end.
    let finished = body.finished.unwrap_or_else(|| {
        body.duration
            .is_some_and(|d| d.is_finite() && d > 0.0 && d - body.position < 5.0)
    });
    let row = state
        .store
        .set_playback(user.id(), id, body.position, body.duration, finished)
        .await?
        .ok_or_else(ApiError::not_found)?;
    Ok(Json(json!(row)))
}

async fn clear_playback(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    state.store.clear_playback(user.id(), id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Chapters files by address, kept an hour.
type ChapterCache = Mutex<HashMap<String, (Instant, Vec<Chapter>)>>;
static CHAPTERS: std::sync::LazyLock<ChapterCache> = std::sync::LazyLock::new(Default::default);
const CHAPTERS_TTL: Duration = Duration::from_secs(3600);

async fn chapters(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<Value>> {
    let entry = state.store.entry(user.id(), id).await?;
    let extras = state.store.extras_of(&[entry.id]).await?;
    let url = extras
        .get(&entry.id)
        .and_then(|data| serde_json::from_str::<Value>(data).ok())
        .and_then(|v| v.get("chapters_url")?.as_str().map(str::to_owned))
        .filter(|u| u.starts_with("https://") || u.starts_with("http://"));
    let Some(url) = url else {
        return Ok(Json(json!({ "chapters": [] })));
    };
    let cached = {
        let cache = CHAPTERS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache
            .get(&url)
            .filter(|(at, _)| at.elapsed() < CHAPTERS_TTL)
            .map(|(_, c)| c.clone())
    };
    let list = match cached {
        Some(c) => c,
        None => {
            let http = sluice_channels::default_client();
            let fetched = tokio::time::timeout(
                Duration::from_secs(10),
                sluice_channels::podcast::fetch_chapters(&http, &url),
            )
            .await
            .map_err(|_| ApiError::new(StatusCode::GATEWAY_TIMEOUT, "the chapters took too long"))?
            .map_err(|e| ApiError::new(StatusCode::BAD_GATEWAY, e.to_string()))?;
            let mut cache = CHAPTERS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if cache.len() > 500 {
                cache.clear();
            }
            cache.insert(url.clone(), (Instant::now(), fetched.clone()));
            fetched
        }
    };
    Ok(Json(json!({ "chapters": list, "source": url })))
}
