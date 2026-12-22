//! A Feed's composed timeline (`GET /feeds/{id}/stream`) and the "what
//! would this Feed look like" preview behind its settings sliders
//! (`POST /feeds/{id}/preview`). Both run `sluice_compose::compose` over the
//! Feed's channels.
//!
//! # Scores
//!
//! The composer ranks a busy channel's posts by score to decide which to
//! keep when it trims the channel to its share. A post's score is
//!
//! ```text
//! score = entries.score + ENGAGEMENT_WEIGHT × ln(1 + engagement)
//! ```
//!
//! `entries.score` is the rules' boosts and demotions (±10 each);
//! `engagement` is the source's raw number (Reddit score, HN points,
//! likes...; none for feeds). With a weight of 3 the engagement term spans
//! 0 (no engagement) to ~21 (1 000) and ~28 (10 000), so within a channel
//! engagement differences dominate, while one boost still lifts a post about
//! as much as 28× the engagement would. Scores are only ever compared
//! within one channel.

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine as _;
use serde::Deserialize;
use sluice_compose::{
    ChannelInput, MemorySource, Order, Post, PostSource, Settings, State as ComposeState,
};
use sluice_store::{
    Direction, Entry, EntryFilter, EntryOrder, EntryStatus, Feed, Membership, Store, StreamFilter,
    StreamPost,
};

use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::native::{NativeUser, entries_json};

/// How much the engagement term weighs against rule boosts (see the module docs).
pub const ENGAGEMENT_WEIGHT: f64 = 3.0;
/// Cursor format version (the first byte).
const CURSOR_VERSION: u8 = 1;
const DEFAULT_LIMIT: usize = 50;
const MAX_LIMIT: usize = 200;
/// Entries listed by a Feed preview.
const PREVIEW_ENTRIES: usize = 30;
const DAY: i64 = 86_400;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/feeds/{id}/stream", get(stream))
        .route("/feeds/{id}/preview", post(preview))
}

/// The composer's score for a stored post.
pub fn post_score(p: &StreamPost) -> f64 {
    let engagement = p
        .engagement
        .filter(|e| e.is_finite() && *e > 0.0)
        .unwrap_or(0.0);
    p.score as f64 + ENGAGEMENT_WEIGHT * engagement.ln_1p()
}

fn to_post(p: &StreamPost) -> Post {
    Post {
        id: p.id,
        published: p.published,
        score: post_score(p),
    }
}

fn parse_order(order: &str) -> Order {
    match order {
        "chronological" => Order::Chronological,
        "strictly_diverse" => Order::StrictlyDiverse,
        _ => Order::Diverse,
    }
}

/// Everything about a Feed that decides its composition.
struct Composition {
    settings: Settings,
    channels: Vec<ChannelInput>,
    filters: HashMap<i64, StreamFilter>,
}

impl Composition {
    async fn load(state: &AppState, user_id: i64, feed: &Feed) -> ApiResult<Self> {
        let memberships = state.store.feed_memberships(user_id, feed.id).await?;
        let channels: HashMap<i64, Option<String>> = state
            .store
            .channels_in_feed(user_id, feed.id)
            .await?
            .into_iter()
            .map(|c| (c.id, c.ai_triage))
            .collect();
        let ai = state.store.ai_settings(user_id).await?;
        let filters = memberships
            .iter()
            .map(|m: &Membership| {
                // Membership, then channel, then the user's setting.
                let mode = m
                    .ai_triage
                    .clone()
                    .or_else(|| channels.get(&m.channel_id).cloned().flatten())
                    .unwrap_or_else(|| ai.triage_mode.clone());
                let filter = StreamFilter {
                    hide_confidence: (mode == "hide").then_some(ai.hide_confidence),
                };
                (m.channel_id, filter)
            })
            .collect();
        Ok(Self {
            settings: Settings {
                use_proportions: feed.use_proportions,
                order: parse_order(&feed.order),
                allow_quantity_overflow: feed.allow_quantity_overflow,
            },
            channels: memberships
                .iter()
                .map(|m| ChannelInput {
                    id: m.channel_id,
                    weight: m.weight,
                })
                .collect(),
            filters,
        })
    }

    /// FNV-1a over the settings, the channels with their weights and the
    /// hiding each applies: a cursor is only valid while this stays the same.
    fn fingerprint(&self) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        let mut eat = |bytes: &[u8]| {
            for b in bytes {
                h ^= u64::from(*b);
                h = h.wrapping_mul(0x0100_0000_01b3);
            }
        };
        let s = &self.settings;
        eat(&[
            u8::from(s.use_proportions),
            s.order as u8,
            u8::from(s.allow_quantity_overflow),
        ]);
        let mut channels = self.channels.clone();
        channels.sort_by_key(|c| c.id);
        for c in &channels {
            eat(&c.id.to_le_bytes());
            eat(&c.weight.to_bits().to_le_bytes());
            let hide = self
                .filters
                .get(&c.id)
                .and_then(|f| f.hide_confidence)
                .map_or(u64::MAX, f64::to_bits);
            eat(&hide.to_le_bytes());
        }
        h
    }
}

fn encode_cursor(fingerprint: u64, state: &ComposeState) -> String {
    let mut bytes = vec![CURSOR_VERSION];
    bytes.extend_from_slice(&fingerprint.to_be_bytes());
    bytes.extend(serde_json::to_vec(state).unwrap_or_default());
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn decode_cursor(cursor: &str) -> Option<(u64, ComposeState)> {
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(cursor.trim())
        .ok()?;
    if bytes.len() < 9 || bytes[0] != CURSOR_VERSION {
        return None;
    }
    let fingerprint = u64::from_be_bytes(bytes[1..9].try_into().ok()?);
    let state = serde_json::from_slice(&bytes[9..]).ok()?;
    Some((fingerprint, state))
}

/// Reads posts from SQLite for the composer, which runs on a blocking
/// thread: each request is one short indexed query run with
/// `Handle::block_on`, so no connection is held across the composition.
struct DbSource {
    store: Store,
    handle: tokio::runtime::Handle,
    filters: HashMap<i64, StreamFilter>,
    error: Option<String>,
}

impl PostSource for DbSource {
    fn posts(&mut self, channel: i64, before: Option<(i64, i64)>, limit: usize) -> Vec<Post> {
        if self.error.is_some() {
            return Vec::new();
        }
        let filter = self.filters.get(&channel).copied().unwrap_or_default();
        match self
            .handle
            .block_on(self.store.channel_posts(channel, before, limit, filter))
        {
            Ok(posts) => posts.iter().map(to_post).collect(),
            Err(e) => {
                self.error = Some(e.to_string());
                Vec::new()
            }
        }
    }
}

/// The user's entries with these ids, in this order (missing ones skipped).
async fn entries_in_order(store: &Store, user_id: i64, ids: &[i64]) -> ApiResult<Vec<Entry>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let filter = EntryFilter {
        ids: Some(ids.to_vec()),
        statuses: vec![EntryStatus::Unread, EntryStatus::Read],
        order: EntryOrder::Id,
        direction: Direction::Asc,
        ..EntryFilter::default()
    };
    let (_, found) = store.entries(user_id, &filter).await?;
    let mut by_id: HashMap<i64, Entry> = found.into_iter().map(|e| (e.id, e)).collect();
    Ok(ids.iter().filter_map(|id| by_id.remove(id)).collect())
}

#[derive(Deserialize)]
struct StreamQuery {
    cursor: Option<String>,
    limit: Option<usize>,
}

/// One page of a Feed's composed timeline.
async fn stream(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
    Query(q): Query<StreamQuery>,
) -> ApiResult<Response> {
    let uid = user.id();
    let feed = state.store.feed(uid, id).await?;
    let composition = Composition::load(&state, uid, &feed).await?;
    let fingerprint = composition.fingerprint();
    let resume = match q.cursor.as_deref().filter(|c| !c.is_empty()) {
        None => None,
        Some(cursor) => {
            let (fp, saved) =
                decode_cursor(cursor).ok_or_else(|| ApiError::bad_request("invalid cursor"))?;
            if fp != fingerprint {
                return Ok((
                    StatusCode::CONFLICT,
                    Json(serde_json::json!({ "error": "feed changed", "reset": true })),
                )
                    .into_response());
            }
            Some(saved)
        }
    };
    let limit = q.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    if composition.channels.is_empty() {
        return Ok(Json(serde_json::json!({
            "entries": [], "skipped": 0, "cursor": null, "done": true
        }))
        .into_response());
    }
    let mut source = DbSource {
        store: state.store.clone(),
        handle: tokio::runtime::Handle::current(),
        filters: composition.filters.clone(),
        error: None,
    };
    let (channels, settings) = (composition.channels, composition.settings);
    let (page, source) = tokio::task::spawn_blocking(move || {
        let page = sluice_compose::compose(&channels, &settings, &mut source, resume, limit);
        (page, source)
    })
    .await
    .map_err(ApiError::internal)?;
    if let Some(error) = source.error {
        return Err(ApiError::internal(error));
    }
    let ids: Vec<i64> = page.items.iter().map(|i| i.post_id).collect();
    let entries = entries_in_order(&state.store, uid, &ids).await?;
    let list = entries_json(&state, &entries).await?;
    let cursor = (!page.done).then(|| encode_cursor(fingerprint, &page.state));
    Ok(Json(serde_json::json!({
        "entries": list,
        "skipped": page.skipped.len(),
        "cursor": cursor,
        "done": page.done,
    }))
    .into_response())
}

#[derive(Deserialize, Default)]
struct PreviewBody {
    use_proportions: Option<bool>,
    order: Option<String>,
    allow_quantity_overflow: Option<bool>,
    /// Hypothetical weights by channel id (JSON object keys are strings).
    #[serde(default)]
    weights: HashMap<String, f64>,
}

/// Composes the last 7 days with hypothetical settings, for the sliders.
async fn preview(
    State(state): State<AppState>,
    user: NativeUser,
    Path(id): Path<i64>,
    body: Option<Json<PreviewBody>>,
) -> ApiResult<Json<serde_json::Value>> {
    let body = body.map(|Json(b)| b).unwrap_or_default();
    let uid = user.id();
    let feed = state.store.feed(uid, id).await?;
    let mut composition = Composition::load(&state, uid, &feed).await?;
    if let Some(order) = &body.order {
        if !sluice_store::FEED_ORDERS.contains(&order.as_str()) {
            return Err(ApiError::bad_request(
                "order must be chronological, diverse or strictly_diverse",
            ));
        }
        composition.settings.order = parse_order(order);
    }
    if let Some(v) = body.use_proportions {
        composition.settings.use_proportions = v;
    }
    if let Some(v) = body.allow_quantity_overflow {
        composition.settings.allow_quantity_overflow = v;
    }
    for (key, weight) in &body.weights {
        let channel_id: i64 = key
            .parse()
            .map_err(|_| ApiError::bad_request(format!("weights: {key:?} is not a channel id")))?;
        if !(weight.is_finite() && *weight > 0.0) {
            return Err(ApiError::bad_request("weights must be numbers above 0"));
        }
        let Some(c) = composition.channels.iter_mut().find(|c| c.id == channel_id) else {
            return Err(ApiError::bad_request(format!(
                "weights: channel {channel_id} is not in this feed"
            )));
        };
        c.weight = *weight;
    }

    let now = chrono::Utc::now().timestamp();
    let week_ago = now - 7 * DAY;
    let since = sluice_core::time::format(
        chrono::DateTime::from_timestamp(now - 14 * DAY, 0).unwrap_or_default(),
    );
    // Each channel's posts of the last 14 days, read once for the request.
    let mut raw = HashMap::new();
    let mut recent = Vec::new();
    for c in &composition.channels {
        let filter = composition.filters.get(&c.id).copied().unwrap_or_default();
        let posts = state
            .store
            .channel_posts_since(c.id, &since, filter)
            .await?;
        raw.insert(c.id, posts.len());
        recent.extend(
            posts
                .iter()
                .filter(|p| p.published >= week_ago)
                .map(|p| (c.id, to_post(p))),
        );
    }
    let channels = composition.channels.clone();
    let settings = composition.settings;
    let page = tokio::task::spawn_blocking(move || {
        let mut source = MemorySource::new(recent);
        sluice_compose::compose(&channels, &settings, &mut source, None, usize::MAX)
    })
    .await
    .map_err(ApiError::internal)?;

    let total = page.items.len();
    let mut composed: HashMap<i64, usize> = HashMap::new();
    for item in &page.items {
        *composed.entry(item.channel_id).or_default() += 1;
    }
    let ids: Vec<i64> = page
        .items
        .iter()
        .take(PREVIEW_ENTRIES)
        .map(|i| i.post_id)
        .collect();
    let entries: Vec<serde_json::Value> = entries_in_order(&state.store, uid, &ids)
        .await?
        .iter()
        .map(|e| {
            serde_json::json!({
                "id": e.id, "channel_id": e.channel_id, "title": e.title,
                "published_at": e.published_at,
            })
        })
        .collect();
    let round = |x: f64| (x * 100.0).round() / 100.0;
    let per_channel: Vec<serde_json::Value> = composition
        .channels
        .iter()
        .map(|c| {
            let n = composed.get(&c.id).copied().unwrap_or(0);
            serde_json::json!({
                "channel_id": c.id,
                "weight": c.weight,
                "share": if total == 0 { 0.0 } else { round(n as f64 / total as f64) },
                "posts_per_day_raw": round(raw.get(&c.id).copied().unwrap_or(0) as f64 / 14.0),
                "posts_per_day_composed": round(n as f64 / 7.0),
            })
        })
        .collect();
    Ok(Json(serde_json::json!({
        "entries": entries,
        "per_channel": per_channel,
        "total_per_day": round(total as f64 / 7.0),
        "skipped": page.skipped.len(),
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_round_trip_and_rejects_garbage() {
        let state = ComposeState::default();
        let c = encode_cursor(42, &state);
        let (fp, back) = decode_cursor(&c).unwrap();
        assert_eq!((fp, back), (42, state));
        assert!(decode_cursor("not a cursor").is_none());
        assert!(decode_cursor("").is_none());
    }

    #[test]
    fn engagement_dominates_within_a_channel() {
        let p = |score, engagement| StreamPost {
            id: 1,
            published: 0,
            score,
            engagement,
        };
        assert_eq!(post_score(&p(0, None)), 0.0);
        assert!(post_score(&p(0, Some(1000.0))) > post_score(&p(10, Some(10.0))));
        assert!(post_score(&p(10, Some(100.0))) > post_score(&p(0, Some(100.0))));
        assert_eq!(post_score(&p(0, Some(f64::NAN))), 0.0);
    }
}
